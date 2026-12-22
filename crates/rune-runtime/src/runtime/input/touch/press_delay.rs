//! Delayed visual pressed state for touch contacts inside scrollable viewports.
//!
//! Matches UIKit's `UIScrollView.delaysContentTouches` and Android's
//! `ViewGroup.shouldDelayChildPressedState` / `ViewConfiguration.getTapTimeout()`: when a finger
//! lands on a non-dragging element with press visuals (`El::press`, `El::press_scale`,
//! `El::press_offset`) inside a scrollable ancestor, visual pressed feedback waits
//! [`TOUCH_PRESS_DELAY`] so a swipe that crosses `TOUCH_SLOP` cancels cleanly without flashing or
//! shrinking the row. A finger held still promotes to pressed once the delay expires, and a quick
//! tap lifted earlier seeds the pressed tracks right before release so it flashes and springs back.

use super::*;

/// Delay (seconds) before a finger press inside a scrollable viewport reveals its visual pressed
/// state (`P_PRESS`, `P_PRESS_SCALE`, `P_PRESS_OX`, `P_PRESS_OY`), matching Android
/// `ViewConfiguration.getTapTimeout()` / UIKit scroll-touch disambiguation.
#[doc(hidden)] pub const TOUCH_PRESS_DELAY: f64 = 0.12;

/// Computes the visual press-delay deadline on the runtime clock. Under web policies
/// (`ConfirmingTimer` and `HostContextMenu`), `event_time` is mapped onto the runtime clock from
/// `PointerEvent.timeStamp`, so subtracting `event_processing_delay = now - event_time` when
/// `0.0 < delay < TOUCH_PRESS_DELAY` anchors the highlight to the original touch timestamp instead
/// of delaying it behind queued input processing (matching `compensated_hold_due`).
#[doc(hidden)] pub fn compensated_press_delay_due(
    now: f64,
    event_time: f64,
    policy: TouchHoldPolicy,
) -> f64 {
    if policy == TouchHoldPolicy::DirectTimer || !event_time.is_finite() {
        return now + TOUCH_PRESS_DELAY;
    }
    let delay = now - event_time;
    if delay > 0.0 && delay < TOUCH_PRESS_DELAY {
        now + (TOUCH_PRESS_DELAY - delay)
    } else {
        now + TOUCH_PRESS_DELAY
    }
}

impl capture::PointerState {
    /// Whether the active primary press is inside its element and allowed to display visual
    /// pressed feedback (`false` while a touch press inside a scrollable viewport is waiting out
    /// [`TOUCH_PRESS_DELAY`]).
    #[inline]
    #[doc(hidden)] pub fn press_visual_active(&self) -> bool {
        self.press.held().is_some_and(capture::Held::visual_pressed)
    }

    /// Runtime-clock deadline when a delayed touch press inside a scrollable viewport should
    /// reveal its visual pressed state, or `None` when no press is waiting. Reading directly from
    /// the held press guarantees lifting, cancelling, or panning clears the wake immediately.
    #[inline]
    #[doc(hidden)] pub fn touch_press_delay_deadline(&self) -> Option<f64> {
        self.press_held()
            .filter(|h| h.inside())
            .and_then(|h| h.press_visual_due)
    }
}

