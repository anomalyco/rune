//! `Tx::scroll_to`, `Tx::scroll_to_with`, `Tx::scroll_to_instant`, `Tx::scroll_to_x` and
//! `Tx::scroll_to_y`: moving a viewport to an offset its app picked, gliding there or at once;
//! and `Tx::scroll_key_to`, landing an element at a height in its viewport.
use super::*;
use crate::runtime::scroll_mode::{self as mode, Event as ModeEvent};

mod glide;
#[doc(hidden)] pub use glide::*;
#[doc(hidden)] pub use rune_el::runtime::scroll_offset::{ScrollKeyAnchor, ScrollRequest};


#[inline]
fn sanitize_glide_spring(s: Spring) -> Spring {
    if s.duration.is_finite() && s.duration > 0.0 && s.duration < 1e4 && s.bounce.is_finite() && s.bounce > -1.0 && s.bounce < 1.0 { s } else { crate::tok::motion::GLIDE }
}
#[inline]
#[doc(hidden)] pub fn clamp_axis_offset(v: f64, max: f64) -> f64 {
    let hi = super::snap::clamp_max(max);
    if v.is_nan() || v <= 0.0 { 0.0 } else if v >= hi { hi } else { v }
}

impl RuntimeCore {
    /// `Tx::stop_scroll`: halts any running glide, momentum or wheel ease on both axes of the
    /// viewport keyed (or pathed) by each key, or the nearest scroll viewport containing it, and
    /// drops any pending reveal targeting that viewport. A pinned `stick_bottom` viewport stays
    /// pinned.
    #[doc(hidden)] pub fn stop_scrolls(&mut self, keys: Vec<String>) {
        for key in keys {
            let Some(i) = self.scroll_viewport_on(&key, true, true) else { continue };
            let id = self.tree.node(i).id;
            self.interrupt_scroll_coast(Some((id, false)));
            self.interrupt_scroll_coast(Some((id, true)));
            if let Some(st) = self.scroll.scrolls.get_mut(&id) {
                st.halt();
                st.spring = None;
                st.tween = [None, None];
                st.x.motion = XMotion::Rest;
            }
            crate::runtime::hooks::paint::snap_rigid(&mut self.paint, id);
            let viewport = self.tree.node(i).path.as_str();
            self.scroll.requests.step(requests::Event::Stop { viewport });
        }
    }

    /// `Tx::shift_scroll_ends`: shifts a viewport's current offset and any in-flight glide or
    /// notched wheel-ease destination without flushing layout or cancelling momentum.
    #[doc(hidden)] pub fn apply_scroll_shifts(&mut self, shifts: Vec<(String, [f32; 2], [f32; 2], bool)>) {
        let scale = f64::from(self.env.scale);
        let clean = |v: f32| if v.is_finite() { f64::from(v) } else { 0.0 };
        for (key, [odx, ody], [tdx, tdy], defer_clamp) in shifts {
            let (odx, ody, tdx, tdy) = (clean(odx), clean(ody), clean(tdx), clean(tdy));
            let (has_x, has_y) = (odx != 0.0 || tdx != 0.0, ody != 0.0 || tdy != 0.0);
            if !has_x && !has_y { continue; }
            let Some(i) = self.scroll_viewport_on(&key, has_x, has_y) else { continue };
            let (id, axes) = (self.tree.node(i).id, self.tree.node(i).scroll_axes);
            let Some(st) = self.scroll.scrolls.get_mut(&id) else { continue };
            if has_x && axes.x() {
                let before = st.x.offset;
                if odx != 0.0 {
                    st.x.offset = (before + odx).max(0.0);
                    if (st.x.offset - before).abs() > 1e-6 { st.note_source(crate::ScrollSource::Programmatic); }
                }
                if let Some(tw) = &mut st.tween[0] { tw.from += st.x.offset - before; }
                let target_x = match &mut st.x.motion {
                    XMotion::Glide { aim, .. } => { *aim = (*aim + tdx).max(0.0); Some(*aim) }
                    XMotion::Wheel(curve) => {
                        let new_to = (curve.target() + tdx).max(0.0);
                        curve.follow(st.x.offset);
                        if (curve.target() - new_to).abs() > 1e-9 { curve.retarget(new_to, scale); }
                        Some(new_to)
                    }
                    XMotion::Momentum(_) | XMotion::Rest => None,
                };
                if defer_clamp && (st.x.offset > st.x.max || target_x.is_some_and(|t| t > st.x.max)) {
                    st.defer_upper_clamp[0] = true;
                }
                let actual = st.x.offset - before;
                if actual != 0.0 && matches!(scroll_touch::TouchScroll::hold_for(self.pointer.touch_scroll(), id, true), scroll_touch::TouchHold::Active(_)) {
                    let _ = scroll_touch::step(self.pointer.touch_scroll_mut(), scroll_touch::TouchEvent::AnchorShift { id, horizontal: true, delta: actual });
                }
            }
            if has_y && axes.y() {
                let before = st.offset;
                if ody != 0.0 {
                    st.offset = (before + ody).max(0.0);
                    let actual = st.offset - before;
                    if actual.abs() > 1e-6 {
                        st.note_anchor_shift(actual);
                        st.note_source(crate::ScrollSource::Programmatic);
                    }
                }
                if let Some(tw) = &mut st.tween[1] { tw.from += st.offset - before; }
                let target_y = match &mut st.mode {
                    ScrollMode::Glide { to: GlideTo::Offset(to) | GlideTo::OffsetDetached(to) | GlideTo::ShrunkEnd(to) | GlideTo::Snap(to), .. } => {
                        *to = (*to + tdy).max(0.0);
                        Some(*to)
                    }
                    ScrollMode::Wheel { curve, .. } => {
                        let new_to = (curve.target() + tdy).max(0.0);
                        curve.follow(st.offset);
                        if (curve.target() - new_to).abs() > 1e-9 { curve.retarget(new_to, scale); }
                        Some(new_to)
                    }
                    ScrollMode::Glide { to: GlideTo::Bottom, .. } | ScrollMode::Momentum { .. } | ScrollMode::Rest(_) | ScrollMode::Pinned(_) => None,
                };
                if defer_clamp && (st.offset > st.max || target_y.is_some_and(|t| t > st.max)) {
                    st.defer_upper_clamp[1] = true;
                }
                let actual = st.offset - before;
                if actual != 0.0 && matches!(scroll_touch::TouchScroll::hold_for(self.pointer.touch_scroll(), id, false), scroll_touch::TouchHold::Active(_)) {
                    let _ = scroll_touch::step(self.pointer.touch_scroll_mut(), scroll_touch::TouchEvent::AnchorShift { id, horizontal: false, delta: actual });
                }
            }
        }
    }

    /// `Tx::release_stick_bottom`: detaches each named `stick_bottom` vertical viewport from
    /// bottom-following without changing its scroll offset, halts any in-flight glide to the
    /// bottom, and marks pending reveals on that viewport detached. Returns the released viewport
    /// node IDs.
    #[doc(hidden)] pub fn release_stick_bottoms(&mut self, keys: &[String]) -> Vec<NodeId> {
        let mut released = Vec::new();
        for key in keys {
            let Some(i) = self.scroll_viewport_on(key, false, true) else { continue };
            if !self.tree.node(i).scroll.is_some_and(|s| s.stick_bottom) { continue; }
            let id = self.tree.node(i).id;
            if let Some(st) = self.scroll.scrolls.get_mut(&id) { st.release_pin(); }
            self.scroll.requests.step(requests::Event::ReleasePin { viewport: self.tree.node(i).path.as_str() });
            if !released.contains(&id) { released.push(id); }
        }
        released
    }

    /// Each request moves the viewport keyed (or pathed) by its key, or the nearest one around
    /// it that scrolls an axis it asks for, clamped to its content. Axes the viewport doesn't
    /// scroll are left alone.
    #[doc(hidden)] pub fn scroll_to_offsets(&mut self, app: &mut dyn AppDriver, requests: Vec<ScrollRequest>) {
        self.hydrate_virtual_prefixes_for_offsets(app, &requests);
        self.resolve_stale_virtuals_for_offsets(app, &requests);
        self.step_scroll(0.0);
        let animate = !self.reduced_motion && !self.settled;
        // Jumps: (viewport, horizontal, offset, source, hand), reapplied once virtual rows land.
        let mut jumps = Vec::new();
        // Anchored jumps, placed again from the new layout once virtual rows land.
        let mut anchors = Vec::new();
        let (mut any_hand, mut hand_moved): (bool, Vec<NodeId>) = (false, Vec::new());
        for r in requests {
            any_hand |= r.hand;
            if r.anchor != ScrollKeyAnchor::None {
                self.materialize_deferred_for_reveal(None, &r.key, None);
                let Some((i, horiz, raw_to)) = self.anchor_offset(&r.key, r.y.unwrap_or(0.0), r.anchor) else { continue };
                let id = self.tree.node(i).id;
                let max = self.scroll.scrolls.get(&id).map_or(0.0, |st| if horiz { st.x.max } else { st.max });
                let to = self.snap_offset_target(i, horiz, raw_to, max);
                jumps.push((id, horiz, to, r.source, r.hand));
                anchors.push((jumps.len() - 1, r.key, r.y.unwrap_or(0.0), r.anchor));
                if horiz {
                    self.interrupt_scroll_coast(Some((id, true)));
                    if let Some(st) = self.scroll.scrolls.get_mut(&id) { st.x.motion = XMotion::Rest; }
                } else {
                    self.scroll.cancel_viewport(self.tree.node(i).path.as_str(), Some(id));
                    self.interrupt_scroll_coast(Some((id, false)));
                    if let Some(st) = self.scroll.scrolls.get_mut(&id) {
                        st.drop_slack_away_from_end(clamp_axis_offset(to, st.max));
                        st.halt();
                    }
                }
                continue;
            }
            let (rx, ry) = (r.x.filter(|v| !v.is_nan()), r.y.filter(|v| !v.is_nan()));
            let Some(i) = self.scroll_viewport_on(&r.key, rx.is_some(), ry.is_some()) else { continue };
            let (id, axes) = (self.tree.node(i).id, self.tree.node(i).scroll_axes);
            if rx.is_some() && axes.x() { self.interrupt_scroll_coast(Some((id, true))); }
            if ry.is_some() && axes.y() {
                self.scroll.cancel_viewport(self.tree.node(i).path.as_str(), Some(id));
                self.interrupt_scroll_coast(Some((id, false)));
            }
            let (vw, vh) = self.node_size(self.tree.node(i));
            let (view_w, view_h) = (f64::from(vw), f64::from(vh));
            let Some((base_x, max_x, base_y, max_y)) = self.scroll.scrolls.get_mut(&id).map(|st| {
                if r.relative && ry.is_some_and(f64::is_finite) && axes.y() { st.fold_slack(); }
                let bx = match st.x.motion {
                    XMotion::Glide { aim, .. } => clamp_axis_offset(aim, st.x.max),
                    _ => jumps.iter().rev().find(|&&(jid, h, ..)| jid == id && h)
                        .map_or_else(|| st.x.target(), |&(_, _, to, ..)| clamp_axis_offset(to, st.x.max)),
                };
                let by = match st.mode {
                    ScrollMode::Glide { to, .. } => clamp_axis_offset(to.offset().unwrap_or(st.max), st.max),
                    _ => jumps.iter().rev().find(|&&(jid, h, ..)| jid == id && !h)
                        .map_or_else(|| st.target_y(), |&(_, _, to, ..)| clamp_axis_offset(to, st.max)),
                };
                (bx, st.x.max, by, st.max)
            }) else { continue };
            let snap_x = rx.filter(|_| axes.x()).and_then(|x| {
                if r.relative {
                    let next = base_x + x;
                    if !next.is_finite() { return None; }
                    let raw = clamp_axis_offset(next, max_x);
                    Some(self.snap_step_target(i, true, base_x, raw, max_x, (raw - base_x).signum(), raw != base_x))
                } else {
                    Some(self.snap_offset_target(i, true, if x.is_finite() { x.max(0.0) } else { clamp_axis_offset(x, max_x) }, max_x))
                }
            });
            let snap_y = ry.filter(|_| axes.y()).and_then(|y| {
                if r.relative {
                    let next = base_y + y;
                    if !next.is_finite() { return None; }
                    let raw = clamp_axis_offset(next, max_y);
                    Some(self.snap_step_target(i, false, base_y, raw, max_y, (raw - base_y).signum(), raw != base_y))
                } else {
                    Some(self.snap_offset_target(i, false, if y.is_finite() { y.max(0.0) } else { clamp_axis_offset(y, max_y) }, max_y))
                }
            });
            let Some(st) = self.scroll.scrolls.get_mut(&id) else { continue };
            // Asking for the same end again must not cut a continuous return
            // short or change its spring. A hand, a new X aim or a custom
            // spring still takes over, as does an instant jump.
            if animate && snap_x.is_none() && !r.hand && !r.relative && r.pre_jump
                && r.glide == Some(rune_motion::Curve::Spring(crate::tok::motion::GLIDE))
                && st.tween[1].is_none()
                && let ScrollMode::Glide { to: GlideTo::Offset(y), direct: false, .. } = st.mode
                && Some(y) == snap_y && y >= st.max
            {
                continue;
            }
            let glide = r.glide.and_then(sanitize_glide_curve).filter(|_| animate);
            let mut started_glide = false;
            if let Some(to) = snap_x {
                // A glide that starts during a wheel's ease keeps the ease's speed.
                let v = match st.x.motion { XMotion::Glide { v, .. } => v, XMotion::Wheel(c) => c.velocity() as f32, _ => 0.0 };
                let end = clamp_axis_offset(to, st.x.max);
                if let Some(curve) = glide && (end - st.x.offset).abs() > 0.5 {
                    if r.pre_jump && view_w.is_finite() && view_w > 0.0 {
                        let reach = scroll_bottom::GLIDE_REACH * view_w;
                        let before = st.x.offset;
                        st.x.offset = st.x.offset.clamp(end - reach, end + reach);
                        if (st.x.offset - before).abs() > 1e-6 { st.note_source(r.source); }
                    }
                    start_glide_x(st, curve, to, end, v, r.hand);
                    started_glide = true;
                } else {
                    st.x.motion = XMotion::Rest;
                    st.tween[0] = None;
                    jumps.push((id, true, to, r.source, r.hand));
                }
            }
            if let Some(to) = snap_y {
                let end = clamp_axis_offset(to, st.max);
                if end < st.max - 1e-6 { st.drop_slack_away_from_end(end); } else { st.fold_slack(); }
                if let Some(curve) = glide && (end - st.offset).abs() > 0.5 {
                    if r.pre_jump && view_h.is_finite() && view_h > 0.0 {
                        let reach = scroll_bottom::GLIDE_REACH * view_h;
                        let before = st.offset;
                        st.offset = st.offset.clamp(end - reach, end + reach);
                        if (st.offset - before).abs() > 1e-6 { st.note_source(r.source); }
                    }
                    let prev_v = st.glide().or_else(|| st.mode.wheel().map(|c| c.velocity() as f32)).unwrap_or(0.0);
                    start_glide_y(st, curve, GlideTo::Offset(to), end, prev_v, r.hand);
                    started_glide = true;
                } else {
                    st.halt();
                    jumps.push((id, false, to, r.source, r.hand));
                }
            }
            if r.hand && started_glide {
                st.moved();
                if !hand_moved.contains(&id) { hand_moved.push(id); }
            }
        }
        let jump_now = self.now_clock();
        self.scroll.apply_jumps(&self.tree, jump_now, &jumps, &mut hand_moved);
        // Landing mounts the virtual rows there, which measure and can move the end it clamped to.
        // Pass 0 shifts the window if needed; follow-up passes run only when the measured jump left
        // part of the viewport uncovered, letting remaining overscan fill over subsequent frames.
        for pass in 0..3 {
            let need = if pass == 0 {
                let deferred_any = self.commit.virtuals.values().any(crate::el::virtual_list::VirtualList::has_deferred_overscan_fill);
                if deferred_any {
                    self.virtual_viewport_uncovered()
                        || self.commit.virtuals.iter().any(|(p, v)| !v.has_deferred_overscan_fill() && self.wants_window(p, v))
                } else {
                    self.virtual_window_changed()
                }
            } else {
                self.virtual_viewport_uncovered()
            };
            if !need { break; }
            // A jump is at once, and so are the rows it mounts: none fades in where it lands.
            for v in self.commit.virtuals.values_mut() {
                let jumped = self.tree.id_of_path(&v.scroll_path).is_some_and(|sid| jumps.iter().any(|&(id, ..)| id == sid));
                v.set_instant_pose_fill(jumped);
            }
            self.commit_virtual_scroll(app, &Tx { commit: Commit::Instant, ..Tx::default() });
            for v in self.commit.virtuals.values_mut() { v.set_instant_pose_fill(false); }
            self.step_scroll(0.0);
            for (j, key, at, mode) in &anchors {
                if let Some((vi, horiz, raw_to)) = self.anchor_offset(key, *at, *mode) {
                    let max = self.scroll.scrolls.get(&self.tree.node(vi).id).map_or(0.0, |st| if horiz { st.x.max } else { st.max });
                    jumps[*j].1 = horiz;
                    jumps[*j].2 = self.snap_offset_target(vi, horiz, raw_to, max);
                }
            }
            self.scroll.apply_jumps(&self.tree, jump_now, &jumps, &mut hand_moved);
        }
        self.materialize_eager_scroll_culls();
        if self.paint.pixel_snap.as_slot().is_some() {
            for &(id, _, _, _, _) in &jumps {
                crate::runtime::hooks::paint::snap_rigid(&mut self.paint, id);
            }
        }
        // Run after entering ScrollMode::Glide / XMotion::Glide so release_hover_hold sees
        // layout_moving() == true and releases hover through the glide, matching wheel_notch.
        if any_hand {
            self.release_hover_hold();
            self.dismiss_help_on_scroll();
            for id in hand_moved {
                self.scroll_cancels_press(id);
            }
        }
    }

    /// Picks the target vertical scroll container for a system "scroll to top" gesture (such as
    /// tapping the iOS status bar):
    /// 1. The nearest live, reachable vertical scroll ancestor of the focused element (including
    ///    the focused element itself) that has room above its current offset (`offset > 0.5`).
    /// 2. Otherwise, the largest-area live, reachable vertical scroll container currently scrolled
    ///    down (`offset > 0.5`).
    fn scroll_to_top_target(&self) -> Option<usize> {
        let can_scroll_up = |i: usize| -> bool {
            self.is_scroll_viewport(i, false)
                && self.scroll.scrolls.get(&self.tree.node(i).id)
                    .is_some_and(|st| st.max > 0.5 && st.offset > 0.5)
        };
        if let Some(focused) = self.focused_index()
            && let Some(i) = std::iter::successors(Some(focused), |&p| self.tree.node(p).parent())
                .find(|&p| can_scroll_up(p))
        {
            return Some(i);
        }
        self.tree
            .walk_present()
            .filter(|&i| can_scroll_up(i))
            .enumerate()
            .max_by(|&(oa, a), &(ob, b)| {
                let area = |i: usize| { let (w, h) = self.node_size(self.tree.node(i)); w.max(0.0) * h.max(0.0) };
                area(a).total_cmp(&area(b)).then_with(|| ob.cmp(&oa))
            })
            .map(|(_, i)| i)
    }

    /// Scrolls the focused or primary vertical scroll container to the top (`y = 0.0`), gliding on
    /// [`crate::tok::motion::GLIDE`] unless reduced motion is active. Returns `true` when a
    /// container moved or started gliding.
    #[doc(hidden)] pub fn scroll_to_top(&mut self, app: &mut dyn AppDriver) -> bool {
        self.step_scroll(0.0);
        let Some(i) = self.scroll_to_top_target() else { return false };
        let req = ScrollRequest::to(self.tree.node(i).path.clone(), None, Some(0.0))
            .glide(crate::tok::motion::GLIDE)
            .source(crate::ScrollSource::Direct)
            .by_hand();
        self.scroll_to_offsets(app, vec![req]);
        true
    }

    /// First node matching `Node::named(key)` and `pred(i)`: `O(1)` via `KeyIndex` + `find_path`
    /// when `KeyIndex` describes the current tree, else a linear scan.
    #[doc(hidden)] pub fn find_named_node(&self, key: &str, pred: impl Fn(usize) -> bool) -> Option<usize> {
        let found = if let Some(ix) = self.key_index() {
            let by_path = self.tree.find_path(key, &pred);
            let by_key = crate::runtime::key_index::tails(key)
                .filter_map(|tail| {
                    ix.keyed_tree(&self.tree, tail).find(|&i| {
                        let n = self.tree.node(i);
                        crate::flight::selects(key, &n.path, n.key.as_deref()) && pred(i)
                    })
                })
                .min();
            match (by_path, by_key) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            }
        } else {
            self.tree.walk_nodes().find_map(|(i, n)| (n.named(key) && pred(i)).then_some(i))
        };
        #[cfg(any(test, feature = "test-helpers"))]
        debug_assert_eq!(
            found,
            self.tree.walk_nodes().find_map(|(i, n)| (n.named(key) && pred(i)).then_some(i)),
            "find_named_node({key:?}) diverged from linear scan"
        );
        found
    }

    /// The viewport keyed (or pathed) `key`, or the nearest one around it, that scrolls
    /// horizontally (`x`) or vertically (`y`).
    #[doc(hidden)] pub fn scroll_viewport_on(&self, key: &str, x: bool, y: bool) -> Option<usize> {
        let live = |i: usize| !self.subtree_exiting(i) && !self.subtree_unmounted(i);
        let i = self.find_named_node(key, live)
            .or_else(|| self.highlight_target_in_tree(None, key).map(|(i, _)| i).filter(|&i| live(i)))?;
        std::iter::successors(Some(i), |&p| self.tree.node(p).parent()).find(|&p| {
            let n = self.tree.node(p);
            n.scroll.is_some() && ((x && n.scroll_axes.x()) || (y && n.scroll_axes.y()))
        })
    }

    /// A growth stack shrinking under a reader who scrolled up, until its layout ends above
    /// their offset: viewport `i` glides to that end from rest, as `Tx::scroll_to` would, rather
    /// than riding the presented end down at the collapse's own speed and stopping with it.
    /// `overflow` is this frame's presented overflow. A keep or reveal owns its viewport, and an
    /// end already above the offset (a settled or instant change) clamps at once. The glide
    /// follows the end as it moves again, and stops once the rows regrow past the offset; a
    /// hand scrolling mid-collapse keeps the viewport until the rows settle.
    ///
    /// Returns the layout's end while rows are still moving, which a viewport landed there
    /// waits for before it sticks to the end, so the presented end's last fraction of a point
    /// doesn't lift it back up.
    #[doc(hidden)] pub fn ease_to_shrunk_end(&mut self, i: usize, overflow: f64) -> Option<f64> {
        let c = self.scroll_stack(i)?;
        let stack = self.motion.stacks.get(&self.tree.node(c).id)?;
        let moving = stack.moving || !stack.closing.is_empty();
        let path = &self.tree.node(i).path;
        let owned = self.scroll.requests.owns(path);
        let (view_bottom, end_pad) = (self.node_target(i)[3], f64::from(self.scroll_end_inset_y(i)));
        let end = self.scroll_children(i)
            .map(|k| f64::from(self.node_target(k)[3] - view_bottom) + self.virtual_omitted_under(k, path) + end_pad)
            .reduce(f64::max)
            .unwrap_or_else(|| f64::from(self.node_target(c)[3] - view_bottom) + self.virtual_omitted_under(c, path) + end_pad)
            .max(0.0);
        let held = self.reduced_motion || owned;
        let st = self.scroll.scrolls.get_mut(&self.tree.node(i).id)?;
        let _ = mode::step(&mut st.mode, ModeEvent::Growth { moving });
        match st.mode {
            ScrollMode::Glide { to: GlideTo::ShrunkEnd(_), .. } if held || st.shrink_cut() || end >= st.offset => st.mode = st.mode.to_rest(),
            ScrollMode::Glide { v, to: GlideTo::ShrunkEnd(_), .. } => st.mode = st.mode.to_glide(v, GlideTo::ShrunkEnd(end)),
            ScrollMode::Rest(_) | ScrollMode::Momentum { .. } if moving && !(held || st.shrink_cut() || st.offset > overflow || st.offset - end <= 0.5) => {
                st.mode = st.mode.to_glide(0.0, GlideTo::ShrunkEnd(end));
                st.spring = None; st.tween[1] = None;
            }
            _ => {}
        }
        moving.then_some(end)
    }
}

