//! Wheel, notch, glide and fling entry, and the scroll chain they target.

use super::*;
use crate::runtime::scroll::snap as scroll_snap;

/// The viewport a wheel delta scrolls (`id`) at `now`, whether it continues the run, and whether it sticks to its bottom.
struct WheelPick {
    now: f64,
    id: NodeId,
    held: bool,
    stick: bool,
}

/// Whether `path` is the element at `scope` or one inside it, by the paths' own segments (so
/// `area/list` isn't inside `area/listx`).
fn within(path: &str, scope: &str) -> bool {
    path.strip_prefix(scope)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// Sanitizes vertical bounds, offset, and slack before `ScrollState::fold_slack` clamps against `max`.
fn fold_slack_sanitized(st: &mut ScrollState) -> f64 {
    let max = scroll_snap::clamp_max(st.max);
    st.max = max;
    if !st.offset.is_finite() { st.offset = 0.0; }
    if !st.slack.height().is_finite() { st.slack = scroll_bottom::Slack::landed(st.slack.window); }
    st.fold_slack();
    max
}

impl RuntimeCore {
    /// Whether node `i` is a live, reachable scroll viewport on the horizontal or vertical axis.
    #[doc(hidden)] pub fn is_scroll_viewport(&self, i: usize, horizontal: bool) -> bool {
        let n = self.tree.node(i);
        n.scroll.is_some()
            && n.scroll_axes.has(horizontal)
            && !self.subtree_exiting(i)
            && self.allowed(i)
    }

    /// Like [`Self::is_scroll_viewport`], also allowing viewports behind modals opted into
    /// [`crate::El::modal_wheel_through`].
    #[doc(hidden)] pub fn is_wheel_scroll_viewport(&self, i: usize, horizontal: bool) -> bool {
        let n = self.tree.node(i);
        n.scroll.is_some() && n.scroll_axes.has(horizontal) && !self.subtree_exiting(i) && self.wheel_allowed(i)
    }

    /// Configured [`crate::OverscrollBehavior`] for live node `i` on `horizontal`.
    #[inline]
    #[doc(hidden)] pub fn node_overscroll(
        &self,
        i: usize,
        horizontal: bool,
    ) -> crate::OverscrollBehavior {
        self.tree.node(i).scroll_edges.overscroll(horizontal)
    }

    /// Configured [`crate::OverscrollBehavior`] for live viewport `id` on `horizontal`, defaulting
    /// to [`crate::OverscrollBehavior::Auto`] when `id` is not in the live tree.
    #[inline]
    #[doc(hidden)] pub fn viewport_overscroll(
        &self,
        id: NodeId,
        horizontal: bool,
    ) -> crate::OverscrollBehavior {
        self.tree
            .slot_of_id(id)
            .map_or(crate::OverscrollBehavior::Auto, |i| {
                self.node_overscroll(i, horizontal)
            })
    }

    /// Whether viewport `id` permits local elastic rubber-banding on `horizontal`.
    #[inline]
    #[doc(hidden)] pub fn allows_rubber_band(&self, id: NodeId, horizontal: bool) -> bool {
        self.viewport_overscroll(id, horizontal)
            .allows_rubber_band()
    }

    /// Whether any live, reachable scroll viewport on `horizontal` in the wheel chain from `(x, y)`
    /// stops scroll chaining ([`crate::OverscrollBehavior::Contain`] or
    /// [`crate::OverscrollBehavior::None`]).
    #[doc(hidden)] pub fn scroll_chain_contained(
        &self,
        x: f32,
        y: f32,
        horizontal: bool,
        start: crate::runtime::gesture_dispatch::WheelStart,
    ) -> bool {
        let mut at = match start {
            crate::runtime::gesture_dispatch::WheelStart::At(s) => s,
            crate::runtime::gesture_dispatch::WheelStart::Unknown => self.wheel_chain_start(x, y),
        };
        let stay_in_modal = at.is_some_and(|s| self.modal_member(s));
        let mut handed = false;
        while let Some(i) = at {
            let vp = if stay_in_modal { self.is_scroll_viewport(i, horizontal) } else { self.is_wheel_scroll_viewport(i, horizontal) };
            if vp && self.node_overscroll(i, horizontal).stops_chaining() { return true; }
            let n = self.tree.node(i);
            let hand = (!handed)
                .then(|| n.wheel_scrolls.as_deref())
                .flatten()
                .and_then(|key| self.wheel_scroll_viewport(i, key))
                .filter(|&j| j != i);
            handed |= hand.is_some();
            if hand.is_none() && n.handlers.get().is_some_and(|h| h.modal.is_some()) { break; }
            at = hand.or_else(|| n.parent());
        }
        false
    }

    /// Walks up from `start` through ancestors to the first live, reachable scroll viewport on
    /// `horizontal` whose scroll state satisfies `has_room`.
    ///
    /// Stops without chaining past any scroll viewport on `horizontal` whose
    /// [`crate::OverscrollBehavior`] is `Contain` or `None`.
    ///
    /// An element that names the viewport it scrolls (`El::wheel_scrolls`, an overlay scroll bar's
    /// track beside the viewport it follows) hands the wheel to that viewport first, then chains on
    /// up from it as a wheel over the viewport itself does. One hand-off, so it can't loop.
    #[doc(hidden)] pub fn scroll_in_chain(
        &self,
        mut at: Option<usize>,
        horizontal: bool,
        has_room: impl Fn(usize, &ScrollState) -> bool,
    ) -> Option<NodeId> {
        let stay_in_modal = at.is_some_and(|s| self.modal_member(s));
        let mut handed = false;
        while let Some(i) = at {
            let vp = if stay_in_modal { self.is_scroll_viewport(i, horizontal) } else { self.is_wheel_scroll_viewport(i, horizontal) };
            if vp {
                if self.scroll.scrolls.get(&self.tree.node(i).id).is_some_and(|st| has_room(i, st)) {
                    return Some(self.tree.node(i).id);
                }
                if self.node_overscroll(i, horizontal).stops_chaining() {
                    return None;
                }
            }
            let n = self.tree.node(i);
            let hand = (!handed)
                .then(|| n.wheel_scrolls.as_deref())
                .flatten()
                .and_then(|key| self.wheel_scroll_viewport(i, key))
                .filter(|&j| j != i);
            handed |= hand.is_some();
            if hand.is_none() && n.handlers.get().is_some_and(|h| h.modal.is_some()) { break; }
            at = hand.or_else(|| n.parent());
        }
        None
    }

    /// The element keyed `key` that a wheel over element `from` naming it (`El::wheel_scrolls`)
    /// scrolls: `key` looked up inside `from` itself, then inside each of its ancestors, innermost
    /// first, so a wheel over a bar finds the viewport beside it rather than the first element
    /// keyed alike elsewhere (two panes, or every wide markdown table, can key their viewport
    /// `scroll`). The first scope that holds one decides: a match on its way out or inert hands
    /// the wheel nowhere rather than to another pane's. Named as `Tx::scroll_into_view` names one.
    #[doc(hidden)] pub fn wheel_scroll_viewport(
        &self,
        from: usize,
        key: &str,
    ) -> Option<usize> {
        let mut at = Some(from);
        while let Some(a) = at {
            let scope = &self.tree.node(a).path;
            if let Some(i) = self
                .tree
                .find_slot(|n| n.named(key) && within(&n.path, scope))
            {
                let ok = if self.modal_member(from) { self.allowed(i) } else { self.wheel_allowed(i) };
                return (!self.subtree_exiting(i) && ok).then_some(i);
            }
            at = self.tree.node(a).parent();
        }
        None
    }

    /// The innermost vertical scroll viewport at (x, y).
    #[doc(hidden)] pub fn scroll_at(&self, x: f32, y: f32) -> Option<NodeId> {
        self.scroll_at_axis(x, y, false)
    }

    /// The innermost scroll viewport at (x, y) that moves on the horizontal axis or the vertical,
    /// walking up from [`Self::chain_start`] so raised/anchored overlays occlude viewports beneath.
    /// One whose content fits on that axis is passed over for the one around it, as Chromium
    /// skips a scroller with nothing to scroll: a list of sections, each its own viewport as
    /// tall as its rows, scrolls from over any row.
    #[doc(hidden)] pub fn scroll_at_axis(
        &self,
        x: f32,
        y: f32,
        horizontal: bool,
    ) -> Option<NodeId> {
        self.scroll_at_axis_from(
            x,
            y,
            horizontal,
            crate::runtime::gesture_dispatch::WheelStart::Unknown,
        )
    }

    /// [`Self::scroll_at_axis`], with where its chain starts when the caller already found it.
    #[doc(hidden)] pub fn scroll_at_axis_from(
        &self,
        x: f32,
        y: f32,
        horizontal: bool,
        start: crate::runtime::gesture_dispatch::WheelStart,
    ) -> Option<NodeId> {
        let at = match start {
            crate::runtime::gesture_dispatch::WheelStart::At(s) => s,
            crate::runtime::gesture_dispatch::WheelStart::Unknown => self.wheel_chain_start(x, y),
        };
        self.scroll_in_chain(
            at,
            horizontal,
            |_, st| if horizontal { st.x.max } else { st.max } > 0.0,
        )
    }

    /// Horizontal intent needs room in its direction; the caller resolves opening slop.
    #[doc(hidden)] pub fn wheel_x_target(
        &self,
        x: f32,
        y: f32,
        dx: f32,
        dy: f32,
        start: crate::runtime::gesture_dispatch::WheelStart,
    ) -> Option<NodeId> {
        if !x.is_finite() || !y.is_finite() || !dx.is_finite() || !dy.is_finite() || dx.abs() <= dy.abs() { return None; }
        let at = match start {
            crate::runtime::gesture_dispatch::WheelStart::At(s) => s,
            crate::runtime::gesture_dispatch::WheelStart::Unknown => self.wheel_chain_start(x, y),
        };
        self.scroll_in_chain(at, true, |_, st| {
            let cur = match st.x.motion {
                XMotion::Wheel(c) => c.target(),
                _ => st.x.offset,
            };
            st.x.max > 0.0
                && if st.x.toward(f64::from(dx)) > 0.0 {
                    cur + 0.5 < st.x.max
                } else {
                    cur > 0.5
                }
        })
    }

    /// For an unconsumed, non-precise, purely vertical mouse wheel (`!precise`, no `Ctrl` or
    /// `Shift`, `dx == 0`, `dy != 0`), returns the innermost live, reachable horizontal-only
    /// viewport opted into [`crate::El::scroll_x_wheel`] that has logical room in `dy`'s direction,
    /// together with the physical `dx` to pass to horizontal scrolling (inverted in `Flow::Rtl` so
    /// wheel-down advances logically toward the end).
    ///
    /// Stops at any closer vertical scroller with room and defers to an active vertical wheel run
    /// so an opted-in strip sliding under a stationary cursor cannot hijack page scrolling.
    #[doc(hidden)] pub fn wheel_x_from_vertical(
        &mut self,
        ev: crate::WheelEvent,
        start: crate::runtime::gesture_dispatch::WheelStart,
    ) -> Option<(NodeId, f32)> {
        if ev.precise
            || ev.mods.ctrl
            || ev.mods.shift
            || ev.dx != 0.0
            || ev.dy == 0.0
            || !ev.dy.is_finite()
        {
            return None;
        }
        let now = self.now_clock();
        if self
            .scroll
            .wheel_vertical_run(now, ev.x, ev.y, ev.dy, ev.mods, false)
            .is_some_and(|id| {
                self.tree
                    .slot_of_id(id)
                    .is_some_and(|i| self.is_wheel_scroll_viewport(i, false))
            })
        {
            return None;
        }
        let mut at = match start {
            crate::runtime::gesture_dispatch::WheelStart::At(s) => s,
            crate::runtime::gesture_dispatch::WheelStart::Unknown => self.wheel_chain_start(ev.x, ev.y),
        };
        let stay_in_modal = at.is_some_and(|s| self.modal_member(s));
        let mut handed = false;
        while let Some(i) = at {
            let n = self.tree.node(i);
            let ok = if stay_in_modal { self.allowed(i) } else { self.wheel_allowed(i) };
            if n.scroll.is_some() && !self.subtree_exiting(i) && ok
                && let Some(st) = self.scroll.scrolls.get(&n.id)
            {
                if n.scroll_axes == crate::el::ScrollAxes::X && n.scroll_edges.x_wheel {
                    let cur = match st.x.motion {
                        XMotion::Wheel(c) => c.target(),
                        _ => st.x.offset,
                    };
                    let has_room = st.x.max > 0.0
                        && if ev.dy < 0.0 {
                            cur + 0.5 < st.x.max
                        } else {
                            cur > 0.5
                        };
                    if has_room || n.scroll_edges.overscroll_x.stops_chaining() {
                        let mapped_dx = match st.x.flow {
                            crate::el::Flow::Ltr => ev.dy,
                            crate::el::Flow::Rtl => -ev.dy,
                        };
                        return Some((n.id, mapped_dx));
                    }
                } else if n.scroll_axes.y() {
                    let cur = st.mode.wheel().map_or(st.offset, |c| c.target());
                    let has_room = st.max > 0.0 && if ev.dy > 0.0 { cur > 0.0 } else { cur < st.max };
                    if has_room || n.scroll_edges.overscroll_y.stops_chaining() {
                        return None;
                    }
                }
            }
            let hand = (!handed)
                .then(|| n.wheel_scrolls.as_deref())
                .flatten()
                .and_then(|key| self.wheel_scroll_viewport(i, key))
                .filter(|&j| j != i);
            handed |= hand.is_some();
            if hand.is_none() && n.handlers.get().is_some_and(|h| h.modal.is_some()) { break; }
            at = hand.or_else(|| n.parent());
        }
        None
    }

    /// Innermost vertical viewport in the hit chain that still has room to scroll along `dy`.
    #[doc(hidden)] pub fn wheel_target(
        &self,
        x: f32,
        y: f32,
        dy: f32,
        start: crate::runtime::gesture_dispatch::WheelStart,
    ) -> Option<NodeId> {
        if !x.is_finite() || !y.is_finite() || !dy.is_finite() { return None; }
        let at = match start {
            crate::runtime::gesture_dispatch::WheelStart::At(s) => s,
            crate::runtime::gesture_dispatch::WheelStart::Unknown => self.wheel_chain_start(x, y),
        };
        self.scroll_in_chain(at, false, |_, st| {
            let cur = st.mode.wheel().map_or(st.offset, |c| c.target());
            st.max > 0.0 && if dy > 0.0 { cur > 0.0 } else { cur < st.max }
        })
    }

    /// Wheel or trackpad delta in points (positive `dy` moves content down, like a browser's
    /// negative deltaY). Applied 1:1: the platform supplies its own momentum phases. A run of
    /// deltas keeps to the viewport it began on (`WheelLock::vertical_run`), even at its end.
    pub fn wheel(&mut self, x: f32, y: f32, dy: f32) { if x.is_finite() && y.is_finite() && dy.is_finite() { self.observe_pointer_scroll(x, y, |rt| rt.wheel_inner(x, y, dy)); } }
    fn wheel_inner(&mut self, x: f32, y: f32, dy: f32) {
        if !self.pointer.is_touch_input() { self.sync_primary_pointer(cx::PrimaryPointer::Hover); }
        let (x, y) = self.locked_point(x, y);
        let phased = self.scroll.wheel_phased();
        let momentum = self.scroll.wheel_momentum();
        if dy != 0.0 {
            let ev = crate::WheelEvent::new(0.0, dy)
                .at(x, y)
                .momentum(momentum)
                .time(Some(self.event_time_for(false)));
            if self.dismiss_modal_on_wheel(self.scroll.wheel_gesture(), ev, phased, false) {
                return;
            }
        }
        self.wheel_from(
            x,
            y,
            dy,
            crate::Mods::default(),
            phased,
            momentum,
            crate::runtime::gesture_dispatch::WheelStart::Unknown,
        );
    }

    /// [`Self::wheel`], with where its chain starts when the caller already found it.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn wheel_from(
        &mut self,
        x: f32,
        y: f32,
        dy: f32,
        mods: crate::Mods,
        phased: bool,
        momentum: bool,
        start: crate::runtime::gesture_dispatch::WheelStart,
    ) {
        self.wheel_from_inner(x, y, dy, mods, phased, momentum, start, false, None);
    }

    #[allow(clippy::too_many_arguments)]
    fn wheel_from_inner(
        &mut self,
        x: f32,
        y: f32,
        dy: f32,
        mods: crate::Mods,
        phased: bool,
        momentum: bool,
        start: crate::runtime::gesture_dispatch::WheelStart,
        snap_rigid: bool, ticks: Option<f32>,
    ) {
        if !x.is_finite() || !y.is_finite() || !dy.is_finite() { return; }
        if phased && !snap_rigid && self.uses_host_trackpad()
            && self.host_trackpad_wheel_y(x, y, dy, mods, momentum, start)
        {
            return;
        }
        self.wheel_input_begins();
        let Some(WheelPick {
            now,
            id,
            held,
            stick,
        }) = self.wheel_run(x, y, dy, mods, phased, start)
        else {
            if let Some(id) = self.scroll_at_axis_from(x, y, false, start) {
                self.cancel_and_halt_glide_reveal_for(id);
            }
            if dy < 0.0 {
                self.rearm_stick_bottom_on_wheel_down(x, y, start);
            }
            return;
        };
        let (dy, snap_rem) = if snap_rigid {
            let Some((d, rem)) = self.consume_wheel_snap_delta(id, false, -f64::from(dy), ticks, now) else { return; };
            (-d as f32, rem)
        } else { (dy, (0.0, 0.0, f64::NEG_INFINITY)) };
        self.cancel_glide_reveal_for(id);
        self.interrupt_scroll_coast(Some((id, false)));
        let track_hand = self.tracks_hand_scroll_hover();
        let Some(st) = self.scroll.scrolls.get_mut(&id) else { return; };
        let before_fold = st.offset;
        let max = fold_slack_sanitized(st);
        let before = scroll_snap::clean_intended(st.offset, max);
        let next = before - f64::from(dy);
        st.offset = if next.is_finite() { next.clamp(0.0, max) } else { before };
        let moved = st.offset != before || before != before_fold;
        if moved {
            st.moved();
            st.note_source(if momentum {
                crate::ScrollSource::Momentum
            } else {
                crate::ScrollSource::Direct
            });
        }
        let mode_settled = match st.mode {
            ScrollMode::Rest(_) => !(stick && st.offset >= st.max - 0.5),
            ScrollMode::Pinned(_) => stick && st.offset >= st.max - 0.5 && !st.let_down,
            _ => false,
        };
        let interrupted_motion = !mode_settled;
        if moved || interrupted_motion {
            if stick && dy > 0.0 && st.offset >= st.max - 0.5 {
                st.land(false);
                st.let_down = true;
            } else {
                st.land(stick);
            }
        }
        if moved && track_hand {
            self.note_hand_scroll_step(id, now);
        }
        if moved || interrupted_motion {
            self.note_wheel_direct_snap(id, false, before, -f64::from(dy), phased);
            self.restore_wheel_snap_accum(id, false, snap_rem);
        }
        if moved && snap_rigid {
            crate::runtime::hooks::paint::snap_rigid_y(&mut self.paint, id);
        }
        log_event!(self, "wheel {dy:.1}");
        if moved {
            self.scroll_cancels_press(id);
        }
        self.scroll
            .ran_wheel_vertical(id, now, x, y, dy, mods, phased, moved, held);
    }

    fn stick_bottom_rearm_target(
        &self,
        x: f32,
        y: f32,
        start: crate::runtime::gesture_dispatch::WheelStart,
    ) -> Option<(NodeId, usize)> {
        let at = match start {
            crate::runtime::gesture_dispatch::WheelStart::At(s) => s,
            crate::runtime::gesture_dispatch::WheelStart::Unknown => self.wheel_chain_start(x, y),
        };
        let id = self.scroll_in_chain(at, false, |_, st| {
            st.let_down && !st.pinned() && st.offset >= st.max - 0.5
        })?;
        let i = self.tree.slot_of_id(id)?;
        self.tree.node(i).scroll.is_some_and(|s| s.stick_bottom).then_some((id, i))
    }

    /// Whether a vertical wheel delta that cannot scroll further still triggers an edge hook
    /// (cancelling an active glide/pending reveal or re-arming a detached `stick_bottom` viewport).
    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn has_vertical_wheel_edge_hook(
        &self,
        x: f32,
        y: f32,
        dy: f32,
        start: crate::runtime::gesture_dispatch::WheelStart,
    ) -> bool {
        if let Some(id) = self.scroll_at_axis_from(x, y, false, start) {
            let path = self.tree.slot_of_id(id).map(|i| self.tree.node(i).path.as_str());
            if self.scroll.requests.has_reveal_for_viewport(id, path) {
                return true;
            }
        }
        dy < 0.0 && self.stick_bottom_rearm_target(x, y, start).is_some()
    }

    /// When a downward wheel delta finds no viewport with room left to scroll (preserving outer
    /// scroll chaining), re-arms `stick_bottom` follow on the innermost detached viewport sitting
    /// at its bottom under `(x, y)`.
    fn rearm_stick_bottom_on_wheel_down(
        &mut self,
        x: f32,
        y: f32,
        start: crate::runtime::gesture_dispatch::WheelStart,
    ) {
        let Some((id, i)) = self.stick_bottom_rearm_target(x, y, start) else {
            return;
        };
        if let Some(st) = self.scroll.scrolls.get_mut(&id) {
            st.pin();
        }
        self.disarm_stop_if_past(i);
    }

    /// Whether a platform-phased trackpad scroll or its OS momentum phase is actively in flight.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn wheel_gesture_active(&self) -> bool {
        self.scroll.wheel_active_phased(self.now_clock())
    }

    /// A hand wheel, notch, trackpad pan or fling drops scroll holds and closes help while keeping
    /// the hover hold so passing elements wait to enter.
    #[inline]
    #[doc(hidden)] pub fn wheel_input_begins(&mut self) {
        self.drop_scroll_holds();
        self.dismiss_help_on_scroll();
    }

    /// A hand-driven glide (`Tx::scroll_to_with_hand`) lets go of the hover hold and scroll holds,
    /// and closes help.
    #[inline]
    #[doc(hidden)] pub fn scroll_input_begins(&mut self) {
        self.release_hover_hold();
        self.wheel_input_begins();
    }

    /// The vertical viewport a delta `dy` at (x, y) scrolls now, and whether it continues the run
    /// (`WheelLock::vertical_run`) rather than starting one (`Self::wheel_target`). None ends the
    /// run.
    fn wheel_run(
        &mut self,
        x: f32,
        y: f32,
        dy: f32,
        mods: crate::Mods,
        phased: bool,
        start: crate::runtime::gesture_dispatch::WheelStart,
    ) -> Option<WheelPick> {
        let now = self.now_clock();
        let held = self
            .scroll
            .wheel_vertical_run(now, x, y, dy, mods, phased)
            .filter(|id| {
                self.tree
                    .slot_of_id(*id)
                    .is_some_and(|i| self.is_wheel_scroll_viewport(i, false))
            });
        let picked = held
            .map(|id| (id, true))
            .or_else(|| self.wheel_target(x, y, dy, start).map(|id| (id, false)));
        let Some((id, held)) = picked else {
            self.clear_blocked_wheel_snaps(x, y, false, start, None, f64::from(dy), false);
            self.scroll.end_wheel_vertical();
            return None;
        };
        if !held { self.clear_blocked_wheel_snaps(x, y, false, start, Some(id), f64::from(dy), false); }
        let stick = self
            .tree
            .slot_of_id(id)
            .and_then(|i| self.tree.node(i).scroll)
            .is_some_and(|s| s.stick_bottom);
        Some(WheelPick {
            now,
            id,
            held,
            stick,
        })
    }

    /// Whether whole notches of a mouse wheel ease rather than jump: the app hasn't turned it off
    /// (`Runtime::set_wheel_glide`), and motion isn't reduced or settled.
    #[inline]
    #[doc(hidden)] pub fn wheel_glides(&self) -> bool {
        self.scroll.wheel_glides(self.reduced_motion, self.settled)
    }

    #[inline]
    #[doc(hidden)] pub fn wheel_glide(&self) -> bool {
        self.scroll.wheel_glide()
    }

    #[inline]
    #[doc(hidden)] pub fn set_wheel_glide(&mut self, on: bool) {
        self.scroll.set_wheel_glide(on);
    }

    #[inline]
    #[doc(hidden)] pub fn trackpad_momentum(&self) -> bool {
        self.scroll.trackpad_momentum()
    }

    #[inline]
    #[doc(hidden)] pub fn set_trackpad_momentum(&mut self, on: bool) {
        let was = self.scroll.trackpad_momentum();
        self.scroll.set_trackpad_momentum(on);
        self.scroll.physics.set_trackpad_disabled(!on);
        if !on {
            self.scroll.web_wheel_phase.reset();
        }
        if !on && (was || self.scroll.trackpad_state().is_active()) {
            self.cancel_trackpad_pan_clamped();
        }
    }

    #[inline]
    #[doc(hidden)] pub fn wheel_curve(&self) -> crate::WheelCurve {
        self.scroll.wheel_curve()
    }

    #[inline]
    #[doc(hidden)] pub fn set_wheel_curve(&mut self, curve: crate::WheelCurve) {
        self.scroll.set_wheel_curve(curve);
    }

    #[inline]
    #[doc(hidden)] pub fn wheel_line(&self) -> Option<f32> {
        self.scroll.wheel_line()
    }

    #[inline]
    #[doc(hidden)] pub fn set_wheel_line(&mut self, points: Option<f32>) {
        self.scroll.set_wheel_line(points);
    }

    #[inline]
    #[doc(hidden)] pub fn trackpad_scroll_multiplier(&self) -> f32 {
        self.scroll.trackpad_scroll_multiplier()
    }

    #[inline]
    #[doc(hidden)] pub fn set_trackpad_scroll_multiplier(&mut self, multiplier: f32) {
        self.scroll.set_trackpad_scroll_multiplier(multiplier);
    }

    /// Scales precise non-notch, non-page, non-touch wheel deltas by `trackpad_scroll_multiplier`
    /// before axis locking, `on_wheel`, pan, and velocity tracking.
    #[inline]
    pub(crate) fn scale_trackpad_wheel(&self, mut ev: crate::WheelEvent) -> crate::WheelEvent {
        let m = self.scroll.trackpad_scroll_multiplier();
        if m == 1.0 || !ev.precise || ev.notch || ev.page || ev.touch {
            return ev;
        }
        let scale = |v: f32| {
            let s = v * m;
            if s.is_finite() { if s == 0.0 { 0.0 } else { s } } else { v }
        };
        ev.dx = scale(ev.dx);
        ev.dy = scale(ev.dy);
        ev.unrouted_dy = ev.unrouted_dy.map(scale);
        ev
    }

    /// Whole notches of a mouse wheel, `dy` points (positive moves content down): the offset
    /// eases to where they send it on the configured `WheelCurve` (`runtime/scroll/wheel.rs`),
    /// a notch that comes while it moves sending it on from where it is. A run of notches keeps
    /// to the viewport it began on, as `Self::wheel`'s deltas do. With reduced motion, it jumps.
    #[doc(hidden)] pub fn wheel_notch(
        &mut self, x: f32, y: f32, dy: f32, mods: crate::Mods,
        phased: bool, start: crate::runtime::gesture_dispatch::WheelStart,
    ) { self.wheel_notch_with(x, y, dy, mods, phased, start, self.scroll.wheel_curve(), None); }
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn wheel_notch_with(
        &mut self, x: f32, y: f32, dy: f32, mods: crate::Mods,
        phased: bool, start: crate::runtime::gesture_dispatch::WheelStart, curve_cfg: crate::WheelCurve, ticks: Option<f32>,
    ) {
        if !x.is_finite() || !y.is_finite() || !dy.is_finite() { return; }
        if !self.wheel_glides() { self.wheel_from_inner(x, y, dy, mods, phased, false, start, true, ticks); return; }
        let Some(WheelPick {
            now,
            id,
            held,
            stick,
        }) = self.wheel_run(x, y, dy, mods, phased, start)
        else {
            if let Some(id) = self.scroll_at_axis_from(x, y, false, start) {
                self.cancel_and_halt_glide_reveal_for(id);
            }
            if dy < 0.0 {
                self.rearm_stick_bottom_on_wheel_down(x, y, start);
            }
            self.wheel_input_begins();
            return;
        };
        self.cancel_and_halt_glide_reveal_for(id);
        self.interrupt_scroll_coast(Some((id, false)));
        // The ease's time follows the distance in device pixels (`env.scale = window_scale * zoom`),
        // as Chromium measures it.
        let scale = f64::from(self.env.scale);
        let Some(st) = self.scroll.scrolls.get_mut(&id) else { self.wheel_input_begins(); return; };
        let offset_bad = !st.offset.is_finite();
        let max = fold_slack_sanitized(st);
        let easing = st.mode.wheel().is_some();
        let mut curve = st.mode.wheel().unwrap_or_else(|| scroll_wheel::WheelEase::still(st.offset, curve_cfg));
        if !offset_bad { curve.follow(st.offset); }
        let base = scroll_snap::clean_intended(curve.target(), max);
        if offset_bad { st.offset = base; curve = scroll_wheel::WheelEase::still(base, curve_cfg); }
        let next = base - f64::from(dy);
        let raw_to = if next.is_finite() { next.clamp(0.0, max) } else { base };
        let to = self.tree.slot_of_id(id)
            .map_or(raw_to, |vi| self.snap_wheel_notch_target(vi, id, false, base, -f64::from(dy), max, ticks, now));
        let track_hand = self.tracks_hand_scroll_hover();
        let Some(st) = self.scroll.scrolls.get_mut(&id) else {
            self.wheel_input_begins();
            return;
        };
        let moved = curve.retarget_with(to, scale, curve_cfg);
        curve.aimed_at_end(to >= max);
        if moved {
            st.mode = st.mode.to_wheel(curve);
            st.moved();
        } else if easing {
            // Sent back to where it is (a flick back before the next frame): it stays put, as
            // Chromium's does, rather than finishing the ease the notch before started.
            st.land(stick);
        }
        if moved && track_hand {
            self.note_hand_scroll_step(id, now);
        }
        self.wheel_input_begins();
        if moved {
            log_event!(self, "wheel-notch {dy:.1}");
            self.scroll_cancels_press(id);
        }
        self.scroll
            .ran_wheel_vertical(id, now, x, y, dy, mods, phased, moved, held);
    }

    /// Releases a scroll with `velocity` (points per second, positive moves content down);
    /// the runtime decays it (for platforms without OS momentum and headless scripts).
    pub fn fling(&mut self, x: f32, y: f32, velocity: f32) {
        if !x.is_finite() || !y.is_finite() { return; }
        self.wheel_input_begins();
        let velocity = scroll_fling::sanitize_fling_velocity(velocity);
        let Some(id) = self.scroll_at(x, y) else { return; };
        self.cancel_glide_reveal_for(id);
        self.interrupt_scroll_coast(Some((id, false)));
        if let Some(st) = self.scroll.scrolls.get_mut(&id) {
            st.clear_fling_axis(1);
            let _ = fold_slack_sanitized(st);
        } else {
            return;
        }
        if !self.start_snap_fling(id, false, -velocity)
            && let Some(st) = self.scroll.scrolls.get_mut(&id)
        {
            st.mode = st.mode.to_momentum(-velocity);
        }
        if velocity != 0.0 && self.tracks_hand_scroll_hover() {
            let now = self.now_clock();
            self.note_hand_scroll_step(id, now);
        }
        log_event!(self, "fling {velocity:.0}");
        if velocity != 0.0 {
            self.scroll_cancels_press(id);
        }
    }

    pub fn has_pending_input(&self) -> bool {
        !self.frame.queue.is_empty() || self.pointer.touch.state.has_pending_two_finger_move()
    }
}
