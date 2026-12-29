//! Where a scroll viewport stands against its bottom: `El::on_at_bottom` reports changes, and
//! `Tx::scroll_to_bottom` glides there (a chat's "jump to latest").
use super::*;

/// The glide's spring (`motion::GLIDE`) retargets each frame, so content growing under it
/// extends the trip.
/// A glide starts at most this many viewports above the bottom (a longer trip cuts first).
#[doc(hidden)] pub const GLIDE_REACH: f64 = 2.0;
/// Within this many points of the bottom a viewport counts as showing it.
#[doc(hidden)] pub const AT_BOTTOM: f64 = 1.0;
/// Slack starts closing once its stack has stopped growing for this long (seconds).
#[doc(hidden)] pub const SLACK_WAIT: f64 = 0.12;

/// A pinned fold that closes through zero overflow. Interpolate the two *clamped*
/// scroll ends on the row's spring, rather than clamping the spring each frame:
/// the latter stops everything above the fold just as everything below starts.
/// The bound belongs to this fold, not the pin: a hand taking over mid-fold can
/// scroll back from the very same position, with no change to the row geometry.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub struct FoldRange {
    #[doc(hidden)] pub row: NodeId,
    span: f32,
    #[doc(hidden)] pub start: f64,
}

impl ScrollState {
    #[doc(hidden)] pub fn retarget_fold_range(&mut self, row: NodeId, g: &GrowTrack) {
        let crosses = self.pinned() && self.max > 0.0 && self.slack.height() == 0.0
            && f64::from(g.h - g.target) > self.max;
        if crosses || self.fold_range.is_some_and(|range| range.row == row) {
            // An inner stack can shift both h and target between ticks. It
            // changes neither this fold's span nor its progress.
            let span = g.h - g.target;
            self.fold_range = (span.abs() > 1e-4).then_some(FoldRange { row, span, start: self.max });
        }
    }

    #[doc(hidden)] pub fn fold_overflow(
        &mut self,
        overflow: f64,
        grows: &HashMap<NodeId, GrowTrack>,
    ) -> f64 {
        let Some(range) = self.fold_range else { return overflow };
        if let Some(end) = range.sample(overflow, grows) { return end; }
        self.fold_range = None;
        overflow
    }
}

impl FoldRange {
    fn sample(self, overflow: f64, grows: &HashMap<NodeId, GrowTrack>) -> Option<f64> {
        let g = grows.get(&self.row).filter(|g| g.glide().is_some() && g.moving())?;
        // Project only this row to rest: replies can still grow during a fold.
        let left = f64::from(g.h - g.target);
        let end = (overflow - left).max(0.0);
        let fraction = (left / f64::from(self.span)).clamp(0.0, 1.0);
        Some(overflow.max(end + (self.start - end) * fraction))
    }
}

/// Room a pinned viewport gains at its bottom (a composer shrinking under it), held under its
/// growth stack's last row instead of carrying the rows down. Rows growing in fill it first;
/// once the stack has stopped growing for `SLACK_WAIT`, the rest closes on the growth spring.
/// Without it, a send dips the rows: the composer gives its room back faster than the new
/// row's capped growth takes it.
#[derive(Clone, Copy, Debug, Default)]
#[doc(hidden)] pub struct Slack {
    /// `h` is the slack in points, stepped toward 0 once closing.
    #[doc(hidden)] pub track: GrowTrack,
    #[doc(hidden)] pub phase: SlackPhase,
    /// The last step moved `h`, so the frame after it still counts as moving.
    #[doc(hidden)] pub stepped: bool,
    /// The viewport's presented top and bottom last frame.
    edges: Option<[f32; 2]>,
    /// The window size at the last commit: a resize lands the slack.
    #[doc(hidden)] pub window: (f32, f32),
    /// `Tx::follow_edge`: until the viewport's edges reach their layout, the rows ride them
    /// and the room they free adds no slack.
    #[doc(hidden)] pub follow: bool,
}

