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
pub(in crate::runtime) const TOUCH_PRESS_DELAY: f64 = 0.12;

impl capture::PointerState {
    /// Whether the active primary press is inside its element and allowed to display visual
    /// pressed feedback (`false` while a touch press inside a scrollable viewport is waiting out
    /// [`TOUCH_PRESS_DELAY`]).
    #[inline]
    pub(in crate::runtime) fn press_visual_active(&self) -> bool {
        self.press.held().is_some_and(capture::Held::visual_pressed)
    }

    /// Runtime-clock deadline when a delayed touch press inside a scrollable viewport should
    /// reveal its visual pressed state, or `None` when no press is waiting. Reading directly from
    /// the held press guarantees lifting, cancelling, or panning clears the wake immediately.
    #[inline]
    pub(in crate::runtime) fn touch_press_delay_deadline(&self) -> Option<f64> {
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
    pub(super) fn arm_touch_press_delay(&mut self, pending: bool, now: f64) {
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
        let due = now + TOUCH_PRESS_DELAY;
        if let Some(held) = self.pointer.press.held_mut() {
            held.press_visual_due = Some(due);
        }
    }

    /// Promotes a still-held touch press inside a scrollable viewport into visual pressed state
    /// once [`TOUCH_PRESS_DELAY`] has elapsed without panning or cancellation.
    pub(in crate::runtime) fn fire_touch_press_delay(&mut self) {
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
    pub(super) fn flash_delayed_touch_press(&mut self, x: f32, y: f32) {
        let Some(held) = self.pointer.press.held_mut() else {
            return;
        };
        if held.press_visual_due.take().is_none() {
            return;
        }
        if !held.inside() || held.modified_press.is_some() {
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
        let n = &self.tree.nodes[i];
        let id = n.id;
        let tracks_press = n.vis.tracks_press();
        let (press_scale, press_offset) = n
            .handlers
            .get()
            .map_or((None, None), |h| (h.press_scale, h.press_offset));
        let mut flashed = false;
        if tracks_press {
            self.scene.set(id, P_PRESS, 1.0);
            flashed = true;
        }
        if let Some(k) = press_scale.filter(|_| !self.reduced_motion) {
            self.scene.set(id, P_PRESS_SCALE, k);
            flashed = true;
        }
        if let Some(off) = press_offset.filter(|_| !self.reduced_motion) {
            self.scene.set(id, P_PRESS_OX, off[0]);
            self.scene.set(id, P_PRESS_OY, off[1]);
            flashed = true;
        }
        if flashed {
            self.pointer.track_active_node(id);
            self.pointer.hover_dirty = true;
        }
    }

    /// Whether live node `i` has any visual press feedback (`El::press`, `El::press_scale`, or
    /// `El::press_offset`) that could flash during a touch pan.
    fn node_has_press_visual(&self, i: usize) -> bool {
        if !self.allowed(i) || self.node_disabled(i) || self.subtree_exiting(i) {
            return false;
        }
        let n = &self.tree.nodes[i];
        n.vis.tracks_press()
            || n.handlers
                .get()
                .is_some_and(|h| h.press_scale.is_some() || h.press_offset.is_some())
    }

    /// Whether node `i` has a strict ancestor scroll viewport that can actually scroll along at
    /// least one axis (`max > 0.0` vertically or `x.max > 0.0` horizontally).
    fn node_has_scrollable_ancestor(&self, i: usize) -> bool {
        std::iter::successors(self.tree.nodes[i].parent(), |&p| self.tree.nodes[p].parent()).any(|p| {
            let id = self.tree.nodes[p].id;
            let Some(st) = self.scroll.scrolls.get(&id) else {
                return false;
            };
            (self.is_scroll_viewport(p, false) && st.max > 0.0)
                || (self.is_scroll_viewport(p, true) && st.x.max > 0.0)
        })
    }
}

#[cfg(test)]
#[path = "press_delay_tests.rs"]
mod tests;
