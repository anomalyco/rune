//! Scroll momentum decay, virtual-list extent/origin helpers, and per-frame scroll stepping.
use super::*;
use crate::runtime::scroll_mode::{self, Event as ModeEvent};

/// Scroll momentum decay (iOS normal: 0.998 per ms).
#[doc(hidden)] pub const SCROLL_DECAY: f32 = 2.002;

#[inline]
fn unabove_parent(node: &Node) -> Option<usize> {
    node.parent().filter(|_| node.above.is_none())
}

#[inline]
fn virtual_layout_origin_at(
    node: &Node,
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
) -> Option<f64> {
    if !node.virtual_list() {
        return None;
    }
    virtuals.get(node.path.as_str()).map(|v| v.layout_origin)
}

#[inline]
fn note_offset_source(st: &mut ScrollState, before: f64, source: crate::ScrollSource) {
    if (st.offset - before).abs() > 1e-6 {
        st.note_source(source);
    }
}

/// Whether any vertical virtual list currently requires an `f64` spacer correction (either
/// rebased past `2^17` pt or accumulating an `f32` padding residual past `2^24` pt).
#[inline]
#[doc(hidden)] pub fn any_virtual_extent_correction(
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
) -> bool {
    !virtuals.is_empty()
        && virtuals
            .values()
            .any(|v| !v.horizontal && v.has_extent_correction())
}

/// Canonical spacer extent correction contributed by vertical virtual lists at or under `nodes[c]`
/// belonging to scroll viewport `vp_path`.
#[inline]
#[doc(hidden)] pub fn virtual_omitted_under_path(
    n_path: &str,
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
    vp_path: &str,
) -> f64 {
    if !any_virtual_extent_correction(virtuals) {
        return 0.0;
    }
    let mut extra = 0.0;
    for (path, v) in virtuals {
        if !v.horizontal
            && v.has_extent_correction()
            && v.scroll_path == vp_path
            && (path.as_str() == n_path
                || (path.len() > n_path.len()
                    && path.starts_with(n_path)
                    && path.as_bytes()[n_path.len()] == b'/'))
        {
            extra += v.layout_extent_correction();
        }
    }
    extra
}

#[inline]
#[doc(hidden)] pub fn virtual_omitted_under_in(
    nodes: &[Node],
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
    c: usize,
    vp_path: &str,
) -> f64 {
    virtual_omitted_under_path(nodes[c].path.as_str(), virtuals, vp_path)
}

#[inline]
#[doc(hidden)] pub fn virtual_omitted_under_tree(
    tree: &types::TreeState,
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
    c: usize,
    vp_path: &str,
) -> f64 {
    virtual_omitted_under_path(tree.node(c).path.as_str(), virtuals, vp_path)
}

#[inline]
#[doc(hidden)] pub fn virtual_layout_origin_between_tree(
    tree: &types::TreeState,
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
    node: usize,
    stop_at: Option<usize>,
) -> f64 {
    if virtuals.is_empty() {
        return 0.0;
    }
    let mut total = 0.0;
    let mut cur = unabove_parent(tree.node(node));
    while let Some(p) = cur {
        if Some(p) == stop_at {
            break;
        }
        let pn = tree.node(p);
        if let Some(origin) = virtual_layout_origin_at(pn, virtuals) {
            total += origin;
        }
        cur = unabove_parent(pn);
    }
    total
}

/// Sum of omitted leading `layout_origin` spacers on rebased virtual lists strictly above `node`
/// (stopping at `stop_at` or an `El::above` boundary).
#[inline]
#[doc(hidden)] pub fn virtual_layout_origin_between_in(
    nodes: &[Node],
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
    node: usize,
    stop_at: Option<usize>,
) -> f64 {
    if virtuals.is_empty() {
        return 0.0;
    }
    let mut total = 0.0;
    let mut cur = unabove_parent(&nodes[node]);
    while let Some(p) = cur {
        if Some(p) == stop_at {
            break;
        }
        let pn = &nodes[p];
        if let Some(origin) = virtual_layout_origin_at(pn, virtuals) {
            total += origin;
        }
        cur = unabove_parent(pn);
    }
    total
}