/// Whether the slack waits under the rows or closes on the growth spring.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum SlackPhase {
    /// Held while the stack grows, and for `SLACK_WAIT` after a row last grew (`grew_at`).
    Held { grew_at: f64 },
    /// Closing, stepped by each frame's time.
    Closing,
}

impl Default for SlackPhase {
    fn default() -> Self {
        SlackPhase::Held { grew_at: 0.0 }
    }
}

/// Done closing without the stack growing again: the wait is already over, so slack that opens
/// next closes at once.
#[doc(hidden)] pub const WAITED: SlackPhase = SlackPhase::Held {
    grew_at: f64::NEG_INFINITY,
};

impl Slack {
    #[doc(hidden)] pub fn height(&self) -> f32 {
        self.track.h
    }

    #[doc(hidden)] pub fn moving(&self) -> bool {
        (self.track.h != 0.0 && matches!(self.phase, SlackPhase::Closing)) || self.stepped
    }

    /// Animation-time instant (`self.t`) when a resting `SlackPhase::Held` wait expires and
    /// transitions to `SlackPhase::Closing`, if any.
    #[doc(hidden)] pub fn hold_wake_at(&self) -> Option<f64> {
        match self.phase {
            SlackPhase::Held { grew_at } if self.track.h > 0.0 && grew_at.is_finite() => {
                Some(grew_at + SLACK_WAIT)
            }
            _ => None,
        }
    }

    /// No slack, in a window of this size.
    #[doc(hidden)] pub fn landed(window: (f32, f32)) -> Slack {
        Slack {
            window,
            ..Slack::default()
        }
    }

    /// Keeps `h` of slack, still and with no step left to draw: none once it is under a
    /// fraction of a point.
    fn keep(&mut self, h: f32) {
        if h.abs() <= 1.0 / 128.0 {
            self.track = GrowTrack::default();
            self.phase = WAITED;
        } else {
            self.track.h = h;
            self.track.v = 0.0;
            self.track.age = 0.0;
        }
        self.stepped = false;
    }

    /// Cancels negative (borrowed) slack immediately, returning its height (<= 0.0) so the caller
    /// can fold it into the scroll offset without a visual jump.
    #[doc(hidden)] pub fn cancel_negative(&mut self) -> f32 {
        if self.track.h < 0.0 {
            let h = self.track.h;
            self.track = GrowTrack::default();
            self.phase = WAITED;
            self.stepped = false;
            h
        } else {
            0.0
        }
    }

    /// Moves the phase on at `now` with `dt` of frame time, once `h` has this frame's growth
    /// and edges: positive slack waits out growth for `SLACK_WAIT` then closes toward 0; negative
    /// slack (viewport bottom shrank, e.g. a dock opened) closes immediately toward 0 on the
    /// stack's spring so settled rows glide up instead of snapping.
    #[doc(hidden)] pub fn settle(&mut self, growing: bool, now: f64, dt: f32, spec: &crate::GrowthSpec) {
        if self.track.h.abs() <= 1.0 / 128.0 {
            self.track = GrowTrack::default();
            if matches!(self.phase, SlackPhase::Closing) {
                self.phase = WAITED;
            }
            return;
        }
        if self.track.h < 0.0 {
            if !matches!(self.phase, SlackPhase::Closing) {
                self.phase = SlackPhase::Closing;
                self.track.age = 0.0;
                self.track.v = 0.0;
            }
        } else {
            if growing {
                self.phase = SlackPhase::Held { grew_at: now };
                self.track.v = 0.0;
            }
            if let SlackPhase::Held { grew_at } = self.phase
                && now + 1e-6 >= grew_at + SLACK_WAIT
            {
                self.phase = SlackPhase::Closing;
                self.track.age = 0.0;
                self.track.v = 0.0;
            }
        }
        if let SlackPhase::Closing = self.phase {
            // Slack draws nothing, so it takes no feather. Negative slack closes upward
            // (`target > h`), which would otherwise grow one and keep `moving()` true after it lands.
            let edge = crate::StreamEdge {
                mask_max: 0.0,
                floor: 0.0,
                ..spec.edge
            };
            for step in crate::growth::substeps(dt) {
                self.track.step_by(step, spec.spring, &edge, false, false);
            }
            self.phase = if self.track.moving() {
                SlackPhase::Closing
            } else {
                self.track = GrowTrack::default();
                WAITED
            };
        }
    }
}

