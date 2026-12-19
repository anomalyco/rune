//! Declarative non-touch (mouse and pen) drag-to-scroll for viewports opted in via
//! [`crate::El::scroll_drag_pointer_kinds`] or [`crate::El::scroll_mouse_drag`].
//!
//! Shares [`crate::runtime::scroll_touch::TouchScroll`] directly so opted-in viewports inherit
//! single-axis predominant-axis locking, elastic rubber-banding and rebound,
//! [`crate::OverscrollBehavior`], [`crate::El::always_bounce`], scroll snap, click-to-catch, and
//! wheel takeover without duplicating physics.

use rune_motion::NodeId;

use crate::PointerKind;
use crate::runtime::scroll_touch::{StretchCurve, TouchEvent, TouchScroll};

use super::velocity::DragVelocity;
use super::*;

#[derive(Clone, Debug, PartialEq)]
enum MouseScrollDrag {
    /// Primary mouse/pen press inside an opted-in viewport before crossing click slop.
    Pending {
        origin: (f32, f32),
        kind: PointerKind,
        horizontal: Option<NodeId>,
        vertical: Option<NodeId>,
        slop: f32,
        left: bool,
        vel: DragVelocity,
    },
    /// Primary mouse/pen press landed on an actively coasting or overscrolled opted-in viewport.
    /// `press_down` was skipped so flying content does not flash pressed or fire `on_press`.
    Caught {
        origin: (f32, f32),
        kind: PointerKind,
        caught_id: NodeId,
        caught_horizontal: bool,
        vertical: Option<NodeId>,
        left: bool,
        vel: DragVelocity,
    },
    /// Primary mouse/pen press crossed click slop and is actively panning `id` via
    /// `TouchScroll::Dragging`.
    Panning {
        id: NodeId,
        origin: (f32, f32),
        horizontal: bool,
        left: bool,
        vel: DragVelocity,
    },
}

/// Boxed per-`PointerState` slot for an in-flight mouse/pen drag-to-scroll gesture (8 bytes idle).
#[derive(Clone, Debug, Default, PartialEq)]
#[doc(hidden)] pub struct MouseScrollDragState(Option<Box<MouseScrollDrag>>);

impl MouseScrollDragState {
    #[inline]
    #[doc(hidden)] pub fn is_active(&self) -> bool {
        self.0.is_some()
    }

    #[inline]
    #[doc(hidden)] pub fn is_panning(&self) -> bool {
        matches!(self.0.as_deref(), Some(MouseScrollDrag::Panning { .. }))
    }

    #[inline]
    #[doc(hidden)] pub fn is_panning_or_caught(&self) -> bool {
        matches!(self.0.as_deref(), Some(MouseScrollDrag::Panning { .. } | MouseScrollDrag::Caught { .. }))
    }

    #[inline]
    #[doc(hidden)] pub fn clear_pending(&mut self) {
        if matches!(self.0.as_deref(), Some(MouseScrollDrag::Pending { .. })) {
            self.0 = None;
        }
    }

    #[inline]
    #[doc(hidden)] pub fn left(&self) -> bool {
        match self.0.as_deref() {
            Some(
                MouseScrollDrag::Pending { left, .. }
                | MouseScrollDrag::Caught { left, .. }
                | MouseScrollDrag::Panning { left, .. },
            ) => *left,
            None => false,
        }
    }

    #[inline]
    #[doc(hidden)] pub fn set_left(&mut self, out: bool) {
        if let Some(state) = self.0.as_deref_mut() {
            match state {
                MouseScrollDrag::Pending { left, .. }
                | MouseScrollDrag::Caught { left, .. }
                | MouseScrollDrag::Panning { left, .. } => *left = out,
            }
        }
    }

    #[inline]
    #[doc(hidden)] pub fn window_moved(&mut self, dx: f32, dy: f32) {
        if let Some(state) = self.0.as_deref_mut() {
            let origin = match state {
                MouseScrollDrag::Pending { origin, .. }
                | MouseScrollDrag::Caught { origin, .. }
                | MouseScrollDrag::Panning { origin, .. } => origin,
            };
            *origin = (origin.0 - dx, origin.1 - dy);
        }
    }

    /// Drops an active drag or pending axis candidate when a wheel or programmatic scroll takes
    /// over viewport `id` on `horizontal`.
    #[doc(hidden)] pub fn cancel_for(&mut self, id: NodeId, horizontal: bool) {
        let drop_all = match self.0.as_deref_mut() {
            Some(MouseScrollDrag::Panning { id: pid, horizontal: ph, .. })
            | Some(MouseScrollDrag::Caught { caught_id: pid, caught_horizontal: ph, .. }) => {
                *pid == id && *ph == horizontal
            }
            Some(MouseScrollDrag::Pending { horizontal: h, vertical: v, .. }) => {
                if horizontal && *h == Some(id) {
                    *h = None;
                } else if !horizontal && *v == Some(id) {
                    *v = None;
                }
                h.is_none() && v.is_none()
            }
            None => false,
        };
        if drop_all {
            self.0 = None;
        }
    }
}