/// Wide `f64` translation `[dx, dy]` mapping `tree.node(i)`'s target into scrolled window coordinates.
#[inline]
#[doc(hidden)] pub fn scrolled_delta_f64_tree(
    tree: &types::TreeState,
    scrolls: &HashMap<NodeId, ScrollState>,
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
    i: usize,
) -> [f64; 2] {
    let (mut dx, mut dy) = (0.0_f64, 0.0_f64);
    let has_virtuals = !virtuals.is_empty();
    let mut up = unabove_parent(tree.node(i));
    while let Some(p) = up {
        let pn = tree.node(p);
        if has_virtuals && let Some(origin) = virtual_layout_origin_at(pn, virtuals) {
            dy += origin;
        }
        if pn.scroll.is_some() && let Some(st) = scrolls.get(&pn.id) {
            dx -= st.x.shift();
            dy -= st.offset;
        }
        up = unabove_parent(pn);
    }
    [dx, dy]
}

/// Wide `f64` translation `[dx, dy]` mapping `nodes[i].target` into scrolled window coordinates,
/// adding any omitted rebased `VirtualList::layout_origin` and subtracting ancestor scroll
/// offsets in `f64` first so opposite-sign wide values cancel before casting to `f32`.
#[inline]
#[doc(hidden)] pub fn scrolled_delta_f64(
    nodes: &[Node],
    scrolls: &HashMap<NodeId, ScrollState>,
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
    i: usize,
) -> [f64; 2] {
    let (mut dx, mut dy) = (0.0_f64, 0.0_f64);
    let has_virtuals = !virtuals.is_empty();
    let mut up = unabove_parent(&nodes[i]);
    while let Some(p) = up {
        let pn = &nodes[p];
        if has_virtuals && let Some(origin) = virtual_layout_origin_at(pn, virtuals) {
            dy += origin;
        }
        if pn.scroll.is_some() && let Some(st) = scrolls.get(&pn.id) {
            dx -= st.x.shift();
            dy -= st.offset;
        }
        up = unabove_parent(pn);
    }
    [dx, dy]
}

/// Marks every ancestor of a marked node.
#[doc(hidden)] pub fn mark_ancestors(nodes: &[Node], marked: &mut [bool]) {
    for i in 0..nodes.len() {
        if !marked[i] {
            continue;
        }
        let mut p = nodes[i].parent();
        while let Some(j) = p {
            if marked[j] {
                break;
            }
            marked[j] = true;
            p = nodes[j].parent();
        }
    }
}

#[doc(hidden)] pub fn mark_ancestors_tree(tree: &types::TreeState, marked: &mut [bool]) {
    for (i, n) in tree.walk_nodes() {
        if !marked[i] {
            continue;
        }
        let mut p = n.parent();
        while let Some(j) = p {
            if marked[j] {
                break;
            }
            marked[j] = true;
            p = tree.parent_of(j);
        }
    }
}