/// The speed a running glide at `offset` keeps when it's sent to `to` on `spring`: all of it,
/// unless that would carry it past `to` and back (a critically damped spring heading for its
/// end faster than ω times the distance left overshoots), so a glide sent somewhere nearer
/// stops there on one path instead of bouncing. Retargets that keep their speed, as key
/// repeat sending a glide one row on at a time does, run as one motion rather than steps.
#[doc(hidden)] pub fn retarget_v(spring: Spring, offset: f64, v: f32, to: f64) -> f32 {
    let d = (offset - to) as f32;
    if !offset.is_finite() || !to.is_finite() || !v.is_finite() || !d.is_finite() { return 0.0; }
    let most = sanitize_glide_spring(spring).omega() * d.abs();
    if v * d < 0.0 && most.is_finite() && v.abs() > most { -d.signum() * most } else { v }
}

/// How near its end a glide lands, in points: its speed, in points a second, under 40 times that.
const LAND: f32 = 0.1;

/// Steps a glide on one axis toward `to` on `spring`. Returns whether it is still moving.
#[doc(hidden)] pub fn glide_axis(spring: Spring, offset: &mut f64, glide: &mut Option<f32>, to: f64, dt: f32) -> bool {
    let Some(v) = *glide else { return false };
    // Sample the displacement, not the absolute offset: f32 loses sub-point precision far down.
    let disp = (*offset - to) as f32;
    if !offset.is_finite() || !to.is_finite() || !v.is_finite() || !disp.is_finite() {
        *offset = if to.is_finite() { to } else if offset.is_finite() { *offset } else { 0.0 };
        *glide = None; return false;
    }
    let (d, v) = sanitize_glide_spring(spring).sample(disp, v, 0.0, if dt.is_finite() { dt.max(0.0) } else { 0.0 });
    // Lands under a tenth of a point out, so the last step is no bigger than the ones before it.
    if !d.is_finite() || !v.is_finite() || (d.abs() < LAND && v.abs() < 40.0 * LAND) {
        *offset = to; *glide = None; return false;
    }
    *offset = to + f64::from(d);
    *glide = Some(v);
    true
}