impl RuntimeCore {
    #[inline]
    fn mouse_drag_pointer_kind(&self) -> PointerKind {
        self.pointer.current_telemetry_with_touch(false).kind
    }

    /// The innermost scroll viewport at `(x, y)` on `horizontal` eligible for drag-scrolling with
    /// `kind`: its [`crate::El::scroll_drag_pointer_kinds`] includes `kind`, and either its
    /// content overflows (`max > 0.0`) or it opted into [`crate::El::always_bounce`] on that axis
    /// with rubber-banding permitted by [`crate::OverscrollBehavior`].
    #[doc(hidden)]
    pub fn drag_scroll_at_axis(
        &self,
        x: f32,
        y: f32,
        horizontal: bool,
        kind: PointerKind,
    ) -> Option<NodeId> {
        let can_drag = |i: usize, st: &ScrollState| {
            let edges = &self.tree.nodes[i].scroll_edges;
            if !edges.allows_drag_pointer_kind(kind) {
                return false;
            }
            let max = if horizontal { st.x.max } else { st.max };
            if max > 0.0 {
                return true;
            }
            edges.always_bounce(horizontal) && edges.overscroll(horizontal).allows_rubber_band()
        };
        if kind == PointerKind::Touch {
            let at = self.chain_start(x, y);
            return self.scroll_in_chain(at, horizontal, can_drag);
        }
        // Mouse and pen walk strict `parent()` links from the non-wheel-bypassed hit node so
        // sibling `wheel_passes_below()` overlays and `wheel_scrolls()` proxies never pan an
        // unrelated viewport.
        let mut at = self.raw_chain_start(x, y);
        while let Some(i) = at {
            if self.subtree_exiting(i) || !self.allowed(i) {
                break;
            }
            if self.is_scroll_viewport(i, horizontal) {
                if self
                    .scroll
                    .scrolls
                    .get(&self.tree.nodes[i].id)
                    .is_some_and(|st| can_drag(i, st))
                {
                    return Some(self.tree.nodes[i].id);
                }
                if self.node_overscroll(i, horizontal).stops_chaining() {
                    return None;
                }
            }
            if self.tree.nodes[i].handlers.modal.is_some() {
                break;
            }
            at = self.tree.nodes[i].parent();
        }
        None
    }

    fn viewport_allows_drag_kind(&self, id: NodeId, kind: PointerKind) -> bool {
        self.tree.node_index.get(&id).is_some_and(|&i| {
            !self.subtree_exiting(i)
                && !self.subtree_unmounted(i)
                && self.allowed(i)
                && self.tree.nodes[i].scroll_edges.allows_drag_pointer_kind(kind)
        })
    }

    fn owns_touch_scroll(&self, id: NodeId, horizontal: bool, held_only: bool) -> bool {
        match self.pointer.touch_scroll() {
            Some(TouchScroll::Dragging { id: tid, horizontal: th, .. }) if !held_only => {
                tid == id && th == horizontal
            }
            Some(TouchScroll::Held { id: tid, horizontal: th, .. }) if held_only => {
                tid == id && th == horizontal
            }
            _ => false,
        }
    }

    fn has_direct_drag_inside(&self, ti: usize, caught_idx: usize) -> bool {
        focus::ancestor_indices(&self.tree.nodes, Some(ti))
            .take_while(|&p| p != caught_idx)
            .any(|p| {
                let n = &self.tree.nodes[p];
                let h = &*n.handlers;
                let has_payload = h.app_drag.as_ref().is_some_and(|s| s.payload.is_some());
                let has_drag = !self.drags_out(n) && h.on_drag.is_some();
                has_drag || has_payload
            })
    }