impl RuntimeCore {
    /// Canonical `f64` spacer correction for vertical virtual list node `c`.
    #[inline]
    #[doc(hidden)] pub fn virtual_omitted_extent(&self, c: usize) -> f64 {
        let n = self.tree.node(c);
        if n.virtual_list() && !self.commit.virtuals.is_empty() {
            self.commit
                .virtuals
                .get(n.path.as_str())
                .filter(|v| !v.horizontal)
                .map_or(
                    0.0,
                    crate::el::virtual_list::VirtualList::layout_extent_correction,
                )
        } else {
            0.0
        }
    }

    /// Sum of omitted leading `layout_origin` spacers on rebased virtual lists strictly between
    /// descendant `node` and ancestor scroll `viewport`.
    #[inline]
    #[doc(hidden)] pub fn virtual_layout_origin_between(
        &self,
        node: usize,
        viewport: usize,
    ) -> f64 {
        virtual_layout_origin_between_tree(
            &self.tree,
            &self.commit.virtuals,
            node,
            Some(viewport),
        )
    }

    /// Spacer extent correction contributed by vertical virtual lists at or under node `c`
    /// belonging to scroll viewport `vp_path`. Skips path scans unless at least one vertical
    /// virtual list is rebased or past `2^24` pt.
    #[inline]
    #[doc(hidden)] pub fn virtual_omitted_under(&self, c: usize, vp_path: &str) -> f64 {
        virtual_omitted_under_path(self.tree.node(c).path.as_str(), &self.commit.virtuals, vp_path)
    }

    /// Presented content extent of node `c` if it is a growth stack (points).
    #[inline]
    #[doc(hidden)] pub fn stack_extent(&self, c: usize) -> Option<f64> {
        Some(self.motion.stack_extent_node(self.tree.node(c))? + self.virtual_omitted_extent(c))
    }

    /// Bottom padding + laid-out bottom border inset of scroll viewport `i` (points), clamped at 0.
    #[inline]
    #[doc(hidden)] pub fn scroll_end_inset_y(&self, i: usize) -> f32 {
        self.node_inset(self.tree.node(i))[3].max(0.0)
    }

    /// Layout overflow of scroll viewport `i` using Taffy `target` extents rather than presented
    /// `GrowTrack` heights (negative while content fits).
    #[doc(hidden)] pub fn scroll_layout_overflow(&self, i: usize) -> f64 {
        let view = self.node_target(i);
        let vp_path = &self.tree.node(i).path;
        let end_pad = f64::from(self.scroll_end_inset_y(i));
        let any_corr = any_virtual_extent_correction(&self.commit.virtuals);
        let content_h = self
            .scroll_children(i)
            .map(|c| {
                let extra = if any_corr {
                    virtual_omitted_under_path(self.tree.node(c).path.as_str(), &self.commit.virtuals, vp_path)
                } else {
                    0.0
                };
                f64::from(self.node_target(c)[3] - view[1]) + extra + end_pad
            })
            .reduce(f64::max)
            .unwrap_or(0.0);
        content_h - f64::from(view[3] - view[1])
    }

    /// How far scroll viewport `i`'s content reaches past its bottom, negative while it fits.
    #[doc(hidden)] pub fn scroll_overflow(&self, i: usize) -> f64 {
        let view = self.node_target(i);
        let vp_path = &self.tree.node(i).path;
        let end_pad = f64::from(self.scroll_end_inset_y(i));
        let any_corr = any_virtual_extent_correction(&self.commit.virtuals);
        let content_h = self
            .scroll_children(i)
            .map(|c| {
                let ext = self.stack_extent(c).unwrap_or_else(|| {
                    let extra = if any_corr {
                        virtual_omitted_under_path(
                            self.tree.node(c).path.as_str(),
                            &self.commit.virtuals,
                            vp_path,
                        )
                    } else {
                        0.0
                    };
                    let nested_deficit = if self.motion.stacks.is_empty() {
                        0.0
                    } else {
                        crate::runtime::commit::apply::compute_nested_growth_deficit_tree(
                            &self.tree,
                            self.tree.present_count(),
                            self.geom(),
                            &self.commit.virtuals,
                            &self.motion,
                            |nid| self.is_exiting(nid),
                            c,
                        )
                        .0
                    };
                    let nt = self.node_target(c);
                    (f64::from(nt[3] - nt[1]) + extra - nested_deficit).max(0.0)
                });
                f64::from(self.node_target(c)[1] - view[1]) + ext + end_pad
            })
            .reduce(f64::max)
            .unwrap_or(0.0);
        content_h - f64::from(view[3] - view[1])
    }

    #[doc(hidden)] pub fn step_scroll(&mut self, dt: f32) -> bool {
        self.step_scroll_by(dt, false)
    }

    /// Steps every scroll viewport `dt` seconds on: a frame's own step, or (`catch_up`) the time
    /// it charges to motion that was already running (`frame::clock::split`).
    #[doc(hidden)] pub fn step_scroll_by(&mut self, dt: f32, catch_up: bool) -> bool {
        let slack_dt = self.motion.slack_dt.take();
        let (now, track_hand) = (self.clock, self.tracks_hand_scroll_hover());
        // `self.env.scale` already equals `window_scale * zoom`.
        let scale = f64::from(self.env.scale);
        // Motion reduced mid-ease: a wheel's ease lands where it was going, at once.
        let land_wheels = !self.wheel_glides();
        let frame_id = self.frame.last_outer_frame_id();
        let mut moving = false;
        let lists = self.node_lists();
        for &i in &lists.scrolls {
            let Some(sp) = self.tree.node(i).scroll else {
                continue;
            };
            if self.tree.node(i).hidden() || self.subtree_exiting(i) {
                continue;
            }
            let id = self.tree.node(i).id;
            let axes = self.tree.node(i).scroll_axes;
            let shared_t_stop = self
                .scroll
                .scrolls
                .get(&id)
                .and_then(|st| crate::runtime::scroll_fling::shared_linear_t_stop(st, axes));
            if axes.x() {
                moving |= self.step_scroll_x(i, dt, catch_up, shared_t_stop);
            }
            // A horizontal viewport doesn't move vertically, even with content taller than it.
            let overflow = if axes.y() {
                let overflow = self.scroll_overflow(i);
                if let Some(st) = self.scroll.scrolls.get_mut(&id) {
                    st.fold_overflow(overflow, &self.motion.grows)
                } else {
                    overflow
                }
            } else {
                0.0
            };
            let was_touch_coast = matches!(
                self.pointer.touch_scroll(),
                Some(scroll_touch::TouchScroll::Coasting {
                    id: cid,
                    horizontal: false,
                    touch_origin: true,
                    ..
                }) if cid == id
            );
            if let Some(active) = self.step_touch_scroll(id, overflow, dt, false) {
                let mut repinned = false;
                if let Some(st) = self.scroll.scrolls.get_mut(&id) {
                    st.frame_scroll_motion = true;
                }
                self.scroll.scroll_motion_frame = frame_id;
                if !active {
                    if was_touch_coast && self.pointer.touch_scroll().is_none() {
                        crate::runtime::hooks::paint::snap_rigid_y(&mut self.paint, id);
                    }
                    if let Some(st) = self.scroll.scrolls.get_mut(&id) {
                        st.user_scrolling = st.user_direct
                            || !scroll_touch::coast_vel_stopped(st.coast(), was_touch_coast);
                        st.user_direct = false;
                        if sp.stick_bottom && self.pointer.touch_scroll().is_none() {
                            let was_pinned = st.pinned();
                            st.land(true);
                            repinned = !was_pinned && st.pinned();
                        }
                    }
                }
                if repinned {
                    self.disarm_stop_if_past(i);
                } else {
                    self.sync_stop_state(i, sp.stick_bottom);
                }
                if !active
                    && self.pointer.touch_scroll().is_none()
                    && sp.stick_bottom
                    && axes.y()
                    && let Some(slack_dt) = slack_dt
                {
                    moving |= self.step_slack(i, slack_dt);
                }
                moving |= active;
                continue;
            }
            let owned = !self.scroll.requests.is_empty()
                && self.scroll.requests.owns(&self.tree.node(i).path);
            let held = owned && self.viewport_growing(i);
            let laid = if axes.y() {
                self.ease_to_shrunk_end(i, overflow)
            } else {
                None
            };
            let maintain = if axes.y() { self.tree.node(i).maintain_visible } else { None };
            let has_growth_stack =
                maintain.is_some_and(|m| m.is_animated()) && self.scroll_stack(i).is_some();
            let has_stop =
                sp.stick_bottom && axes.y() && self.tree.node(i).stick_bottom_stop.is_some();
            let mut scrolled_motion = false;
            let Some((was_pinned, was_direct, prev_max, handled_stop)) =
                self.scroll.scrolls.get_mut(&id).map(|st| {
                    let was_direct = st.mode.hand().direct;
                    let _ = scroll_mode::step(&mut st.mode, ModeEvent::Step { x_v: st.x.coast() });
                    st.user_scrolling = st.user_direct || st.coast().abs() > 1.0 || st.coast_elastic[1];
                    if st.user_scrolling || st.coast_elastic[0] {
                        st.frame_scroll_motion = true;
                        scrolled_motion = true;
                    }
                    st.user_direct = false;
                    let prev_max = st.max;
                    st.max = overflow.max(0.0);
                    let was_pinned = st.pinned();
                    let caught_up = !was_pinned
                        && sp.stick_bottom
                        && !was_direct
                        && !held
                        && !st.let_down
                        && !st.defer_upper_clamp[1]
                        && !st.coast_elastic[1]
                        && matches!(st.mode, ScrollMode::Rest(_))
                        && st.max > prev_max + 1e-6
                        && maintain
                            .and_then(|m| m.threshold())
                            .is_some_and(|t| prev_max - st.offset <= f64::from(t));
                    if caught_up {
                        st.pin();
                    }
                    (was_pinned, was_direct, prev_max, (was_pinned || caught_up) && has_stop)
                })
            else {
                continue;
            };
            if scrolled_motion {
                self.scroll.scroll_motion_frame = frame_id;
            }
            if handled_stop {
                let before = self.scroll.scrolls.get(&id).map_or(0.0, |st| st.offset);
                self.step_pinned_with_stop(i, laid, was_direct);
                if self.scroll.scrolls.get(&id).is_some_and(|st| (st.offset - before).abs() > 1e-6) {
                    self.scroll.clamp_pending = true;
                }
            }
            let stack_growing = laid.is_some() && self.viewport_growing(i);
            // Carry the remaining distance, not yesterday's offset, through
            // animated growth. Re-estimation and viewport resizing add no travel.
            let follow_growth = self.scroll.scrolls.get(&id)
                .filter(|st| sp.stick_bottom && st.max > prev_max && st.mode.returning_to_end(st.max))
                .and_then(|st| {
                    let c = self.scroll_stack(i)?;
                    let stack = self.motion.stacks.get(&self.tree.node(c).id)?;
                    Some((st.max - prev_max).min(f64::from(stack.grown)))
                })
                .unwrap_or_default();
            let allow_rubber_y = self.allows_rubber_band(id, false);
            let Some(st) = self.scroll.scrolls.get_mut(&id) else {
                continue;
            };
            let was_rest = matches!(st.mode, ScrollMode::Rest(_));
            let defer_y = st.defer_upper_clamp[1];
            let mut hand_frame = false;
            let mut stepped_motion = false;
            let mut clamped_offset = false;
            let elastic_y = st.coast_elastic[1]
                && matches!(st.mode, ScrollMode::Momentum { .. } | ScrollMode::Rest(_));
            if !elastic_y {
                st.coast_elastic[1] = false;
                st.coast_decel[1] = 0.0;
                st.coast_keep_reduced[1] = false;
            }
            if elastic_y {
                st.frame_scroll_motion = true;
                stepped_motion = true;
                let instant_y = (self.reduced_motion && !st.coast_keep_reduced[1]) || self.settled;
                let vel = st.coast();
                let (next_v, elastic_moving, source, moved) =
                    crate::runtime::scroll_fling::step_elastic_coast(
                        &mut st.offset,
                        vel,
                        st.max,
                        dt,
                        allow_rubber_y,
                        instant_y,
                        crate::runtime::scroll_fling::CoastBrake::from_decel(
                            st.coast_decel[1],
                            shared_t_stop,
                        ),
                    );
                let _ = scroll_mode::step(
                    &mut st.mode,
                    ModeEvent::Coast { moving: elastic_moving, source },
                );
                if elastic_moving {
                    if next_v != 0.0 {
                        st.mode = st.mode.to_momentum(next_v);
                    } else {
                        st.halt();
                    }
                    moving = true;
                } else {
                    st.coast_elastic[1] = false;
                    st.coast_decel[1] = 0.0;
                    if !st.snap.was_coasting(false) {
                        st.coast_keep_reduced[1] = false;
                    }
                    st.land(sp.stick_bottom);
                }
                if track_hand && dt > 0.0 && moved {
                    hand_frame = true;
                }
            } else {
                match st.mode {
                    ScrollMode::Pinned(_) if sp.stick_bottom && !handled_stop => {
                        let before = st.offset;
                        // A reader stuck on a shrinking stack's end doesn't rise with its rows' last fraction.
                        let target = st
                            .collapse_tail_end(laid, stack_growing)
                            .map_or(st.max, |end| st.max.min(end));
                        let animate_jump = prev_max > 0.0
                            && !was_direct
                            && !catch_up
                            && !has_growth_stack
                            && !self.reduced_motion
                            && !self.settled
                            && maintain.is_some_and(|m| {
                                m.is_animated() && target - before > f64::from(m.animate_above_pts())
                            });
                        if animate_jump {
                            st.mode = st.mode.to_glide(0.0, GlideTo::Bottom);
                            st.spring = None; st.tween[1] = None;
                            st.frame_scroll_motion = true;
                            stepped_motion = true;
                            moving |= scroll_bottom::glide(st, dt);
                        } else {
                            st.offset = target;
                            if (st.offset - before).abs() > 1e-6 {
                                clamped_offset = true;
                            }
                        }
                        note_offset_source(st, before, crate::ScrollSource::Programmatic);
                    }
                    ScrollMode::Glide { direct, to, .. } => {
                        st.frame_scroll_motion = true;
                        stepped_motion = true;
                        let snap_hand = !direct && matches!(to, GlideTo::Snap(_)) && st.hand_at(now);
                        let before = st.offset;
                        if self.settled && (matches!(to, GlideTo::Snap(_)) || st.tween[1].is_some()) {
                            st.offset = to.offset().unwrap_or(st.max).clamp(0.0, st.max);
                            st.land(sp.stick_bottom);
                        } else if !catch_up
                            && self
                                .scroll
                                .requests
                                .glide_reveal()
                                .launched_on(id, self.frame.frame_seq)
                        {
                            moving = true;
                        } else {
                            st.offset += follow_growth;
                            moving |= scroll_bottom::glide(st, dt);
                        }
                        if direct {
                            st.moved();
                        }
                        let source = if direct {
                            crate::ScrollSource::Direct
                        } else if matches!(to, GlideTo::Snap(_)) {
                            crate::ScrollSource::Momentum
                        } else {
                            crate::ScrollSource::Programmatic
                        };
                        note_offset_source(st, before, source);
                        if track_hand && snap_hand && dt > 0.0 && (st.offset - before).abs() > 1e-6 {
                            hand_frame = true;
                        }
                    }
                    ScrollMode::Momentum { v, .. } if v.abs() > 1.0 => {
                        st.frame_scroll_motion = true;
                        stepped_motion = true;
                        let before = st.offset;
                        // Exact for exponential decay, so a long frame carries the same distance as
                        // the short frames it stands for.
                        let decay = (-SCROLL_DECAY * dt).exp();
                        st.offset += f64::from(v * (1.0 - decay) / SCROLL_DECAY);
                        let edge = st.offset <= 0.0 || (!defer_y && st.offset >= st.max);
                        st.mode = if edge {
                            st.let_down = sp.stick_bottom && v < 0.0 && st.max <= 0.5;
                            st.mode.to_rest()
                        } else {
                            st.mode.to_momentum(v * decay)
                        };
                        note_offset_source(st, before, crate::ScrollSource::Momentum);
                        if track_hand && dt > 0.0 && (st.offset.clamp(0.0, st.max) - before).abs() > 1e-6 {
                            hand_frame = true;
                        }
                        moving = true;
                    }
                    ScrollMode::Momentum { .. } => st.mode = st.mode.to_rest(),
                    ScrollMode::Wheel { mut curve, .. } => {
                        let before = st.offset;
                        curve.follow(st.offset);
                        // An end that grew under an end-aimed wheel ease takes its target with it
                        // in a bottom-following viewport (a reply streaming in), so it lands there
                        // and pins; shrinking bounds clamp both target and active value so an
                        // overtaken ease never keeps a stale `from > st.max` origin.
                        if sp.stick_bottom && curve.ends_at_end() && curve.target() < st.max {
                            curve.retarget(st.max, scale);
                        }
                        if !defer_y { curve.clamp_bounds(0.0, st.max, scale); }
                        if land_wheels {
                            curve.advance(f64::INFINITY, false);
                        } else {
                            curve.advance(f64::from(dt), catch_up);
                        }
                        // Keep `st.offset` continuous `f64` during active wheel glide so high-refresh
                        // scrolling glides smoothly sub-pixel via `RigidGlide`; snap to the device
                        // pixel grid (or exact end) on landing.
                        let raw = if defer_y { curve.value().max(0.0) } else { curve.value().clamp(0.0, st.max) };
                        let at_end = !defer_y && sp.stick_bottom && curve.ends_at_end() && (st.max - raw) * scale <= 1.0 / 64.0;
                        st.offset = if at_end {
                            st.max
                        } else if curve.done() {
                            if defer_y { scroll_wheel::device_pixel(raw, scale).max(0.0) } else { scroll_wheel::on_grid_or_end(raw, st.max, scale) }
                        } else {
                            raw
                        };
                        curve.applied(st.offset);
                        // The hand moved it: the app hears a wheel's ease as the wheel.
                        st.moved();
                        stepped_motion = true;
                        note_offset_source(st, before, crate::ScrollSource::Direct);
                        // An ease sent to a following viewport's end pins the frame it gets there, though
                        // the end growing under it restarts its segment every frame a reply grows.
                        let pins = !defer_y && sp.stick_bottom && curve.ends_at_end() && st.offset == st.max;
                        if track_hand && dt > 0.0 && ((st.offset - before).abs() > 1e-6 || !(curve.done() || pins)) {
                            hand_frame = true;
                        }
                        if curve.done() || pins {
                            if sp.stick_bottom
                                && !pins
                                && (curve.was_released()
                                    || (!curve.ends_at_end()
                                        && st.offset <= before
                                        && st.offset >= st.max - 0.5))
                            {
                                st.land(false);
                                st.let_down = true;
                            } else {
                                st.land(sp.stick_bottom);
                            }
                        } else {
                            st.mode = st.mode.to_wheel(curve);
                            moving = true;
                        }
                    }
                    ScrollMode::Pinned(_) | ScrollMode::Rest(_) => {}
                }
            }
            if !matches!(st.mode, ScrollMode::Glide { to: GlideTo::Snap(_), .. }) {
                st.fling_snap[1] = false;
            }
            if !st.coast_elastic[1] {
                let clamped = if defer_y {
                    if st.offset.is_finite() { st.offset.max(0.0) } else { 0.0 }
                } else {
                    st.offset.clamp(0.0, st.max)
                };
                if (clamped - st.offset).abs() > 1e-6 {
                    if clamped < st.offset {
                        // A reader who scrolled up and lands on the content's new end as it shrinks past
                        // them stays detached: the shrink moved them, not their hand.
                        if !was_pinned && sp.stick_bottom {
                            st.let_down = true;
                        }
                        // Only trailing max-shrink clamps request same-frame observer sync; negative
                        // top-overscroll return stays on its existing next-frame cadence.
                        clamped_offset = true;
                    }
                    st.offset = clamped;
                    st.note_source(crate::ScrollSource::Programmatic);
                } else if was_rest
                    && !was_pinned
                    && sp.stick_bottom
                    && !owned
                    && st.max < prev_max - 1e-6
                    && st.offset < prev_max - 0.5
                    && st.offset >= st.max - 0.5
                    && (st.shrink_cut() || !laid.is_some_and(|end| (st.offset - end).abs() <= 0.5))
                {
                    // Content shrank down to meet a detached reader already at or below the new end
                    // (e.g. wheeled upward to offset 0 mid-collapse before `max` reached 0): stay
                    // detached rather than silently re-arming `stick_bottom`.
                    st.let_down = true;
                }
            }
            let wheel_released = st.mode.wheel().is_some_and(|c| c.was_released());
            let release_band = maintain.and_then(|m| m.threshold()).map_or(0.5, |t| f64::from(t).max(0.5));
            if !wheel_released && (!matches!(st.mode, ScrollMode::Rest(_)) || st.offset < st.max - release_band) {
                st.let_down = false;
            }
            // Landed on a shrinking stack's new end: stick once its rows are within half a point
            // of it, not while they're still short of it. A glide that reaches the end hands it
            // to the pin.
            let shrinking = laid.is_some_and(|end| end < st.max - 0.5 && st.offset < st.max - 1e-3);
            if sp.stick_bottom
                && !defer_y
                && !held
                && !shrinking
                && !st.let_down
                && !st.coast_elastic[1]
                && self.scroll.requests.glide_reveal_viewport() != Some(id)
                && st.glide().is_none()
                && st.mode.wheel().is_none()
                && st.offset >= st.max - 0.5
                && st.coast().abs() <= 1.0
            {
                st.pin();
            }
            let _ = scroll_mode::step(&mut st.mode, ModeEvent::Laid(laid));
            let now_pinned = st.pinned();
            if !has_stop {
                st.stop.clear();
            } else if !was_pinned && now_pinned {
                self.disarm_stop_if_past(i);
            } else if !now_pinned {
                self.sync_stop_state(i, sp.stick_bottom);
            }
            if clamped_offset {
                self.scroll.clamp_pending = true;
            }
            if stepped_motion {
                self.scroll.scroll_motion_frame = frame_id;
            }
            if hand_frame {
                self.note_hand_scroll_frame(id, now);
            }
            if sp.stick_bottom && axes.y() && let Some(slack_dt) = slack_dt {
                moving |= self.step_slack(i, slack_dt);
            }
        }
        moving
    }
}