impl ScrollState {
    /// The spring the running glide steps on.
    #[doc(hidden)] pub fn glide_spring(&self) -> Spring {
        self.spring.map_or(crate::tok::motion::GLIDE, sanitize_glide_spring)
    }

    /// A hand, its momentum or a glide is moving the content this frame: what
    /// [`ElementInfo::scrolling`](crate::ElementInfo) reports for everything inside.
    #[doc(hidden)] pub fn moving(&self) -> bool {
        self.scrolling() || self.glide().is_some() || self.mode.wheel().is_some() || self.x.carried() || self.coast_elastic[0] || self.coast_elastic[1]
    }

    /// It follows its content's bottom.
    #[doc(hidden)] pub fn pinned(&self) -> bool { self.mode.pinned() }

    /// Current vertical target offset: in-flight glide/wheel target (or `max` when pinned), else `offset`.
    #[doc(hidden)] pub fn target_y(&self) -> f64 {
        let hi = if self.max.is_finite() && self.max > 0.0 { self.max } else { 0.0 };
        match self.mode {
            ScrollMode::Glide { to, .. } => to.offset().unwrap_or(hi).clamp(0.0, hi),
            ScrollMode::Wheel { curve, .. } => curve.target().clamp(0.0, hi),
            ScrollMode::Pinned(_) => hi,
            ScrollMode::Rest(_) | ScrollMode::Momentum { .. } => self.offset,
        }
    }

    /// The running glide's speed (points a second), while one runs.
    #[doc(hidden)] pub fn glide(&self) -> Option<f32> { self.mode.glide() }

    /// Where the running glide heads, when that isn't the bottom.
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn glide_to(&self) -> Option<f64> {
        match self.mode {
            ScrollMode::Glide { to, .. } => to.offset(),
            _ => None,
        }
    }

    /// Its momentum (points a second), 0 unless coasting.
    #[doc(hidden)] pub fn coast(&self) -> f32 { self.mode.coast() }

    /// A hand or its momentum moved it in the last step.
    #[doc(hidden)] pub fn scrolling(&self) -> bool { self.mode.hand().scrolling }

    /// A hand or an app moved it since the last step.
    #[doc(hidden)] pub fn direct(&self) -> bool { self.mode.hand().direct }

    /// A hand scrolled while the growth stack moved.
    #[doc(hidden)] pub fn shrink_cut(&self) -> bool { self.mode.hand().shrink_cut }

    /// The growth stack's layout end while its rows still move.
    #[doc(hidden)] pub fn laid(&self) -> Option<f64> { self.mode.hand().laid }

    /// The growth stack's layout end while a pinned viewport waits out the last half-point of a
    /// collapse tail approached from above (never while rows grow or `offset` climbs from below `end`).
    #[doc(hidden)] pub fn collapse_tail_end(
        &self,
        laid: Option<f64>,
        stack_growing: bool,
    ) -> Option<f64> {
        if stack_growing {
            return None;
        }
        laid.filter(|&end| {
            self.offset >= end - 1e-6 && self.offset <= end + 1e-6 && self.max <= end + 0.5
        })
    }

    /// A hand or an app put the offset where it is.
    #[doc(hidden)] pub fn moved(&mut self) { self.user_direct = true; self.frame_scroll_motion = true; let _ = mode::step(&mut self.mode, mode::Event::Moved); }

    /// A `keep_on_screen` / `scroll_anchor` / `give_way` follow adjusted the offset.
    #[doc(hidden)] pub fn keep_moved(&mut self) { let _ = mode::step(&mut self.mode, mode::Event::Moved); }

    /// Observer-independent active direct/user scroll or vertical coast on this or the last step.
    #[inline]
    #[doc(hidden)] pub fn user_hand_moving(&self) -> bool { self.user_direct || self.user_scrolling }

    /// Records what caused the viewport's offset to move this frame, keeping the highest-priority
    /// source.
    #[doc(hidden)] pub fn note_source(&mut self, source: crate::ScrollSource) {
        let _ = mode::step(&mut self.mode, mode::Event::Source(source));
    }

    /// The viewport was concealed: nothing moved it, whatever a hand did before.
    #[doc(hidden)] pub fn still(&mut self) { self.user_direct = false; self.user_scrolling = false; self.frame_scroll_motion = false; let _ = mode::step(&mut self.mode, mode::Event::Still); }

    /// Follow the bottom from here (a pinned viewport keeps how its end last stepped).
    #[doc(hidden)] pub fn pin(&mut self) {
        self.let_down = false;
        let _ = mode::step(&mut self.mode, mode::Event::Pin);
    }

    /// Stop following the bottom, where it stands.
    #[doc(hidden)] pub fn unpin(&mut self) { let _ = mode::step(&mut self.mode, mode::Event::Unpin); }

    /// Stop following the bottom without changing the scroll offset, halting any in-flight glide
    /// to the bottom and latching `let_down` so `step_scroll` does not immediately re-pin while
    /// standing at `max` (including before content overflows).
    #[doc(hidden)] pub fn release_pin(&mut self) {
        self.fold_slack();
        if self.pinned() || matches!(self.mode, ScrollMode::Glide { to: GlideTo::Bottom, .. }) {
            let _ = mode::step(&mut self.mode, mode::Event::Rest);
            self.spring = None; self.tween[1] = None;
        } else if let ScrollMode::Glide { to, .. } = &mut self.mode && let GlideTo::Offset(y) = *to {
            *to = GlideTo::OffsetDetached(y);
        } else if let ScrollMode::Wheel { curve, .. } = &mut self.mode {
            curve.release_pin();
        }
        self.let_down = true;
    }

    /// Momentum and any glide stop; a pinned viewport stays pinned.
    #[doc(hidden)] pub fn halt(&mut self) { self.tween[1] = None; let _ = mode::step(&mut self.mode, mode::Event::Halt); }

    /// Shifts the vertical offset by `delta` points when content above a virtual list's anchor
    /// changed height, carrying a running glide's target offset along with it and coordinating
    /// with any active [`scroll_touch::TouchScroll`] on this viewport's vertical axis: preserves
    /// rubber-band overscroll aligned with `TouchEffect::Pan` when `overscroll_y` allows it,
    /// and clamps flush to `[0.0, max]` when [`crate::OverscrollBehavior::None`]. Returns the raw
    /// origin delta to apply to an active `TouchScroll` on this axis.
    #[doc(hidden)] pub fn shift_anchor(&mut self, delta: f64, touch: scroll_touch::TouchHold, overscroll_y: crate::OverscrollBehavior) -> f64 {
        if delta == 0.0 || !delta.is_finite() { return 0.0; }
        let before = self.offset;
        let (next, origin_delta) = shift_axis_offset(before, &mut self.max, delta, touch, overscroll_y);
        self.offset = next;
        let actual = self.offset - before;
        if actual.abs() > 1e-6 {
            self.note_anchor_shift(actual);
            self.note_source(crate::ScrollSource::Programmatic);
        }
        if let ScrollMode::Glide { to: GlideTo::Offset(to) | GlideTo::OffsetDetached(to) | GlideTo::ShrunkEnd(to) | GlideTo::Snap(to), .. } = &mut self.mode {
            *to = (*to + delta).max(0.0);
            if let Some(tw) = &mut self.tween[1] { tw.from += actual; }
        }
        origin_delta
    }

    /// Anchor-preserving horizontal offset shift for horizontal virtual lists, coordinating with
    /// any active [`scroll_touch::TouchScroll`] on this viewport's horizontal axis: clamps flush
    /// to `[0.0, max]` when `overscroll_x` is [`crate::OverscrollBehavior::None`]. Returns the
    /// raw origin delta to apply to an active `TouchScroll` on this axis.
    #[doc(hidden)] pub fn shift_anchor_x(&mut self, delta: f64, touch: scroll_touch::TouchHold, overscroll_x: crate::OverscrollBehavior) -> f64 {
        if delta == 0.0 || !delta.is_finite() { return 0.0; }
        let before = self.x.offset;
        let (next, origin_delta) = shift_axis_offset(before, &mut self.x.max, delta, touch, overscroll_x);
        self.x.offset = next;
        if (self.x.offset - before).abs() > 1e-6 {
            self.note_source(crate::ScrollSource::Programmatic);
        }
        if let XMotion::Glide { aim, .. } = &mut self.x.motion {
            *aim = (*aim + delta).max(0.0);
            if let Some(tw) = &mut self.tween[0] { tw.from += self.x.offset - before; }
        }
        origin_delta
    }

    /// Records an anchor-preserving vertical offset shift (points) so stationary rows keep their
    /// sub-pixel snap phase across reflow, `keep_on_screen`, `scroll_anchor`, and fold adjustments.
    #[doc(hidden)] pub fn note_anchor_shift(&mut self, delta: f64) {
        self.frame_keep_y += delta;
        let _ = self.snap_phase.step(SnapEvent::AnchorShift(delta));
    }

    /// A hand or an app put the offset where it is: momentum and any glide stop, and a
    /// stick-to-bottom viewport (`stick`) follows its end only if it sits there.
    /// An app's keep moved the offset (rows above measured, an anchor held what's on screen): a
    /// wheel's ease goes on, moved with it on its next step (`WheelEase::follow`), as Chromium's
    /// `ApplyAdjustment` moves a running smooth scroll; anything else lands as `Self::land` does.
    #[doc(hidden)] pub fn keep_land(&mut self, stick: bool) { if self.mode.wheel().is_none() { self.land(stick) } }

    #[doc(hidden)] pub fn land(&mut self, stick: bool) {
        self.tween[1] = None;
        if stick && self.offset >= self.max - 0.5 { self.pin() } else { let _ = mode::step(&mut self.mode, mode::Event::Rest); }
    }

    /// An app's instant scroll landed less than `scroll_nudge::NUDGE_HOLD` ago: content moved
    /// under a still pointer, so hover waits as it does for a glide it stepped itself.
    #[doc(hidden)] pub fn hold_at(&self, now: f64) -> bool { self.nudge.hold_at(now) }

    /// A hand scroll moved this viewport less than `scroll_nudge::HAND_HOLD` ago: leaves land now
    /// while new hover entries wait for the scroll to pause.
    #[doc(hidden)] pub fn hand_at(&self, now: f64) -> bool { self.hand.hold_at(now) }

    /// Arms or extends this viewport's hand-scroll hover hold at `now`.
    #[doc(hidden)] pub fn hand_moved(&mut self, now: f64) {
        // The arm's due is collected from the state each frame (`step_nudges`), so a later arm in
        // the same frame wins and nothing here has to keep the `WakeAt` effect.
        for scroll_nudge::Effect::WakeAt(_) in self.hand.arm_for(now, scroll_nudge::HAND_HOLD) {}
    }
}