    fn has_same_axis_drag_claimer(&self, start: usize, viewport: NodeId, horizontal: bool) -> bool {
        let Some(&vp_idx) = self.tree.node_index.get(&viewport) else { return false };
        if start == vp_idx || !self.node_holds(vp_idx, start) {
            return false;
        }
        let mut p = self.tree.nodes[start].parent();
        while let Some(a) = p {
            let is_vp = a == vp_idx;
            if !self.subtree_exiting(a)
                && !self.subtree_unmounted(a)
                && self.allowed(a)
                && self.drags_with(a, crate::PointerButton::Primary)
                && self.tree.nodes[a].handlers.claims_drag_axis == Some(horizontal)
            {
                return true;
            }
            if is_vp {
                break;
            }
            p = self.tree.nodes[a].parent();
        }
        false
    }

    fn apply_mouse_scroll_pan_move(&mut self, id: NodeId, along: f32) {
        let before_offset = self
            .paint
            .has_active_retained_layers()
            .then(|| self.scroll.scrolls.get(&id).map(|s| (s.x.offset, s.offset)))
            .flatten();
        self.touch_scroll_move(id, along);
        if self.paint.has_active_retained_layers() {
            let _ = self.route_touch_scroll_to_retained_pose(id, before_offset);
        }
    }

    fn begin_mouse_scroll_pan(
        &mut self,
        id: NodeId,
        horizontal: bool,
        origin: (f32, f32),
        pos: (f32, f32),
        left: bool,
        vel: DragVelocity,
    ) -> bool {
        let Some(scroll_origin) = self.touch_pan_origin(id, horizontal) else {
            return false;
        };
        let prev = self.pointer.touch_scroll();
        if !horizontal && let Some(st) = self.scroll.scrolls.get_mut(&id) {
            st.fold_slack();
        }
        self.scroll_input_begins();
        self.step_touch(TouchEvent::Pan {
            horizontal,
            across: horizontal.then_some((id, scroll_origin)),
            vertical: (!horizontal).then_some((id, scroll_origin)),
        });
        self.release_superseded_touch_scroll(prev);
        if !self.owns_touch_scroll(id, horizontal, false) {
            return false;
        }
        self.pointer.scroll_drag.0 = Some(Box::new(MouseScrollDrag::Panning {
            id,
            origin,
            horizontal,
            left,
            vel,
        }));
        let along = if horizontal { pos.0 - origin.0 } else { pos.1 - origin.1 };
        self.apply_mouse_scroll_pan_move(id, along);
        true
    }

    /// Returns whether pre-press pointer state allows click-to-catch on a coasting viewport
    /// (sampled before `note_primary_down` marks the primary button held).
    pub(crate) fn can_start_mouse_scroll_catch(&self, x: f32, y: f32) -> bool {
        !self.pointer.any_button_down()
            && !self.pointer.captured()
            && !self.pointer.autoscroll_active()
            && !self.edit.selectable.phase.drag_active()
            && !self.edit.input_click.captured()
            && self.modal_blocking_point(x, y).is_none()
            && self.modified_press_target(x, y).is_none()
    }