impl ScrollState {
    /// Lands any active bottom slack when an explicit programmatic target moves off `self.max`.
    #[inline]
    #[doc(hidden)] pub fn drop_slack_away_from_end(&mut self, to: f64) {
        if to < self.max - 1e-6 {
            self.slack = Slack::landed(self.slack.window);
        }
    }

    /// Folds the slack into `self.offset` as far as the content reaches, so the rows stay where
    /// they are drawn while a hand or an app moves them, instead of the slack closing under
    /// them. Room held past the end stays as slack: a reader inside it still shows the bottom.
    #[doc(hidden)] pub fn fold_slack(&mut self) {
        let h = f64::from(self.slack.height());
        if h == 0.0 {
            return;
        }
        let to = if h > 0.0 {
            (self.offset + h).min(self.max).max(self.offset)
        } else {
            (self.offset + h).clamp(0.0, self.max)
        };
        if to == self.offset {
            return;
        }
        let left = (self.offset + h - to) as f32;
        self.offset = to;
        self.slack.keep(left);
    }
}

/// Steps a glide toward the current bottom, or the offset `Tx::scroll_to` asked for while the
/// content reaches it. Returns whether it is still moving.
#[doc(hidden)] pub fn glide(st: &mut ScrollState, dt: f32) -> bool {
    let ScrollMode::Glide {
        v, to: aim, direct, ..
    } = st.mode
    else {
        return false;
    };
    let to = aim.offset().map_or(st.max, |to| if st.defer_upper_clamp[1] { to } else { to.min(st.max) });
    let detach = matches!(aim, GlideTo::OffsetDetached(_));
    // Content shrinking past the glide's end lands it there, rather than its speed carrying
    // it past and springing back.
    if !st.defer_upper_clamp[1] && st.offset >= st.max && to >= st.max {
        st.offset = st.max;
        st.tween[1] = None;
        st.mode = st.mode.to_rest();
        st.let_down = detach;
        return false;
    }
    let (moving, glide) = scroll_offset::step_y_glide(st, v, to, dt);
    st.mode = match glide {
        Some(v) => st.mode.to_glide_with(v, aim, direct),
        None => {
            st.let_down = detach && st.offset >= st.max - 0.5;
            st.mode.to_rest()
        }
    };
    moving
}

impl requests::ScrollTables {
    #[inline]
    #[doc(hidden)] pub fn at_bottom(&self, id: NodeId) -> Option<bool> {
        self.scrolls
            .get(&id)
            .map(|st| st.offset >= st.max - AT_BOTTOM)
    }
}