/// Computes `(next_offset, touch_origin_delta)` for a virtual-list anchor shift on one axis.
fn shift_axis_offset(before: f64, max: &mut f64, delta: f64, touch: scroll_touch::TouchHold, overscroll: crate::OverscrollBehavior) -> (f64, f64) {
    let allow_rubber = overscroll.allows_rubber_band();
    match touch {
        scroll_touch::TouchHold::Active(curve) => {
            let next_max = if *max > 0.0 { (*max + delta).max(0.0) } else { 0.0 };
            let old_raw = curve.inv_stretch(before, *max);
            let to = old_raw + delta;
            *max = next_max;
            if allow_rubber {
                (curve.stretch(to, next_max), delta)
            } else {
                let clamped = to.clamp(0.0, next_max);
                (clamped, clamped - old_raw)
            }
        }
        scroll_touch::TouchHold::Coasting if !allow_rubber => {
            let next_max = if *max > 0.0 { (*max + delta).max(0.0) } else { 0.0 };
            *max = next_max;
            ((before + delta).clamp(0.0, next_max), 0.0)
        }
        scroll_touch::TouchHold::Coasting if before < 0.0 => (before + delta, 0.0),
        scroll_touch::TouchHold::Coasting | scroll_touch::TouchHold::None => ((before + delta).max(0.0), 0.0),
    }
}