    /// Checks whether a primary mouse/pen press at `(x, y)` landed on an actively coasting or
    /// overscrolled viewport that allows drag-scrolling with the current pointer kind. Runs in
    /// `press_down` after `arena_pointer_down` (so `GestureArena` gets first claim) and before
    /// `interrupt_scroll_coast(None)`. Returns `true` when absorbed as click-to-catch.
    #[doc(hidden)]
    pub fn try_catch_mouse_scroll_drag(&mut self, x: f32, y: f32, target: Option<usize>) -> bool {
        if self.pointer.gesture_arena.has_mouse_contact() {
            return false;
        }
        let kind = self.mouse_drag_pointer_kind();
        let across = self.drag_scroll_at_axis(x, y, true, kind);
        let vertical = self.drag_scroll_at_axis(x, y, false, kind);
        if across.is_none() && vertical.is_none() {
            return false;
        }
        let prev = self.pointer.touch_scroll();
        let across_caught = across.and_then(|id| self.caught_scroll_on(id, true));
        let vertical_caught = vertical.and_then(|id| self.caught_scroll_on(id, false));
        let active_horizontal = matches!(
            (prev, across),
            (Some(t), Some(id)) if t.horizontal() && t.id() == id
        );
        let caught = if active_horizontal {
            across_caught.or(vertical_caught)
        } else {
            vertical_caught.or(across_caught)
        };
        let Some(caught) = caught else { return false };
        let bypass = match target {
            None => self.host.titlebar.in_native_band(y) || self.point_in_any_modal(x, y),
            Some(ti) => {
                let n = &self.tree.nodes[ti];
                let press_on_down = !self.node_disabled(ti)
                    && n.handlers.press_on_down
                    && n.handlers.on_press.is_some();
                self.bare_resize_edge(ti).is_some()
                    || self.bare_drag_region(ti)
                    || self.textbox_input(ti).is_some()
                    || self.is_selectable(ti)
                    || self.drags_out(n)
                    || n.handlers
                        .app_drag
                        .as_ref()
                        .is_some_and(|s| s.payload.is_some())
                    || press_on_down
                    || self.tree.node_index.get(&caught.id).is_none_or(|&ci| {
                        !self.node_holds(ci, ti) || self.has_direct_drag_inside(ti, ci)
                    })
            }
        };
        if bypass || self.selectable_at(x, y).is_some() {
            return false;
        }
        let _ = self.disarm_space_for_pointer(None);
        self.pointer.clear_press_clicks();
        let _ = self.pointer.press.take_first();
        self.host.titlebar.other_press();
        if let Some(id) = vertical && let Some(st) = self.scroll.scrolls.get_mut(&id) {
            st.fold_slack();
        }
        if caught.horizontal != active_horizontal {
            *self.pointer.touch_scroll_mut() = Some(TouchScroll::Coasting {
                id: caught.id,
                horizontal: caught.horizontal,
                touch_origin: false,
                curve: StretchCurve::Touch,
            });
        }
        let across_origin = across.and_then(|id| self.touch_pan_origin(id, true).map(|o| (id, o)));
        let vertical_origin = vertical.and_then(|id| self.touch_pan_origin(id, false).map(|o| (id, o)));
        self.step_touch(TouchEvent::Down { across: across_origin, vertical: vertical_origin });
        self.release_superseded_touch_scroll(prev);
        self.pointer.scroll_drag.0 = Some(Box::new(MouseScrollDrag::Caught {
            origin: (x, y),
            kind,
            caught_id: caught.id,
            caught_horizontal: caught.horizontal,
            vertical,
            left: false,
            vel: self.start_drag_velocity(false),
        }));
        true
    }