impl RuntimeCore {
    /// The scroll viewport `key` names (`Node::named`), or the nearest one containing it.
    #[doc(hidden)] pub fn scroll_viewport(&self, key: &str) -> Option<usize> {
        let mut i = self.find_named_node(key, |i| !self.subtree_exiting(i))?;
        loop {
            if self.tree.node(i).scroll.is_some() && self.tree.node(i).scroll_axes.y() {
                return Some(i);
            }
            i = self.tree.node(i).parent()?;
        }
    }

    #[doc(hidden)] pub fn scroll_to_bottom(
        &mut self,
        app: &mut dyn AppDriver,
        requests: Vec<(String, bool)>,
    ) {
        self.resolve_stale_virtuals_for_viewports(app, requests.iter().map(|(k, _)| k.as_str()));
        // This frame's commit may have changed the content: measure the extent first.
        self.step_scroll(0.0);
        struct BottomTarget {
            id: NodeId,
            animated: bool,
            sticky: bool,
            view_h: f64,
            start: f64,
            glide: Option<f32>,
            prev_disarmed: Option<std::rc::Rc<str>>,
        }
        let mut targets: Vec<BottomTarget> = Vec::new();
        for (key, animated) in requests {
            let Some(i) = self.scroll_viewport(&key) else {
                continue;
            };
            let (id, sticky, view_h) = (
                self.tree.node(i).id,
                self.tree.node(i).scroll.is_some_and(|s| s.stick_bottom),
                f64::from(self.node_h(self.tree.node(i))),
            );
            self.scroll.cancel_viewport(self.tree.node(i).path.as_str(), Some(id));
            let active_stop = self.tree.node(i)
                .stick_bottom_stop
                .as_ref()
                .map(|(k, _)| std::rc::Rc::clone(k));
            let Some(st) = self.scroll.scrolls.get_mut(&id) else {
                continue;
            };
            let prev_disarmed = targets
                .iter()
                .find(|t| t.id == id)
                .map_or_else(|| st.stop.snapshot(), |t| t.prev_disarmed.clone());
            // Temporarily disarm the active stop key while probing the bottom virtual window so
            // intermediate `step_scroll(0.0)` calls never snap `st.offset` back up mid-request.
            if let Some(ref stop_key) = active_stop {
                st.stop.disarm(stop_key);
            }
            targets.push(BottomTarget {
                id,
                animated,
                sticky,
                view_h,
                start: st.offset,
                glide: st.glide(),
                prev_disarmed,
            });
            // Stand at the bottom first so a virtual list mounts and measures its tail rows,
            // which can differ from the estimate: the trip below then ends at the true bottom.
            st.offset = st.max;
            st.pin();
        }
        if !self.scroll.stop_reanchor.is_empty() {
            self.scroll
                .stop_reanchor
                .retain(|(id, _)| !targets.iter().any(|t| t.id == *id));
        }
        for _ in 0..3 {
            if !self.virtual_window_changed() {
                break;
            }
            self.commit_virtual_scroll(app, &Tx::default());
            self.step_scroll(0.0);
            for t in &targets {
                if let Some(st) = self.scroll.scrolls.get_mut(&t.id) {
                    st.offset = st.max;
                }
            }
        }
        let (mut restored, mut instant_moved) = (Vec::with_capacity(targets.len()), false);
        for t in targets {
            let snap_end = (!t.sticky)
                .then(|| self.tree.slot_of_id(t.id))
                .flatten()
                .filter(|&vi| self.snap_axis_active(vi, false))
                .map(|vi| {
                    let max = self.scroll.scrolls.get(&t.id).map_or(0.0, |st| st.max);
                    self.snap_offset_target(vi, false, max, max)
                });
            let Some(st) = self.scroll.scrolls.get_mut(&t.id) else { continue; };
            st.clear_fling_axis(1);
            let end = snap_end.unwrap_or(st.max);
            let needs_glide = if snap_end.is_some() {
                (end - t.start).abs() > 0.5
            } else {
                st.max - t.start > 0.5
            };
            // A settled frame (a window showing or uncovering) lands at the end.
            if t.animated && !self.reduced_motion && !self.settled && needs_glide {
                st.offset = t
                    .start
                    .clamp(end - GLIDE_REACH * t.view_h, end + GLIDE_REACH * t.view_h);
                if (st.offset - t.start).abs() > 1e-6 {
                    st.note_source(crate::ScrollSource::Programmatic);
                }
                let aim = snap_end.map_or(GlideTo::Bottom, GlideTo::Offset);
                st.mode = st.mode.to_glide(t.glide.unwrap_or(0.0), aim);
                st.spring = None; st.tween[1] = None;
            } else {
                if (end - t.start).abs() > 1e-6 {
                    st.note_source(crate::ScrollSource::Programmatic);
                    st.frame_scroll_motion = true;
                    instant_moved = true;
                }
                st.offset = end;
                if t.sticky { st.pin() } else { st.mode = st.mode.to_rest() }
            }
            restored.push((t.id, t.prev_disarmed));
        }
        if instant_moved { let fid = self.frame.last_outer_frame_id(); if fid != 0 { self.scroll.scroll_motion_frame = fid; } }
        if self.virtual_window_changed() {
            self.commit_virtual_scroll(app, &Tx::default());
            self.step_scroll(0.0);
        }
        for (id, prev_disarmed) in restored {
            if let Some(st) = self.scroll.scrolls.get_mut(&id) {
                st.stop.restore(prev_disarmed);
            }
            if let Some(i) = self.tree.slot_of_id(id) {
                self.disarm_stop_if_past(i);
            }
        }
    }

    /// `Tx::scroll_page`: each viewport moves by its requested pages.
    #[doc(hidden)] pub fn scroll_pages(
        &mut self,
        app: &mut dyn AppDriver,
        requests: Vec<(String, i32, crate::ScrollSource)>,
        instant: bool,
    ) {
        self.resolve_stale_virtuals_for_viewports(app, requests.iter().map(|(k, ..)| k.as_str()));
        // This frame's commit may have changed the content: measure the extent first.
        self.step_scroll(0.0);
        for (key, pages, source) in requests {
            let Some(i) = self.scroll_viewport(&key) else {
                continue;
            };
            self.page_to_with_instant(i, source, instant, |offset, _, page| {
                offset + page * f64::from(pages)
            });
        }
        if self.virtual_window_changed() {
            self.commit_virtual_scroll(app, &Tx::default());
            self.step_scroll(0.0);
        }
    }

    /// The offset to draw stuck-to-bottom viewport `i` at, whose presented bottom edge is
    /// `bottom`: layout's offset keeps the content's target bottom on the viewport's target
    /// bottom, but while either is still animating (the viewport resizing under a banner)
    /// that would jump the rows and slide them back. This keeps the presented edges together.
    ///
    /// Rows that sat on the bottom hold it as the content crosses between overflowing and
    /// fitting: while they still end on the bottom (`justify_end`), or until the content's top
    /// would carry them above it, after which they ride the content's top. The offset goes
    /// negative while fitting rows sit low in a box that has not shrunk yet.
    #[doc(hidden)] pub fn stuck_offset(&self, i: usize, bottom: f32) -> Option<f64> {
        self.stuck_offset_with_lag(i, bottom).map(|(offset, _)| offset)
    }

    /// A held offset can be negative even at rest. Return the presentation lag separately.
    #[doc(hidden)] pub fn stuck_offset_with_lag(&self, i: usize, bottom: f32) -> Option<(f64, f64)> {
        let n = self.tree.node(i);
        let st = self.scroll.scrolls.get(&n.id).filter(|st| st.pinned())?;
        if !n.scroll.is_some_and(|s| s.stick_bottom) {
            return None;
        }
        let c = self.scroll_content(i)?;
        let lag = self.stuck_lag(i, c, bottom)?;
        // Apply the viewport's presentation lag before clamping either end.
        // A composer resize must not translate a fold already inside the viewport.
        if let Some(range) = st.fold_range
            && let Some(end) = range.sample(self.scroll_overflow(i) + lag, &self.motion.grows)
        {
            return Some((end, lag));
        }
        // How far the rows end above the bottom in the layout (negative past it), beside the
        // stack's own bottom padding and border.
        let vp_path = &n.path;
        let content_bottom = self
            .scroll_children(i)
            .map(|k| {
                let pad = self
                    .motion
                    .stacks
                    .get(&self.tree.node(k).id)
                    .map_or(0.0, |s| {
                        (s.pad_bottom - self.node_inset(self.tree.node(k))[3])
                            .max(0.0)
                    });
                f64::from(self.node_target(k)[3] - pad)
                    + self.virtual_omitted_under(k, vp_path)
            })
            .reduce(f64::max)?;
        let short = f64::from(self.node_target(i)[3] - self.scroll_end_inset_y(i)) - content_bottom;
        // Stuck on a shrinking stack's end: the rows' last fraction collapses under it (see `step_scroll`).
        let stack_growing = st.laid().is_some() && self.viewport_growing(i);
        let end = st
            .collapse_tail_end(st.laid(), stack_growing)
            .unwrap_or(f64::INFINITY);
        let offset = if st.held && (short <= 0.5 || lag - short >= -0.5) {
            Some(self.scroll_overflow(i).min(end) + lag)
        } else if st.max > 0.0 {
            Some((st.max.min(end) + lag).max(0.0))
        } else {
            // Content that fits the viewport's layout can still reach past its presented bottom
            // while the viewport grows toward it (a composer shrinking after a send): follow it
            // from there, not from when the layout overflows, which landed the gap in one frame.
            let at = self.scroll_overflow(i).min(end) + lag;
            (at > 0.0).then_some(at)
        }?;
        Some((offset, lag))
    }

    /// The offset that draws viewport `i`'s content bottom on its presented bottom `bottom`.
    #[doc(hidden)] pub fn bottom_offset(&self, i: usize, bottom: f32) -> Option<f64> {
        let c = self.scroll_content(i)?;
        Some(self.scroll_overflow(i) + self.stuck_lag(i, c, bottom)?)
    }

    /// Scroll viewport `i`'s present direct children.
    #[doc(hidden)] pub fn scroll_children(&self, i: usize) -> impl Iterator<Item = usize> + '_ {
        let parent_present = self.tree.is_present(i);
        self.tree.children(i).filter(move |&j| {
            let id = self.tree.node(j).id;
            !(parent_present && self.tree.is_exiting(j)) && !self.is_exiting(id) && self.scene_contains_at(j, id)
        })
    }

    /// Scroll viewport `i`'s growth-stack child, or the child that supplies its content end.
    #[doc(hidden)] pub fn scroll_content(&self, i: usize) -> Option<usize> {
        let view = self.node_target(i);
        self.scroll_stack(i).or_else(|| {
            self.scroll_children(i).max_by(|&a, &b| {
                let end = |c: usize| {
                    let nt = self.node_target(c);
                    f64::from(nt[1] - view[1])
                        + self
                            .stack_extent(c)
                            .unwrap_or(f64::from(nt[3] - nt[1]))
                };
                end(a).total_cmp(&end(b))
            })
        })
    }

    /// Scroll viewport `i`'s growth-stack child, if any.
    #[doc(hidden)] pub fn scroll_stack(&self, i: usize) -> Option<usize> {
        self.scroll_children(i)
            .find(|&c| self.tree.node(c).growth.is_some())
    }

    /// Whether any growth stack inside vertical scroll viewport `s` (without crossing a nested
    /// vertical scroll viewport) currently has rows growing toward taller targets.
    #[doc(hidden)] pub fn viewport_growing(&self, s: usize) -> bool {
        if self.motion.stacks.is_empty() {
            return false;
        }
        if self
            .scroll_stack(s)
            .and_then(|c| self.motion.stacks.get(&self.tree.node(c).id))
            .is_some_and(|st| st.growing)
        {
            return true;
        }
        self.motion.stacks.iter().any(|(id, st)| {
            st.growing
                && self
                    .tree
                    .slot_of_id(*id)
                    .is_some_and(|c| self.viewport_of(c) == Some(s))
        })
    }

    /// Whether any growth stack inside vertical scroll viewport `s` (without crossing a nested
    /// vertical scroll viewport) currently has active row growth, climbs, or slides.
    #[doc(hidden)] pub fn viewport_growth_moving(&self, s: usize) -> bool {
        if !self.motion.has_active_growth {
            return false;
        }
        if self
            .scroll_stack(s)
            .and_then(|c| self.motion.stacks.get(&self.tree.node(c).id))
            .is_some_and(|st| st.moving || st.growing || st.slides.shifts().next().is_some())
        {
            return true;
        }
        self.motion.stacks.iter().any(|(id, st)| {
            (st.moving || st.growing || st.slides.shifts().next().is_some())
                && self
                    .tree
                    .slot_of_id(*id)
                    .is_some_and(|c| self.viewport_of(c) == Some(s))
        })
    }

    /// How much further content `c` of viewport `i` has to travel to its layout than the
    /// viewport's presented bottom `bottom` has.
    fn stuck_lag(&self, i: usize, c: usize, bottom: f32) -> Option<f64> {
        let top = self.scene_presented_at(c, self.tree.node(c).id)?.rect.edges()[1];
        Some(f64::from(
            (top - self.node_target(c)[1]) - (bottom - self.node_target(i)[3]),
        ))
    }

    /// Earliest animation-time instant (`self.t`) when any live, visible, pinned `stick_bottom`
    /// viewport's `SlackPhase::Held` wait expires and starts closing.
    #[doc(hidden)] pub fn slack_hold_wake_at(&self) -> Option<f64> {
        if !self.frame.live.visible() || self.reduced_motion || self.time_scale <= 0.0 {
            return None;
        }
        let touch = self.pointer.touch_scroll();
        let mut earliest: Option<f64> = None;
        for (&id, st) in &self.scroll.scrolls {
            if !st.pinned() || st.slack.moving() {
                continue;
            }
            let Some(at) = st.slack.hold_wake_at().filter(|&at| at > self.t) else {
                continue;
            };
            let Some(i) = self.tree.slot_of_id(id) else {
                continue;
            };
            let n = self.tree.node(i);
            let Some(sp) = n.scroll else { continue };
            if !sp.stick_bottom
                || !n.scroll_axes.y()
                || n.hidden()
                || self.subtree_exiting(i)
                || n.instant_changes()
            {
                continue;
            }
            if !matches!(
                scroll_touch::TouchScroll::hold_for(touch, id, false),
                scroll_touch::TouchHold::None
            ) {
                continue;
            }
            let Some(c) = self.scroll_content(i) else {
                continue;
            };
            if self.tree.node(c).instant_changes()
                || self.tree.node(c).growth.is_none()
                || !self.motion.stacks.contains_key(&self.tree.node(c).id)
                || self.scene_presented_at(i, id).is_none()
            {
                continue;
            }
            earliest = Some(earliest.map_or(at, |prev| prev.min(at)));
        }
        earliest
    }

    /// Steps stick-to-bottom viewport `i`'s `Slack` after its offset. Returns whether any is left.
    #[doc(hidden)] pub fn step_slack(&mut self, i: usize, dt: f32) -> bool {
        let id = self.tree.node(i).id;
        if self
            .scroll
            .scrolls
            .get(&id)
            .is_some_and(|st| !st.pinned() && st.slack.height() == 0.0 && !st.slack.moving())
        {
            if let Some(st) = self.scroll.scrolls.get_mut(&id) {
                st.slack.edges = None;
                st.slack.follow = false;
            }
            return false;
        }
        // `Tx::follow_edge` ends once the viewport's frame rests, even off its layout (under a
        // moved ancestor), or once its edges reach their layout.
        let frame_moving = self.scene.store().is_animating(id, prop::FRAME);
        let Some(c) = self.scroll_content(i) else {
            if let Some(st) = self.scroll.scrolls.get_mut(&id) {
                st.slack = Slack::landed(st.slack.window);
            }
            return false;
        };
        let instant = self.reduced_motion
            || self.tree.node(i).instant_changes()
            || self.tree.node(c).instant_changes();
        let stack = self.tree.node(c)
            .growth
            .as_deref()
            .copied()
            .and_then(|spec| Some((spec, self.motion.stacks.get_mut(&self.tree.node(c).id)?)));
        let view = scene_access::presented_at(scene_access::SceneReadCtx::new(&self.tree, &self.commit.layout, &self.scene), i, id).map(|p| p.rect.edges());
        let (Some((spec, stack)), Some(view), false) = (stack, view, instant) else {
            if let Some(st) = self.scroll.scrolls.get_mut(&id) {
                st.slack = Slack::landed(st.slack.window);
            }
            return false;
        };
        let grown = std::mem::take(&mut stack.grown);
        let growing = stack.growing;
        let stack_pad_bottom = stack.pad_bottom;
        let pad = (stack_pad_bottom - self.node_inset(self.tree.node(c))[3]).max(0.0);
        let vp_pad = self.scroll_end_inset_y(i);
        let (target, ct) = (self.node_target(i), self.node_target(c));
        let short = target[3] - vp_pad - (ct[3] - pad);
        let top_c = self.scene_presented_at(c, self.tree.node(c).id)
            .map_or(view[1], |p| p.rect.edges()[1]);
        let limit = top_c + (ct[3] - ct[1] - pad) + vp_pad;
        let now = self.t;
        let Some(st) = self.scroll.scrolls.get_mut(&id) else {
            return false;
        };
        let pinned = st.pinned();
        let [top, bottom] = [view[1], view[3]];
        if !pinned {
            // A reader who left the bottom keeps the rows where they are drawn: the slack folds
            // into their offset rather than closing under them. What is left past the end waits
            // for them to pin again.
            st.fold_slack();
            st.slack.edges = Some([top, bottom]);
            st.slack.follow = false;
            st.slack.stepped = false;
            return st.slack.height() != 0.0 && !st.let_down;
        }
        let min_h = -(st.offset as f32).max(0.0);
        let s = &mut st.slack;
        let h0 = s.track.h;
        // Room the bottom edge gains (b1 > b0) or loses (b1 < b0, e.g. a dock opening) joins
        // signed slack, less the viewport moving the same way with it.
        let mut edge_delta = 0.0f32;
        if let Some([top0, bottom0]) = s.edges
            && !s.follow
        {
            let (b0, b1) = if short > 0.5 || bottom < bottom0 {
                (bottom0.min(limit), bottom.min(limit))
            } else {
                (bottom0, bottom)
            };
            // A top edge moving alone (a banner pushing the list's top down) adds none.
            let d = if b1 >= b0 {
                (b1 - b0 - (top - top0).max(0.0)).max(0.0)
            } else {
                (b1 - b0 - (top - top0).min(0.0)).min(0.0)
            };
            if st.held || d < 0.0 {
                edge_delta = d;
            }
        }
        let h = if edge_delta >= 0.0 {
            // Freed room and positive slack are filled by this frame's growth first,
            // clamped at 0 so normal growth never creates negative slack.
            let base = s.track.h + edge_delta;
            if base > 0.0 {
                (base - grown).max(0.0)
            } else {
                base
            }
        } else {
            // Shrinking viewport borrows room into negative slack without subtracting growth.
            let base = if s.track.h > 0.0 {
                (s.track.h - grown).max(0.0)
            } else {
                s.track.h
            };
            base + edge_delta
        };
        s.track.h = h.max(min_h);
        if (h0 < 0.0 && s.track.h > 0.0) || (h0 > 0.0 && s.track.h < 0.0) {
            s.track.v = 0.0;
            s.track.age = 0.0;
            // Borrowed room turned into freed room: wait out growth as fresh slack does.
            if h0 < 0.0 {
                s.phase = if growing {
                    SlackPhase::Held { grew_at: now }
                } else {
                    WAITED
                };
            }
        }
        s.edges = Some([top, bottom]);
        if s.follow
            && (!frame_moving
                || ((top - target[1]).abs() < 0.01 && (bottom - target[3]).abs() < 0.01))
        {
            s.follow = false;
        }
        s.settle(growing, now, dt, &spec);
        let stepped = (s.track.h - h0).abs() > 1e-5;
        s.stepped = stepped;
        let moving = s.moving();
        if stepped {
            st.note_source(crate::ScrollSource::Programmatic);
        }
        moving
    }
}

#[path = "bottom/reports.rs"]
#[doc(hidden)] pub mod reports;