/// Shifts viewport `id`'s anchor offset by `delta`, keeping any active `TouchScroll` aligned.
#[doc(hidden)] pub fn shift_scroll_anchor(
    scrolls: &mut HashMap<NodeId, ScrollState>,
    touch_scroll: &mut Option<scroll_touch::TouchScroll>,
    id: NodeId,
    horizontal: bool,
    delta: f64,
    overscroll: crate::OverscrollBehavior,
) {
    if delta == 0.0 || !delta.is_finite() { return; }
    let Some(st) = scrolls.get_mut(&id) else { return };
    let hold = scroll_touch::TouchScroll::hold_for(*touch_scroll, id, horizontal);
    let origin_delta = if horizontal { st.shift_anchor_x(delta, hold, overscroll) } else { st.shift_anchor(delta, hold, overscroll) };
    if matches!(hold, scroll_touch::TouchHold::Active(_)) && origin_delta != 0.0 && origin_delta.is_finite() {
        let _ = scroll_touch::step(
            touch_scroll,
            scroll_touch::TouchEvent::AnchorShift { id, horizontal, delta: origin_delta },
        );
    }
}

impl requests::ScrollTables {
    /// Lands each jump, adding the viewports a hand-driven one moved to `hand_moved` (once each).
    #[doc(hidden)] pub fn apply_jumps(&mut self, tree: &types::TreeState, now: f64, jumps: &[(NodeId, bool, f64, crate::ScrollSource, bool)], hand_moved: &mut Vec<NodeId>) {
        for &(id, horizontal, to, source, hand) in jumps {
            let stick = tree.slot_of_id(id).and_then(|i| tree.get_node(i)).and_then(|n| n.scroll).is_some_and(|s| s.stick_bottom);
            let Some(st) = self.scrolls.get_mut(&id) else { continue };
            st.moved();
            let was = if horizontal { st.x.offset } else { st.offset };
            if horizontal {
                st.x.offset = to.min(st.x.max);
            } else {
                st.slack.cancel_negative();
                let end = to.min(st.max);
                st.drop_slack_away_from_end(end);
                st.offset = end;
                // The jump halted the old motion when queued. Don't cancel a later
                // request in the same transaction to glide from the new offset.
                if st.glide().is_none() { st.land(stick); }
            }
            let moved = (if horizontal { st.x.offset } else { st.offset } - was).abs();
            if moved > 1e-6 {
                st.note_source(source);
                if hand && !hand_moved.contains(&id) { hand_moved.push(id); }
            }
            if moved > 1e-3 && !hand {
                // The arm's due is taken back from the state each frame (`step_nudges`), so a
                // later arm in the same frame wins and nothing here has to keep it.
                let _ = st.nudge.arm(now);
            }
        }
    }

    /// Steps the holds an app's instant scrolls armed, and returns the earliest due one still
    /// pending: the frame that carries it resolves hover at the pointer. A held nudge asks for
    /// no frame itself, so the frame's end wakes for that one, however often the app re-armed it.
    #[doc(hidden)] pub fn step_nudges(&mut self, now: f64) -> Option<f64> {
        let mut due: Option<f64> = None;
        for st in self.scrolls.values_mut() {
            st.nudge.tick(now);
            st.hand.tick(now);
            for at in [st.nudge.due(), st.hand.due()].into_iter().flatten() {
                due = Some(due.map_or(at, |d: f64| d.min(at)));
            }
        }
        due
    }
}

impl RuntimeCore {
    #[inline]
    #[doc(hidden)] pub fn step_nudges(&mut self) -> Option<f64> {
        self.scroll.step_nudges(self.clock)
    }

    /// Wide `f64` `(x, y)` scroll offset for viewport `key` (or nearest enclosing viewport).
    pub fn scroll_offset_f64(&self, key: &str) -> Option<(f64, f64)> {
        let i = self.scroll_viewport_on(key, true, true)?;
        let st = self.scroll.scrolls.get(&self.tree.node(i).id)?;
        Some((st.x.offset, st.offset))
    }

    /// Wide `f64` `(max_x, max_y)` scroll range for viewport `key` (or nearest enclosing viewport).
    pub fn scroll_max_f64(&self, key: &str) -> Option<(f64, f64)> {
        let i = self.scroll_viewport_on(key, true, true)?;
        let st = self.scroll.scrolls.get(&self.tree.node(i).id)?;
        Some((st.x.max, st.max))
    }
}