impl RuntimeCore {
    /// Defers visual pressed feedback for a pending finger press on a non-dragging element with
    /// press visuals inside a scrollable ancestor, arming its wake deadline at
    /// `now + TOUCH_PRESS_DELAY`. Mouse, pen/stylus (`PrimaryPointer::Hover`), direct drag
    /// controls, and elements outside any scrollable viewport remain immediate.
    #[doc(hidden)] pub fn arm_touch_press_delay(
        &mut self,
        pending: bool,
        now: f64,
        event_time: f64,
        policy: TouchHoldPolicy,
    ) {
        if !pending
            || self.host.primary_pointer != cx::PrimaryPointer::Touch
            || self.press_drags()
        {
            return;
        }
        let Some(held) = self.pointer.press.held() else {
            return;
        };
        if !held.touch || !held.inside() || held.modified_press.is_some() {
            return;
        }
        let Some(i) = self.live_index(&held.path) else {
            return;
        };
        if !self.node_has_press_visual(i) || !self.node_has_scrollable_ancestor(i) {
            return;
        }
        let due = compensated_press_delay_due(now, event_time, policy);
        if let Some(held) = self.pointer.press.held_mut() {
            held.press_visual_due = Some(due);
        }
    }

    /// Promotes a still-held touch press inside a scrollable viewport into visual pressed state
    /// once [`TOUCH_PRESS_DELAY`] has elapsed without panning or cancellation.
    #[doc(hidden)] pub fn fire_touch_press_delay(&mut self) {
        let clock = self.clock;
        let Some(held) = self.pointer.press.held_mut() else {
            return;
        };
        let Some(due) = held.press_visual_due else {
            return;
        };
        if clock < due {
            return;
        }
        held.press_visual_due = None;
        if held.inside() {
            self.pointer.hover_dirty = true;
        }
    }

    /// Seeds visual pressed tracks right before a quick touch tap lifts inside its element while
    /// still waiting out [`TOUCH_PRESS_DELAY`], so the release animation springs back cleanly from
    /// pressed to rest on the tap frame.
    #[doc(hidden)] pub fn flash_delayed_touch_press(&mut self, x: f32, y: f32) {
        let Some(held) = self.pointer.press.held_mut() else {
            return;
        };
        if held.press_visual_due.take().is_none() {
            return;
        }
        if !held.inside() || held.modified_press.is_some() || held.drag_handler.is_some() {
            return;
        }
        let path = held.path.clone();
        let Some(i) = self.live_index(&path) else {
            return;
        };
        if !self.allowed(i)
            || self.node_disabled(i)
            || self.subtree_exiting(i)
            || !self.node_contains(i, x, y)
        {
            return;
        }
        self.flash_node_press_visual(i);
        if self.tree.node(i).is_press_group() {
            let i_present = self.tree.is_present(i);
            let mut next = crate::runtime::input::next_preorder_descendant(&self.tree, i, i_present, i);
            while let Some(j) = next {
                next = crate::runtime::input::next_preorder_descendant(&self.tree, i, i_present, j);
                if self.tree.node(j).is_group_press()
                    && self.press_group_above(j) == Some(i)
                    && self.node_own_press_visual(j)
                {
                    self.flash_node_press_visual(j);
                }
            }
        }
    }

    fn flash_node_press_visual(&mut self, i: usize) {
        let n = self.tree.node(i);
        let id = n.id;
        let tracks_press = n.vis.tracks_press();
        let press_scale = n.press_scale_opt(self.node_target(i));
        let press_offset = n.handlers.get().and_then(|h| h.press_offset);
        let snap_reduced = n.press_snap_reduced();
        let mut flashed = false;
        if tracks_press {
            self.scene_set_at(i, id, P_PRESS, 1.0);
            flashed = true;
        }
        if let Some([sx, sy]) = press_scale.filter(|_| !self.reduced_motion || snap_reduced) {
            self.scene_set_at(i, id, P_PRESS_SCALE, sx);
            if sx != sy {
                self.scene_set_at(i, id, P_PRESS_SCALE_Y, sy);
            } else if self.scene.store().has(id, P_PRESS_SCALE_Y) {
                self.scene_set_at(i, id, P_PRESS_SCALE_Y, 1.0);
                self.scene.store_mut().remove(id, P_PRESS_SCALE_Y);
            }
            flashed = true;
        }
        if let Some(off) = press_offset.filter(|_| !self.reduced_motion) {
            self.scene_set_at(i, id, P_PRESS_OX, off[0]);
            self.scene_set_at(i, id, P_PRESS_OY, off[1]);
            flashed = true;
        }
        if flashed {
            self.pointer.track_active_node(id);
            self.pointer.hover_dirty = true;
        }
    }

    /// Immediately snaps visual press tracks of `id` (and any owned `group_press` descendants)
    /// back to rest when a scroll pan cancels a touch press, so neither a continuing pan nor a
    /// same-frame pan-and-lift replays a release spring while the viewport scrolls.
    #[doc(hidden)] pub fn snap_touch_press_tracks_to_rest(&mut self, id: NodeId) {
        self.snap_one_touch_press_track(id);
        if let Some(i) = self.tree.slot_of_id(id)
            && self.tree.node(i).is_press_group()
        {
            let i_present = self.tree.is_present(i);
            let mut next = crate::runtime::input::next_preorder_descendant(&self.tree, i, i_present, i);
            while let Some(j) = next {
                next = crate::runtime::input::next_preorder_descendant(&self.tree, i, i_present, j);
                if self.tree.node(j).is_group_press() && self.press_group_above(j) == Some(i) {
                    let cid = self.tree.node(j).id;
                    self.snap_one_touch_press_track(cid);
                }
            }
        }
    }

    fn snap_one_touch_press_track(&mut self, id: NodeId) {
        let mut snapped = false;
        for (prop, rest) in [
            (P_PRESS, 0.0),
            (P_PRESS_SCALE, 1.0),
            (P_PRESS_SCALE_Y, 1.0),
            (P_PRESS_OX, 0.0),
            (P_PRESS_OY, 0.0),
        ] {
            if self.scene.store().has(id, prop)
                && (self.scene.store().target(id, prop) != Some(rest)
                    || self.scene_get(id, prop) != Some(rest))
            {
                self.scene_set(id, prop, rest);
                snapped = true;
            }
        }
        if snapped {
            self.pointer.hover_dirty = true;
        }
    }

    fn node_own_press_visual(&self, i: usize) -> bool {
        if !self.allowed(i) || self.node_disabled(i) || self.subtree_exiting(i) {
            return false;
        }
        let n = self.tree.node(i);
        n.vis.tracks_press()
            || n.has_press_scale()
            || n.handlers.get().is_some_and(|h| h.press_offset.is_some())
    }

    /// Whether live node `i` (or an owned `group_press` descendant when `i` is a `press_group`)
    /// has any visual press feedback that could flash during a touch pan.
    fn node_has_press_visual(&self, i: usize) -> bool {
        if !self.allowed(i) || self.node_disabled(i) || self.subtree_exiting(i) {
            return false;
        }
        if self.node_own_press_visual(i) {
            return true;
        }
        if !self.tree.node(i).is_press_group() {
            return false;
        }
        let i_present = self.tree.is_present(i);
        self.tree.walk_preorder(i).skip(1).any(|j| {
            !(i_present && self.tree.is_exiting(j))
                && self.tree.node(j).is_group_press()
                && self.press_group_above(j) == Some(i)
                && self.node_own_press_visual(j)
        })
    }

    /// Whether node `i` has a strict ancestor scroll viewport that can actually scroll along at
    /// least one axis (`max > 0.0` vertically or `x.max > 0.0` horizontally).
    fn node_has_scrollable_ancestor(&self, i: usize) -> bool {
        std::iter::successors(self.tree.node(i).parent(), |&p| self.tree.node(p).parent()).any(|p| {
            let id = self.tree.node(p).id;
            let Some(st) = self.scroll.scrolls.get(&id) else {
                return false;
            };
            (self.is_scroll_viewport(p, false) && st.max > 0.0)
                || (self.is_scroll_viewport(p, true) && st.x.max > 0.0)
        })
    }
}