    /// Arms pending mouse/pen drag-to-scroll at the end of a non-touch `press_down` when an
    /// enclosing viewport opts in for the current [`PointerKind`] and the pressed target does not
    /// own mouse dragging (selectable text, textboxes, `drag_out`, `drag_payload`, `press_on_down`,
    /// or unconstrained / same-axis `on_drag`).
    #[doc(hidden)] pub fn arm_mouse_scroll_drag(&mut self, x: f32, y: f32, target: Option<usize>) {
        if self.pointer_position_locked()
            || self.edit.input_click.captured()
            || self.edit.selectable.phase.drag_active()
            || self.edit.text_drag.is_engaged()
            || self.pointer.gesture_arena.has_mouse_contact()
            || self.host.titlebar.action.is_some()
            || self.host.titlebar.resize.is_some()
            || (target.is_none() && self.host.titlebar.in_native_band(y))
        {
            return;
        }
        let held = self.pointer.press.held();
        if held.is_some_and(|h| {
            h.touch
                || h.button != crate::PointerButton::Primary
                || h.modified_press.is_some()
                || h.drag_out.is_some()
                || h.pressed_on_down
        }) {
            return;
        }
        let only_axis = if let Some(ti) = target {
            let n = &self.tree.nodes[ti];
            if self.drags_out(n)
                || n.handlers.app_drag.as_ref().is_some_and(|s| s.payload.is_some())
                || self.is_selectable(ti)
                || self.textbox_input(ti).is_some()
            {
                return;
            }
            if held.is_some_and(|h| h.drag_handler.is_some()) || n.handlers.on_drag.is_some() {
                let Some(child_axis) = n.handlers.claims_drag_axis else { return };
                Some(!child_axis)
            } else {
                None
            }
        } else {
            None
        };
        let kind = self.mouse_drag_pointer_kind();
        let horizontal = only_axis
            .is_none_or(|want| want)
            .then(|| self.drag_scroll_at_axis(x, y, true, kind))
            .flatten()
            .filter(|&id| target.is_none_or(|ti| !self.has_same_axis_drag_claimer(ti, id, true)));
        let vertical = only_axis
            .is_none_or(|want| !want)
            .then(|| self.drag_scroll_at_axis(x, y, false, kind))
            .flatten()
            .filter(|&id| target.is_none_or(|ti| !self.has_same_axis_drag_claimer(ti, id, false)));
        if horizontal.is_none() && vertical.is_none() {
            return;
        }
        let slop = held.and_then(|h| h.click_slop).unwrap_or(CLICK_SLOP);
        let vel = self.start_drag_velocity(false);
        self.pointer.scroll_drag.0 = Some(Box::new(MouseScrollDrag::Pending {
            origin: (x, y),
            kind,
            horizontal,
            vertical,
            slop,
            left: false,
            vel,
        }));
    }

    /// Advances an armed, caught, or active mouse/pen drag-to-scroll gesture at window point
    /// `(x, y)`. Returns `true` when it is panning (or just promoted into panning).
    #[doc(hidden)] pub fn step_mouse_scroll_drag_move(&mut self, x: f32, y: f32) -> bool {
        let Some(boxed) = self.pointer.scroll_drag.0.take() else { return false };
        let runtime_now = self.input_clock();
        let event_time = self.pointer.touch.event_time;
        match *boxed {
            MouseScrollDrag::Panning { id, origin, horizontal, left, mut vel } => {
                if !self.owns_touch_scroll(id, horizontal, false) {
                    return false;
                }
                let (dx, dy) = (x - origin.0, y - origin.1);
                if dx.is_finite() && dy.is_finite() {
                    vel.record(event_time, runtime_now, dx, dy);
                }
                self.pointer.scroll_drag.0 = Some(Box::new(MouseScrollDrag::Panning {
                    id,
                    origin,
                    horizontal,
                    left,
                    vel,
                }));
                if dx.is_finite() && dy.is_finite() {
                    let along = if horizontal { dx } else { dy };
                    self.apply_mouse_scroll_pan_move(id, along);
                    true
                } else {
                    false
                }
            }
            MouseScrollDrag::Caught { origin, kind, caught_id, caught_horizontal, vertical, left, mut vel } => {
                if !self.owns_touch_scroll(caught_id, caught_horizontal, true) {
                    return false;
                }
                let (dx, dy) = (x - origin.0, y - origin.1);
                if !dx.is_finite() || !dy.is_finite() {
                    self.pointer.scroll_drag.0 = Some(Box::new(MouseScrollDrag::Caught {
                        origin,
                        kind,
                        caught_id,
                        caught_horizontal,
                        vertical,
                        left,
                        vel,
                    }));
                    return false;
                }
                vel.record(event_time, runtime_now, dx, dy);
                let (ax, ay) = (dx.abs(), dy.abs());
                if ax <= CLICK_SLOP && ay <= CLICK_SLOP {
                    self.pointer.scroll_drag.0 = Some(Box::new(MouseScrollDrag::Caught {
                        origin,
                        kind,
                        caught_id,
                        caught_horizontal,
                        vertical,
                        left,
                        vel,
                    }));
                    return false;
                }
                let horizontal = ax >= ay;
                let chosen = if horizontal {
                    self.drag_scroll_at_axis(origin.0, origin.1, true, kind)
                } else {
                    vertical
                        .filter(|&vid| self.viewport_allows_drag_kind(vid, kind))
                        .or_else(|| self.drag_scroll_at_axis(origin.0, origin.1, false, kind))
                };
                if let Some(id) = chosen {
                    self.begin_mouse_scroll_pan(id, horizontal, origin, (x, y), left, vel)
                } else {
                    self.trackpad_scroll_end(Some(caught_id), 0.0);
                    false
                }
            }
            MouseScrollDrag::Pending { origin, kind, horizontal, vertical, slop, left, mut vel } => {
                if self.edit.selectable.phase.drag_active()
                    || self.edit.input_click.captured()
                    || self.pointer.app_drag.owns_active()
                    || self.pointer.long_press.has_active_drag()
                    || self.pointer.gesture_arena.has_mouse_contact()
                {
                    return false;
                }
                let (dx, dy) = (x - origin.0, y - origin.1);
                if !dx.is_finite() || !dy.is_finite() {
                    self.pointer.scroll_drag.0 = Some(Box::new(MouseScrollDrag::Pending {
                        origin,
                        kind,
                        horizontal,
                        vertical,
                        slop,
                        left,
                        vel,
                    }));
                    return false;
                }
                vel.record(event_time, runtime_now, dx, dy);
                let (ax, ay) = (dx.abs(), dy.abs());
                if ax <= slop && ay <= slop {
                    self.pointer.scroll_drag.0 = Some(Box::new(MouseScrollDrag::Pending {
                        origin,
                        kind,
                        horizontal,
                        vertical,
                        slop,
                        left,
                        vel,
                    }));
                    return false;
                }
                let axis_horizontal = ax >= ay;
                let Some(id) = (if axis_horizontal { horizontal } else { vertical }) else {
                    return false;
                };
                if !self.viewport_allows_drag_kind(id, kind) {
                    return false;
                }
                let (merged_left, has_drag) = self
                    .pointer
                    .press
                    .held()
                    .map_or((left, false), |h| (left || h.left, h.drag_handler.is_some()));
                if self.pointer.app_drag.is_pending() {
                    let _ = self.cancel_app_drag_with(false);
                }
                if has_drag {
                    let _ = self.cancel_drag();
                } else if self.pointer.press.is_held() {
                    let _ = self.drop_press();
                }
                self.pointer.clear_press_clicks();
                let _ = self.pointer.press.take_first();
                self.begin_mouse_scroll_pan(id, axis_horizontal, origin, (x, y), merged_left, vel)
            }
        }
    }

    /// Finishes mouse/pen drag-to-scroll on primary release at `(x, y)`.
    /// Returns `Some(left)` when an active pan or click-to-catch was completed (so the caller
    /// finishes the release without running `release_capture`), or `None` when idle or merely
    /// `Pending` (cleared so a plain click proceeds normally).
    #[doc(hidden)] pub fn finish_mouse_scroll_drag_on_up(&mut self, x: f32, y: f32) -> Option<bool> {
        let state = *self.pointer.scroll_drag.0.take()?;
        match state {
            MouseScrollDrag::Pending { .. } => None,
            MouseScrollDrag::Caught { caught_id, caught_horizontal, left, .. } => {
                if self.owns_touch_scroll(caught_id, caught_horizontal, true) {
                    self.trackpad_scroll_end(Some(caught_id), 0.0);
                }
                Some(left)
            }
            MouseScrollDrag::Panning { id, origin, horizontal, left, mut vel } => {
                if self.owns_touch_scroll(id, horizontal, false) {
                    let (dx, dy) = (x - origin.0, y - origin.1);
                    let runtime_now = self.input_clock();
                    let event_time = self.pointer.touch.event_time;
                    if self.pointer.pos != Some((x, y)) && dx.is_finite() && dy.is_finite() {
                        vel.record(event_time, runtime_now, dx, dy);
                        let along = if horizontal { dx } else { dy };
                        self.apply_mouse_scroll_pan_move(id, along);
                    }
                    let velocity = vel.velocity(event_time, runtime_now);
                    let along_v = if horizontal { velocity[0] } else { velocity[1] };
                    self.trackpad_scroll_end(Some(id), along_v);
                }
                Some(left)
            }
        }
    }

    /// Cancels any pending, caught, or active mouse/pen drag-to-scroll with zero release velocity
    /// (allowing any overscrolled viewport to rebound cleanly). Returns `Some(left)` when an
    /// active pan or click-to-catch was cancelled, or `None` when idle or only `Pending`.
    #[doc(hidden)] pub fn cancel_mouse_scroll_drag(&mut self) -> Option<bool> {
        let state = *self.pointer.scroll_drag.0.take()?;
        match state {
            MouseScrollDrag::Pending { .. } => None,
            MouseScrollDrag::Caught { caught_id, caught_horizontal, left, .. } => {
                if self.owns_touch_scroll(caught_id, caught_horizontal, true) {
                    self.trackpad_scroll_end(Some(caught_id), 0.0);
                }
                Some(left)
            }
            MouseScrollDrag::Panning { id, horizontal, left, .. } => {
                if self.owns_touch_scroll(id, horizontal, false) {
                    self.trackpad_scroll_end(Some(id), 0.0);
                }
                Some(left)
            }
        }
    }
}
