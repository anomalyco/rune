//! Pointer position and hover observation, window offset and cursor shape.

use super::*;

/// Roles treated as interactive controls for [`Cx::disabled_cursor`] and disabled-control
/// explicit [`El::cursor`] hit-testing. Containers (`group`, `list`, `radiogroup`, `toolbar`,
/// etc.) stay out so gaps between children keep the cursor of what they sit in.
const CONTROL_ROLES: [&str; 17] = [
    "button",
    "checkbox",
    "combobox",
    "gridcell",
    "link",
    "menuitem",
    "menuitemcheckbox",
    "menuitemradio",
    "option",
    "radio",
    "searchbox",
    "slider",
    "spinbutton",
    "switch",
    "tab",
    "textbox",
    "treeitem",
];

const _: () = {
    let mut i = 1;
    while i < CONTROL_ROLES.len() {
        let a = CONTROL_ROLES[i - 1].as_bytes();
        let b = CONTROL_ROLES[i].as_bytes();
        let len = if a.len() < b.len() { a.len() } else { b.len() };
        let mut j = 0;
        let mut ordered = a.len() < b.len();
        while j < len {
            if a[j] != b[j] {
                ordered = a[j] < b[j];
                break;
            }
            j += 1;
        }
        assert!(ordered);
        i += 1;
    }
};

/// Inline capacity for eligible ancestors and matched `on_pointer_move` hit indices.
const INLINE_POINTER_MOVE_HITS: usize = 8;

impl RuntimeCore {
    #[doc(hidden)] pub fn pointer_move(&mut self, app: &dyn ViewDriver, x: f32, y: f32) {
        self.observe_pointer_move(x, y, |rt| rt.move_pointer(app, x, y, true, true));
    }

    /// Queues `Action::PointerMove` for every allowed ancestor of `top` (including `top`) whose
    /// hit rect contains `(x, y)` and carries `El::on_pointer_move`, in ascending paint order.
    #[doc(hidden)] pub fn queue_pointer_move_hits(&mut self, x: f32, y: f32, top: usize) {
        if self
            .tree
            .fresh_input_indices()
            .is_some_and(|idx| !idx.has_pointer_move)
        {
            return;
        }
        let mut ancs = rune_core::SmallVec::<(u64, usize), INLINE_POINTER_MOVE_HITS>::new();
        for i in focus::ancestor_indices(&self.tree.nodes, Some(top)) {
            let node = self.tree.node(i);
            if node
                .handlers
                .get()
                .is_some_and(|h| h.on_pointer_move.is_some())
                && self.allowed(i)
            {
                ancs.push((node.id.0, i));
            }
        }
        let eligible = ancs.as_slice();
        if eligible.is_empty() {
            return;
        }
        // When `top` is the sole eligible ancestor and has no per-link multi-hit rects, `top_hit`
        // already confirmed its single hit entry contains `(x, y)`.
        if let &[(_, i)] = eligible
            && i == top
            && self.tree.node(top)
                .text()
                .is_none_or(|t| t.cold.links.is_empty())
        {
            let point = self.pointer_event(top, x, y);
            self.frame.queue.push(Action::PointerMove(
                self.tree.node(top).path.clone(),
                point,
            ));
            return;
        }
        let mut matched =
            rune_core::SmallVec::<usize, INLINE_POINTER_MOVE_HITS>::with_capacity(eligible.len());
        // Match against pre-filtered eligible ancestors before `hit_contains` so non-ancestor hits
        // skip containment, `node_index`, `allowed`, `handlers`, and `node_holds`.
        self.for_each_hit_at(x, y, |id, rect| {
            if let Some(&(_, i)) = eligible.iter().find(|&&(aid, _)| aid == id.0)
                && self.hit_contains(id, rect, x, y)
            {
                matched.push(i);
            }
        });
        for i in matched {
            let point = self.pointer_event(i, x, y);
            self.frame.queue.push(Action::PointerMove(
                self.tree.node(i).path.clone(),
                point,
            ));
        }
    }

    /// `drag_move` false keeps a held drag from getting a `Phase::Move`: a release at the
    /// point the drag last saw has nothing new to report, and its instant transaction would
    /// cut short whatever the press started (a tapped slider's knob mid-spring). `emit_move`
    /// false suppresses `Action::PointerMove` so synthetic position syncs on touch-tap commit
    /// and touch release do not trigger hover/move handlers.
    #[doc(hidden)] pub fn move_pointer(
        &mut self,
        app: &dyn ViewDriver,
        x: f32,
        y: f32,
        drag_move: bool,
        emit_move: bool,
    ) {
        self.move_pointer_inner(app, x, y, drag_move, emit_move);
    }

    fn move_pointer_inner(
        &mut self,
        app: &dyn ViewDriver,
        x: f32,
        y: f32,
        drag_move: bool,
        emit_move: bool,
    ) -> Option<Option<usize>> {
        if !self.pointer.is_touch_input() {
            self.sync_primary_pointer(cx::PrimaryPointer::Hover);
        }
        if self.pointer_position_locked() {
            return None;
        }
        self.sync_presented_scroll_chrome_for_input();
        let was_left = self.pointer.left();
        let moved = self.pointer.pos != Some((x, y));
        if moved || was_left || self.pointer.is_touch_input() {
            self.pointer.hover_paused = false;
            self.release_hover_hold();
        }
        self.pointer.pos = Some((x, y));
        self.pointer.telemetry.last_metrics = self.pointer.telemetry.active.and_then(|t| t.metrics);
        self.autoscroll_moved(x, y);
        let in_vp = self.in_viewport(x, y);
        if in_vp && was_left {
            self.pointer.set_left(false);
        }
        // Retained hit testing depends on `present_event_time_s()` and presenter frames
        // independently of `commit_gen`, so never reuse a cached hit while retained layers
        // are active.
        let retained_active = self.paint.has_active_retained_layers();
        let known_top = if emit_move {
            let top = self.top_hit(x, y);
            if let Some(t) = top {
                self.queue_pointer_move_hits(x, y, t);
            }
            (!retained_active).then_some(top)
        } else {
            None
        };
        let known_hover_top = match known_top {
            Some(None) => Some(None),
            Some(Some(i)) if !self.tree.node(i).focus.hover_below => Some(Some(i)),
            _ => None,
        };
        self.refresh_hover_with_top(x, y, known_top);
        if drag_move
            && !self.pointer.is_touch_input()
            && self.pointer.gesture_arena.has_mouse_contact()
        {
            let now = self.input_clock();
            if self.arena_pointer_move(
                app,
                crate::runtime::input::arena::MOUSE_CONTACT_ID,
                (x, y),
                now,
                false,
            ) {
                return known_hover_top;
            }
        }
        if drag_move {
            self.host.titlebar.move_pointer(x, y);
            if crate::app_drag::is_globally_active() {
                if self.owns_active_app_drag() {
                    if !self.in_viewport(x, y) {
                        if self.try_handoff_app_drag_to_drag_out(app, (x, y)) {
                            return known_hover_top;
                        }
                    } else {
                        self.pointer.app_drag.reset_outside_handoff();
                    }
                }
                self.app_drag_pointer_move(x, y);
                self.drag_edge_scroll_moved(x, y);
            }
        }
        if self.pointer.long_press.has_active_drag() {
            self.pointer.scroll_drag.clear_pending();
            if drag_move {
                self.step_long_press_drag_move(x, y);
            }
            return known_hover_top;
        }
        if self.pointer.scroll_drag.is_panning_or_caught() {
            if drag_move {
                self.step_mouse_scroll_drag_move(x, y);
            }
            return known_hover_top;
        }
        if !self.pointer.is_touch_input() {
            self.step_mouse_long_press_move(x, y);
        }
        let Some(held) = self.pointer.press.held() else {
            if self.edit.text_drag.is_engaged() {
                if drag_move {
                    self.step_text_drag_move(app, x, y, true);
                }
            } else if self.edit.selectable.phase.drag_active() {
                self.pointer.scroll_drag.clear_pending();
                self.selection_drag(x, y);
                self.edge_scroll_moved(x, y);
            } else if drag_move && self.step_mouse_scroll_drag_move(x, y) {
                self.pointer.long_press.disarm_mouse();
            }
            return known_hover_top;
        };
        let (at, drag_out) = (held.at, held.drag_out);
        if self.step_pending_app_drag(app, (x, y)) {
            self.pointer.scroll_drag.clear_pending();
            return known_hover_top;
        }
        if drag_out.is_some_and(|threshold| crate::drag_out::past_threshold(at, (x, y), threshold))
            && let Some(path) = self.pointer.press.path().map(str::to_owned)
            && self.start_drag_out(app, path)
        {
            self.pointer.scroll_drag.clear_pending();
            return known_hover_top;
        }
        if self.edit.text_drag.is_engaged() {
            if drag_move {
                self.step_text_drag_move(app, x, y, true);
            }
            return known_hover_top;
        }
        let claimed = drag_move && self.try_claim_mouse_drag(x, y);
        if claimed {
            self.pointer.scroll_drag.clear_pending();
            self.pointer.long_press.disarm_mouse();
            let claim_top = (!self.paint.has_active_retained_layers())
                .then_some(known_top)
                .flatten();
            self.refresh_hover_with_top(x, y, claim_top);
        } else if drag_move && self.step_mouse_scroll_drag_move(x, y) {
            self.pointer.long_press.disarm_mouse();
            let claim_top = (!self.paint.has_active_retained_layers())
                .then_some(known_top)
                .flatten();
            self.refresh_hover_with_top(x, y, claim_top);
            return known_hover_top;
        }
        let runtime_now = self.input_clock();
        let event_time = self.pointer.touch.event_time;
        let Some(held) = self.pointer.press.held() else {
            return known_hover_top;
        };
        let (d, at, button, is_drag, is_touch, activation) = (
            held.drag,
            held.at,
            held.button,
            held.drag_handler.is_some(),
            held.touch,
            held.activation,
        );
        let past_slop = !held.within_slop((x, y));
        let telemetry = self.pointer.drag_telemetry(d.telemetry);
        let (velocity, time) = if let Some(held) = self.pointer.press.held_mut() {
            held.moved |= past_slop;
            held.drag.telemetry = telemetry;
            if drag_move {
                held.vel.record(event_time, runtime_now, x - at.0, y - at.1);
            }
            (
                held.vel.velocity(event_time, runtime_now),
                held.vel.clock_for(event_time, runtime_now),
            )
        } else {
            ([0.0; 2], self.event_time_for(is_touch))
        };
        self.selection_drag(x, y);
        self.edge_scroll_moved(x, y);
        if drag_move {
            self.drag_edge_scroll_moved(x, y);
        }
        if self.edit.input_click.captured() {
            self.input_drag(x, y, drag_move);
            return known_hover_top;
        }
        let Some(i) = self.pointer.press.path().and_then(|p| self.live_index(p)) else {
            if is_drag
                && self
                    .pointer
                    .press
                    .path()
                    .is_some_and(|p| self.virtual_drag_alive(p))
            {
                let mut hit_updated = false;
                if (moved || was_left || claimed)
                    && let Some(held) = self
                        .pointer
                        .press
                        .held_mut()
                        .filter(|h| h.hit != capture::Hit::Cancelled)
                {
                    held.hit = held.hit.step(capture::HitEvent::Moved { inside: false });
                    hit_updated = true;
                }
                if hit_updated {
                    self.sync_pressing_observer_bounds(false);
                }
                if drag_move
                    && let Some(path) = self.pointer.press.path().map(types::NodePath::from)
                {
                    let (dx, dy) = (x - at.0, y - at.1);
                    let [lx, ly] = [d.start_x + dx, d.start_y + dy];
                    let d = Drag {
                        phase: Phase::Move,
                        x: lx,
                        y: ly,
                        dx,
                        dy,
                        window: [x, y],
                        screen: self.screen_at(x, y),
                        velocity,
                        time,
                        frame_id: self.frame.active_frame_id(),
                        telemetry,
                        ..d
                    };
                    self.frame
                        .queue
                        .push_press(Action::Drag(path, d, button), activation);
                }
            }
            return known_hover_top;
        };
        let (id, r, has_drag) = (
            self.tree.node(i).id,
            self.node_target(i),
            is_drag && !self.node_disabled(i) && self.drags_with(i, button),
        );
        // A hit rect is where the element was drawn (after scrolling); `target` is its
        // unscrolled layout rect, kept only for elements that were never drawn. Only the
        // pointer moving decides whether it's still inside: a button that springs out from
        // under a still pointer stays pressed, as AppKit only re-tracks on a drag.
        if (moved || was_left || claimed)
            && self
                .pointer
                .press
                .held()
                .is_some_and(|h| h.hit != capture::Hit::Cancelled)
        {
            let inside = match self.has_node_hit_at(id, x, y) {
                Some(hit) => hit,
                None if self.host.native_overlay => false,
                None => contains(r, x, y),
            };
            if let Some(held) = self.pointer.press.held_mut() {
                held.hit = held.hit.step(capture::HitEvent::Moved { inside });
            }
            self.sync_pressing_observer_bounds(inside);
        }
        if has_drag && drag_move && self.pointer.press.is_held() {
            let path = self.tree.node(i).path.clone();
            let (dx, dy) = (x - at.0, y - at.1);
            let [lx, ly] = self.to_local(i, x, y);
            let d = Drag {
                phase: Phase::Move,
                x: lx,
                y: ly,
                dx,
                dy,
                window: [x, y],
                screen: self.screen_at(x, y),
                velocity,
                time,
                frame_id: self.frame.active_frame_id(),
                telemetry,
                ..d
            };
            self.frame
                .queue
                .push_press(Action::Drag(path, d, button), activation);
        }
        known_hover_top
    }

    /// Updates pointer coordinates and hover/drag state, returning true only when the move
    /// changed something the next frame must run or paint (queued handlers or drags, hover,
    /// hover-group or press tracks, hovered links, tooltips, text selection drags, OS drag-out,
    /// or a newly armed autoscroll or edge-scroll step).
    #[doc(hidden)] pub fn observe_pointer(&mut self, app: &dyn ViewDriver, x: f32, y: f32) -> bool {
        if self.pointer_position_locked() {
            return false;
        }
        let mode_switch = !self.pointer.is_touch_input()
            && self.host.primary_pointer != cx::PrimaryPointer::Hover;
        if !mode_switch
            && !self.pointer.metrics_changed()
            && self.pointer.pos == Some((x, y))
            && !self.pointer.left()
        {
            return false;
        }
        let was_dirty = self.commit.dirty;
        let prev_commit_gen = self.commit.commit_gen();
        let queued = self.frame.queue.len();
        let capture_inside = self.pointer.press_inside();
        let prev_link = self.hovered_link();
        let prev_link_pressed = self
            .pointer
            .press_held()
            .is_some_and(|h| h.link.is_some() && !h.moved && h.inside());
        // `revision` bumps on every drag endpoint or `far.path` change; `dragging` also catches
        // `Dragging` <-> `Placed` transitions (such as `drop_press`) that keep identical endpoints
        // without bumping `revision`, avoiding `selection_drag_snapshot`'s `far.path` clones.
        let prev_sel_dragging = self.edit.selectable.phase.dragging();
        let prev_sel_rev = self.edit.selectable.revision;
        let check_drop_caret = self.edit.text_drag.is_engaged();
        let prev_drop_caret = if check_drop_caret {
            self.edit.text_drag.drop_caret().cloned()
        } else {
            None
        };
        let prev_edge = self.edit.selectable.edge.running();
        let prev_drag_edge = self.scroll.drag_edge.running();
        let prev_autoscroll = self.pointer.autoscroll_armed();
        let known_hover_top = self.observe_pointer_move(x, y, |rt| rt.move_pointer_inner(app, x, y, true, true));
        let sel_dragging = self.edit.selectable.phase.dragging();
        if (!was_dirty && self.commit.dirty)
            || self.frame.queue.len() != queued
            || self.pointer.press_inside() != capture_inside
            || self.pointer.drag_out_request.is_some()
            || self.host.titlebar.action.is_some()
            || self.hovered_link() != prev_link
            || self
                .pointer
                .press_held()
                .is_some_and(|h| h.link.is_some() && !h.moved && h.inside())
                != prev_link_pressed
            || sel_dragging != prev_sel_dragging
            || (sel_dragging && self.edit.selectable.revision != prev_sel_rev)
            || (check_drop_caret && self.edit.text_drag.drop_caret() != prev_drop_caret.as_ref())
            || (!prev_edge && self.edit.selectable.edge.running())
            || (!prev_drag_edge && self.scroll.drag_edge.running())
            || (!prev_autoscroll && self.pointer.autoscroll_armed())
            || self.pointer.scroll_drag.is_panning()
            || self.has_due_scroll_snap()
            || crate::app_drag::is_globally_active()
        {
            return true;
        }
        let known_top = if !self.pointer.hovers() || self.pointer.pos.is_none() {
            Some(None)
        } else if !self.paint.has_active_retained_layers()
            && self.pointer.pos == Some((x, y))
            && self.commit.commit_gen() == prev_commit_gen
        {
            known_hover_top
        } else {
            None
        };
        self.interaction_changes_with_top(known_top) || self.help_changes()
    }

    /// A button holds the pointer: the OS keeps sending its moves to this window, and a leave
    /// waits for the release.
    #[inline]
    #[doc(hidden)] pub fn pointer_captured(&self) -> bool {
        self.pointer.captured() || self.edit.selectable.phase.drag_active() || self.edit.text_drag.is_engaged()
    }

    /// The host's window content top-left in desktop pixels; `None` where it has none.
    #[doc(hidden)] pub fn set_window_pixels(&mut self, pixels: Option<(i32, i32)>) {
        self.host.window_pixels = pixels;
    }

    /// (x, y) window points in desktop pixels (`Drag::screen_point`).
    #[doc(hidden)] pub fn screen_at(&self, x: f32, y: f32) -> Option<(i32, i32)> {
        let s = self.env.scale;
        self.host
            .window_pixels
            .map(|(px, py)| (px + (x * s).round() as i32, py + (y * s).round() as i32))
    }

    /// The host moved its window by (dx, dy) points under a still pointer. Keep the pointer and
    /// a held press's origin in window points, so a drag that moves its own window still reports
    /// pointer travel in `Drag::dx`/`dy`.
    #[inline]
    #[doc(hidden)] pub fn window_moved(&mut self, dx: f32, dy: f32) {
        self.pointer.window_moved(dx, dy);
        self.edit.selectable.phase.window_moved(dx, dy);
    }

    /// Whether an active pointer capture, drag, pointer lock, autoscroll, or gesture is currently
    /// in progress (distinct from a stationary resting pointer hover).
    #[inline]
    #[doc(hidden)] pub fn has_active_pointer_interaction(&self) -> bool {
        self.pointer_captured()
            || self.pointer_locked()
            || self.pointer.drag_out_request.is_some()
            || self.pointer.autoscroll_armed()
            || self.pointer.touch_hold_deadline().is_some()
            || self.pointer.long_press.is_active()
            || self.pointer.gesture_arena.is_active()
            || self.dragging_files()
            || !self.pointer.app_drag.is_idle()
            || self.pointer.app_drag.has_hover()
            || crate::app_drag::is_globally_active()
            || self.scroll.drag_edge.running()
    }

    /// Whether any mouse button is currently held down anywhere in this window.
    #[inline]
    #[doc(hidden)] pub fn any_button_down(&self) -> bool {
        self.pointer.any_button_down()
    }

    /// Whether any pointer hover, capture, drag-out, autoscroll, touch-hold or file drag is active.
    #[doc(hidden)] pub fn has_pointer_activity(&self) -> bool {
        self.pointer.pos.is_some()
            || self.pointer_captured()
            || self.pointer_locked()
            || self.pointer.drag_out_request.is_some()
            || self.pointer.autoscroll_armed()
            || self.pointer.touch_hold_deadline().is_some()
            || self.pointer.long_press.is_active()
            || self.pointer.gesture_arena.is_active()
            || self.dragging_files()
            || !self.pointer.app_drag.is_idle()
            || self.pointer.app_drag.has_hover()
            || self.scroll.drag_edge.running()
    }

    /// Returns the active programmatic per-window cursor override (`Tx::set_cursor`).
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn cursor_override(&self) -> Option<crate::Cursor> {
        self.pointer.cursor_override
    }

    /// Clears any programmatic per-window cursor override (called on pointer leave).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn clear_cursor_override(&mut self) {
        self.pointer.cursor_override = None;
    }

    /// Tracks the last logical window pointer coordinates observed before `App::on_window_event`
    /// so consumed `PointerMoved` events still supply `PointerButton::position` and keep
    /// `OsCursor` active for `Tx::set_cursor`.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn set_hook_pointer(&mut self, pos: Option<(f32, f32)>) {
        self.pointer.hook_pointer = pos;
    }

    /// Last logical window pointer position recorded for `App::on_window_event`.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn hook_pointer(&self) -> Option<(f32, f32)> {
        self.pointer.hook_pointer
    }

    /// Whether the pointer is known to be inside the window via `App::on_window_event`.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn pointer_hook_inside(&self) -> bool {
        self.pointer.hook_pointer.is_some()
    }

    pub fn pointer_leave(&mut self) {
        if self.pointer_position_locked() {
            return;
        }
        if self.edit.text_drag.is_active() {
            let at = self.pointer.pos.unwrap_or((0.0, 0.0));
            if self.handoff_text_drag_to_drag_out(at) {
                return;
            }
        }
        self.pointer.cursor_override = None;
        self.pointer.hook_pointer = None;
        self.pointer.long_press.disarm_mouse();
        self.stop_drag_edge_scroll();
        self.wheel_lost();
        self.host.titlebar.leave();
        self.pointer.hovered = None;
        self.pointer.hover_hit = None;
        self.pointer.clear_hover_cache();
        if !self.pointer.captured() {
            self.pointer.pos = None;
        } else {
            self.pointer.set_left(true);
            if self.pointer.pressing() { self.sync_pressing_observer_bounds(false); }
        }
        if self.pointer.app_drag.has_hover() || crate::app_drag::is_globally_active() {
            self.app_drag_pointer_leave();
        }
        self.refresh_hover_within();
        self.refresh_link_hover(false);
        self.refresh_text_hover(false);
    }

    /// A press on an element is held (the hand drives whatever follows it).
    #[inline]
    pub fn pressing(&self) -> bool {
        self.pointer.pressing()
    }

    #[inline]
    pub fn pointer(&self) -> Option<(f32, f32)> {
        self.pointer.pos()
    }

    /// Native overlay regions from the most recent frame, in logical view points (`[x0, y0, x1, y1]`).
    /// Map through [`Self::to_window`] before forwarding to a native surface or OS input shape.
    #[inline]
    pub fn hit_regions(&self) -> &[[f32; 4]] {
        self.hit.overlay_hits()
    }

    /// Collects web click-through hit state for `App::click_through_empty(true)`: appends every
    /// live interactive, scroll, overlay, popover, tooltip, drop, and disabled-control bounding
    /// rect in logical window CSS points (`[x0, y0, x1, y1]`) to `out` and returns `true` when
    /// active interaction (held press, pointer capture, touch, pointer lock, autoscroll, open
    /// popup menu, or whole-window modal) must keep the canvas in `pointer-events: auto`.
    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn collect_web_click_through(&self, out: &mut Vec<f32>) -> bool {
        let mut push_rect = |r: [f32; 4]| {
            let w = self.to_window(r);
            if w.iter().all(|v| v.is_finite()) && w[0] < w[2] && w[1] < w[3] {
                out.extend_from_slice(&w);
            }
        };
        for &(id, rect) in self.hit.hits() {
            push_rect(self.hit_screen_rect(id, rect));
        }
        for &(id, rect) in &self.hit.wheel_hits {
            push_rect(self.hit_screen_rect(id, rect));
        }
        for &rect in self.hit.overlay_hits() {
            push_rect(rect);
        }
        for &(id, rect, _, _) in self.hit.help_hits() {
            push_rect(self.hit_screen_rect(id, rect));
        }
        for &(id, rect, _) in &self.hit.drop_hits {
            push_rect(self.hit_screen_rect(id, rect));
        }
        if self.tree.has_disabled
            && self.tree.built
            && self.paint.drawn.len() == self.tree.nodes.len()
            && self.paint.inh_scratch.len() == self.tree.nodes.len()
        {
            for i in self.tree.walk_present() {
                if !self.is_disabled_control(i) || self.subtree_exiting(i) || !self.allowed(i) {
                    continue;
                }
                let Some(h) = self.paint.inh_scratch.get(i) else {
                    continue;
                };
                if h.anchor_hidden() || (h.opacity <= 0.001 && self.paint.inh_mod_of(h).hit_opacity <= 0.001) {
                    continue;
                }
                if let Some((rect, _)) = self.node_conservative_screen_rect(i) {
                    push_rect(rect);
                }
            }
        }
        self.pressing()
            || self.pointer_captured()
            || self.touching()
            || self.pointer_locked()
            || self.autoscroll_active()
            || self.popup_menu().is_some()
            || self.has_window_modal()
    }
}

#[doc(hidden)] pub mod resolve;
