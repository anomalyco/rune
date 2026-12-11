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

impl RuntimeCore {
    pub(crate) fn pointer_move(&mut self, app: &dyn ViewDriver, x: f32, y: f32) { self.move_pointer(app, x, y, true, true); }

    /// Queues `Action::PointerMove` for every allowed ancestor of `top` (including `top`) whose
    /// hit rect contains `(x, y)` and carries `El::on_pointer_move`, in ascending paint order.
    pub(in crate::runtime) fn queue_pointer_move_hits(&mut self, x: f32, y: f32, top: usize) {
        if self.tree.fresh_input_indices().is_some_and(|idx| !idx.has_pointer_move) {
            return;
        }
        let mut single: Option<usize> = None;
        let mut count = 0usize;
        for i in focus::ancestor_indices(&self.tree.nodes, Some(top)) {
            if self.tree.nodes[i].handlers.get().is_some_and(|h| h.on_pointer_move.is_some())
                && self.allowed(i)
            {
                single = Some(i);
                count += 1;
            }
        }
        if count == 0 {
            return;
        }
        // When `top` is the sole eligible ancestor and has no per-link multi-hit rects, `top_hit`
        // already confirmed its single hit entry contains `(x, y)`.
        if count == 1
            && single == Some(top)
            && self.tree.nodes[top].text().is_none_or(|t| t.cold.links.is_empty())
        {
            let point = self.pointer_event(top, x, y);
            self.frame.queue.push(Action::PointerMove(self.tree.nodes[top].path.to_string(), point));
            return;
        }
        let mut matched = Vec::with_capacity(count);
        self.for_each_hit_at(x, y, |id, rect| {
            if self.hit_contains(id, rect, x, y)
                && let Some(&i) = self.tree.node_index.get(&id)
                && self.allowed(i)
                && self.tree.nodes[i].handlers.get().is_some_and(|h| h.on_pointer_move.is_some())
                && self.node_holds(i, top)
            {
                matched.push(i);
            }
        });
        for i in matched {
            let point = self.pointer_event(i, x, y);
            self.frame.queue.push(Action::PointerMove(self.tree.nodes[i].path.to_string(), point));
        }
    }

    /// `drag_move` false keeps a held drag from getting a `Phase::Move`: a release at the
    /// point the drag last saw has nothing new to report, and its instant transaction would
    /// cut short whatever the press started (a tapped slider's knob mid-spring). `emit_move`
    /// false suppresses `Action::PointerMove` so synthetic position syncs on touch-tap commit
    /// and touch release do not trigger hover/move handlers.
    pub(in crate::runtime) fn move_pointer(&mut self, app: &dyn ViewDriver, x: f32, y: f32, drag_move: bool, emit_move: bool) {
        if !self.pointer.is_touch_input() {
            self.sync_primary_pointer(cx::PrimaryPointer::Hover);
        }
        if self.pointer_position_locked() { return; }
        self.sync_presented_scroll_chrome_for_input();
        let was_left = self.pointer.left();
        let moved = self.pointer.pos != Some((x, y));
        if moved || was_left || self.pointer.is_touch_input() { self.pointer.hover_paused = false; self.release_hover_hold(); }
        self.pointer.pos = Some((x, y));
        self.pointer.telemetry.last_metrics = self.pointer.telemetry.active.and_then(|t| t.metrics);
        self.autoscroll_moved(x, y);
        let in_vp = self.in_viewport(x, y);
        if in_vp { self.pointer.set_left(false); }
        if emit_move && !self.pointer.is_touch_input() && !was_left && in_vp {
            self.pointer.moved_for_frame = true;
        }
        let known_top = if emit_move {
            let top = self.top_hit(x, y);
            if let Some(t) = top {
                self.queue_pointer_move_hits(x, y, t);
            }
            Some(top)
        } else {
            None
        };
        self.refresh_hover_with_top(x, y, known_top);
        if drag_move && !self.pointer.is_touch_input() && self.pointer.gesture_arena.has_mouse_contact() {
            let now = self.input_clock();
            if self.arena_pointer_move(
                app,
                crate::runtime::input::arena::MOUSE_CONTACT_ID,
                (x, y),
                now,
                false,
            ) {
                return;
            }
        }
        if drag_move {
            self.host.titlebar.move_pointer(x, y);
            if crate::app_drag::is_globally_active() {
                if self.owns_active_app_drag() {
                    if !self.in_viewport(x, y) {
                        if self.try_handoff_app_drag_to_drag_out(app, (x, y)) {
                            return;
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
            if drag_move {
                self.step_long_press_drag_move(x, y);
            }
            return;
        }
        if !self.pointer.is_touch_input() {
            self.step_mouse_long_press_move(x, y);
        }
        let Some(held) = self.pointer.press.held() else {
            if self.edit.selectable.phase.drag_active() {
                self.selection_drag(x, y);
                self.edge_scroll_moved(x, y);
            }
            return;
        };
        let (path, at, drag_out) = (held.path.clone(), held.at, held.drag_out);
        if self.step_pending_app_drag(app, (x, y)) {
            return;
        }
        if drag_out.is_some_and(|threshold| crate::drag_out::past_threshold(at, (x, y), threshold)) && self.start_drag_out(app, path) {
            return;
        }
        if self.edit.text_drag.is_engaged() {
            if drag_move {
                self.step_text_drag_move(x, y, true);
            }
            return;
        }
        let claimed = drag_move && self.try_claim_mouse_drag(x, y);
        if claimed {
            self.pointer.long_press.disarm_mouse();
            self.refresh_hover(x, y);
        }
        let runtime_now = self.input_clock();
        let event_time = self.pointer.touch.event_time;
        let Some(held) = self.pointer.press.held() else { return };
        let (path, d, at, button, is_drag, is_touch, activation) = (held.path.clone(), held.drag, held.at, held.button, held.drag_handler.is_some(), held.touch, held.activation);
        let past_slop = !held.within_slop((x, y));
        let telemetry = self.pointer.drag_telemetry(d.telemetry);
        let (velocity, time) = if let Some(held) = self.pointer.press.held_mut() {
            held.moved |= past_slop;
            held.drag.telemetry = telemetry;
            if drag_move {
                held.vel.record(event_time, runtime_now, x - at.0, y - at.1);
            }
            (held.vel.velocity(event_time, runtime_now), held.vel.clock_for(event_time, runtime_now))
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
            return;
        }
        let Some(i) = self.live_index(&path) else {
            if is_drag && self.virtual_drag_alive(&path) {
                if (moved || was_left || claimed)
                    && let Some(held) = self.pointer.press.held_mut().filter(|h| h.hit != capture::Hit::Cancelled)
                {
                    held.hit = held.hit.step(capture::HitEvent::Moved { inside: false });
                }
                if drag_move {
                    let (dx, dy) = (x - at.0, y - at.1);
                    let [lx, ly] = [d.start_x + dx, d.start_y + dy];
                    let d = Drag { phase: Phase::Move, x: lx, y: ly, dx, dy, window: [x, y], screen: self.screen_at(x, y), velocity, time, telemetry, ..d };
                    self.frame.queue.push_press(Action::Drag(path, d, button), activation);
                }
            }
            return;
        };
        let (id, r, has_drag) = (self.tree.nodes[i].id, self.tree.nodes[i].target, is_drag && self.drags_with(i, button));
        // A hit rect is where the element was drawn (after scrolling); `target` is its
        // unscrolled layout rect, kept only for elements that were never drawn. Only the
        // pointer moving decides whether it's still inside: a button that springs out from
        // under a still pointer stays pressed, as AppKit only re-tracks on a drag.
        if (moved || was_left || claimed) && self.pointer.press.held().is_some_and(|h| h.hit != capture::Hit::Cancelled) {
            let inside = match self.has_node_hit_at(id, x, y) {
                Some(hit) => hit,
                None if self.host.native_overlay => false,
                None => contains(r, x, y),
            };
            if let Some(held) = self.pointer.press.held_mut() {
                held.hit = held.hit.step(capture::HitEvent::Moved { inside });
            }
        }
        if has_drag && drag_move {
            let (dx, dy) = (x - at.0, y - at.1);
            let [lx, ly] = self.to_local(i, x, y);
            let d = Drag { phase: Phase::Move, x: lx, y: ly, dx, dy, window: [x, y], screen: self.screen_at(x, y), velocity, time, telemetry, ..d };
            self.frame.queue.push_press(Action::Drag(path, d, button), activation);
        }
    }

    /// Updates pointer coordinates and hover/drag state, returning true only when the move
    /// changed something the next frame must run or paint (queued handlers or drags, hover,
    /// hover-group or press tracks, hovered links, tooltips, text selection drags, OS drag-out,
    /// or a newly armed autoscroll or edge-scroll step).
    pub(crate) fn observe_pointer(&mut self, app: &dyn ViewDriver, x: f32, y: f32) -> bool {
        if self.pointer_position_locked() { return false; }
        let mode_switch = !self.pointer.is_touch_input() && self.host.primary_pointer != cx::PrimaryPointer::Hover;
        if !mode_switch && !self.pointer.metrics_changed() && self.pointer.pos == Some((x, y)) && !self.pointer.left() { return false; }
        let was_dirty = self.commit.dirty;
        let queued = self.frame.queue.len();
        let capture_inside = self.pointer.press_inside();
        let prev_link = self.hovered_link();
        let prev_link_pressed = self.pointer.press_held().is_some_and(|h| h.link.is_some() && !h.moved && h.inside());
        let prev_sel = self.selection_drag_snapshot();
        let prev_drop_caret = self.edit.text_drag.drop_caret().cloned();
        let prev_edge = self.edit.selectable.edge.running();
        let prev_drag_edge = self.scroll.drag_edge.running();
        let prev_autoscroll = self.pointer.autoscroll_armed();
        self.pointer_move(app, x, y);
        (!was_dirty && self.commit.dirty)
            || self.frame.queue.len() != queued
            || self.pointer.press_inside() != capture_inside
            || self.pointer.drag_out_request.is_some()
            || self.host.titlebar.action.is_some()
            || self.hovered_link() != prev_link
            || self.pointer.press_held().is_some_and(|h| h.link.is_some() && !h.moved && h.inside()) != prev_link_pressed
            || self.selection_drag_snapshot() != prev_sel
            || self.edit.text_drag.drop_caret() != prev_drop_caret.as_ref()
            || (!prev_edge && self.edit.selectable.edge.running())
            || (!prev_drag_edge && self.scroll.drag_edge.running())
            || (!prev_autoscroll && self.pointer.autoscroll_armed())
            || self.has_due_scroll_snap()
            || crate::app_drag::is_globally_active()
            || self.interaction_changes()
            || self.help_changes()
    }

    /// A button holds the pointer: the OS keeps sending its moves to this window, and a leave
    /// waits for the release.
    #[inline]
    pub(crate) fn pointer_captured(&self) -> bool { self.pointer.captured() || self.edit.selectable.phase.drag_active() }

    /// The host's window content top-left in desktop pixels; `None` where it has none.
    pub(crate) fn set_window_pixels(&mut self, pixels: Option<(i32, i32)>) {
        self.host.window_pixels = pixels;
    }

    /// (x, y) window points in desktop pixels (`Drag::screen_point`).
    pub(in crate::runtime) fn screen_at(&self, x: f32, y: f32) -> Option<(i32, i32)> {
        let s = self.env.scale;
        self.host.window_pixels.map(|(px, py)| (px + (x * s).round() as i32, py + (y * s).round() as i32))
    }

    /// The host moved its window by (dx, dy) points under a still pointer. Keep the pointer and
    /// a held press's origin in window points, so a drag that moves its own window still reports
    /// pointer travel in `Drag::dx`/`dy`.
    #[inline]
    pub(crate) fn window_moved(&mut self, dx: f32, dy: f32) {
        self.pointer.window_moved(dx, dy);
        self.edit.selectable.phase.window_moved(dx, dy);
    }

    /// Whether an active pointer capture, drag, pointer lock, autoscroll, or gesture is currently
    /// in progress (distinct from a stationary resting pointer hover).
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub(crate) fn has_active_pointer_interaction(&self) -> bool {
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
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub(crate) fn any_button_down(&self) -> bool {
        self.pointer.any_button_down()
    }

    /// Whether any pointer hover, capture, drag-out, autoscroll, touch-hold or file drag is active.
    pub(in crate::runtime) fn has_pointer_activity(&self) -> bool {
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
    #[cfg(test)]
    #[inline]
    pub(crate) fn cursor_override(&self) -> Option<crate::Cursor> {
        self.pointer.cursor_override
    }

    /// Clears any programmatic per-window cursor override (called on pointer leave).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    pub(crate) fn clear_cursor_override(&mut self) {
        self.pointer.cursor_override = None;
    }

    /// Tracks the last logical window pointer coordinates observed before `App::on_window_event`
    /// so consumed `PointerMoved` events still supply `PointerButton::position` and keep
    /// `OsCursor` active for `Tx::set_cursor`.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    pub(crate) fn set_hook_pointer(&mut self, pos: Option<(f32, f32)>) {
        self.pointer.hook_pointer = pos;
    }

    /// Last logical window pointer position recorded for `App::on_window_event`.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    pub(crate) fn hook_pointer(&self) -> Option<(f32, f32)> {
        self.pointer.hook_pointer
    }

    /// Whether the pointer is known to be inside the window via `App::on_window_event`.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    pub(crate) fn pointer_hook_inside(&self) -> bool {
        self.pointer.hook_pointer.is_some()
    }

    pub fn pointer_leave(&mut self) {
        if self.pointer_position_locked() { return; }
        self.pointer.moved_for_frame = false;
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
        }
        if self.pointer.app_drag.has_hover() || crate::app_drag::is_globally_active() {
            self.app_drag_pointer_leave();
        }
        self.refresh_hover_within();
        self.refresh_link_hover(false);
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
    pub fn hit_regions(&self) -> &[[f32; 4]] { self.hit.overlay_hits() }

    /// Collects web click-through hit state for `App::click_through_empty(true)`: appends every
    /// live interactive, scroll, overlay, popover, tooltip, drop, and disabled-control bounding
    /// rect in logical window CSS points (`[x0, y0, x1, y1]`) to `out` and returns `true` when
    /// active interaction (held press, pointer capture, touch, pointer lock, autoscroll, open
    /// popup menu, or whole-window modal) must keep the canvas in `pointer-events: auto`.
    #[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
    pub(crate) fn collect_web_click_through(&self, out: &mut Vec<f32>) -> bool {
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
            for i in 0..self.tree.nodes.len() {
                if !self.is_disabled_control(i) || self.subtree_exiting(i) || !self.allowed(i) {
                    continue;
                }
                let Some(h) = self.paint.inh_scratch.get(i) else { continue };
                if h.anchor_hidden() || (h.opacity <= 0.001 && h.hit_opacity <= 0.001) {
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

    /// The element the pointer's shape is read from: the pressed or long-press-dragged one while
    /// a gesture holds the pointer (the text that holds the selection while a drag selects), else
    /// the one under (`x`, `y`), or the held hover while moving layout holds it.
    fn cursor_origin(&self, x: f32, y: f32) -> Option<usize> {
        if self.edit.selectable.phase.dragging() {
            return self.selection_holder();
        }
        match self.pointer.press.path().or_else(|| self.pointer.long_press.active_drag_path()) {
            Some(p) => self.live_index(p).filter(|&i| self.allowed(i)),
            // Moving layout holds hover: the cursor stays with what the pointer was over.
            None => self.held_hover().flatten().or_else(|| self.cursor_target(x, y)),
        }
    }

    /// The path of the element [`Self::cursor`] reads the shape from, for the tree dump. `None`
    /// while the pointer is outside the window, over no element, or panning an autoscroll.
    pub(crate) fn cursor_path(&self) -> Option<&str> {
        if self.pointer.cursor_override.is_some() { return None; }
        let (x, y) = self.pointer.pos.filter(|&(x, y)| self.in_viewport(x, y))?;
        if self.autoscroll_cursor().is_some() { return None; }
        self.cursor_origin(x, y).map(|i| self.tree.nodes[i].path.as_str())
    }

    /// Resolves the cursor shape at view point `(x, y)`, returning the node that owns the
    /// resolved cursor and, for inline text links, the hit link index.
    pub(super) fn resolve_cursor_at(
        &self,
        x: f32,
        y: f32,
    ) -> (crate::el::Cursor, Option<usize>, Option<usize>) {
        // An element on its way out has no cursor: `Cursor::Hidden` ends when it's removed.
        // Selectable text and hoverable hit targets keep their own cursor inside a pressable or
        // draggable ancestor.
        let Some(mut i) = self.cursor_origin(x, y) else {
            return (crate::el::Cursor::Default, None, None);
        };
        if self.explicit_cursor(i).is_none()
            && (self.tree.nodes[i].input.is_some() || self.tree.nodes[i].role() == "textbox")
            && !self.disabled_textbox(i)
        {
            let c = if let Some(dc) = self.input_selection_drag_cursor(i, x, y) {
                dc
            } else if self.input_pointer_cursor(i, x, y) {
                crate::el::Cursor::Pointer
            } else {
                crate::el::Cursor::Text
            };
            return (c, Some(i), None);
        }
        if (self.is_selectable(i) || self.tree.nodes[i].handlers.cursor.is_none())
            && !self.edit.selectable.phase.dragging()
            && let Some(link_idx) = self.link_at(i, x, y)
        {
            // The hand, unless the text names another shape for its links (`El::link_cursor`).
            let c = self.tree.nodes[i]
                .text()
                .and_then(|t| t.cold.link_cursor)
                .unwrap_or(crate::el::Cursor::Pointer);
            return (c, Some(i), Some(link_idx));
        }
        if self.explicit_cursor(i).is_none()
            && let Some(edge) = self.bare_resize_edge(i)
        {
            return (edge.cursor(), Some(i), None);
        }
        loop {
            if let Some(c) = self.explicit_cursor(i) {
                return (c, Some(i), None);
            }
            if self.is_disabled_control(i) {
                // An explicit cursor on an enclosing disabled control (such as `.cursor(..)` on a
                // disabled `TextInput` or `NumberField` wrapper) wins over `disabled_cursor` and
                // `press_cursor`'s default arrow without letting an enabled ancestor's cursor
                // (such as a canvas's `Crosshair`) bleed through.
                if let Some(c) = self.disabled_control_explicit_cursor(i) {
                    return (c, Some(i), None);
                }
                if !self.disabled_cursor_suppressed(i) {
                    if let Some(dc) = self.commit.defaults.disabled_cursor {
                        return (dc, Some(i), None);
                    }
                    if self.commit.defaults.press_cursor.is_some() {
                        return (crate::el::Cursor::Default, Some(i), None);
                    }
                }
            } else if let Some(pc) = self.commit.defaults.press_cursor {
                let disabled = self.tree.nodes[i].a11y.disabled || self.disabled_textbox(i);
                if disabled && !self.disabled_cursor_suppressed(i) {
                    return (crate::el::Cursor::Default, Some(i), None);
                }
                if !disabled
                    && (self.tree.nodes[i].handlers.on_press.is_some()
                        || self.tree.nodes[i].handlers.on_double_press.is_some())
                {
                    return (pc, Some(i), None);
                }
            }
            let Some(parent) = self.tree.nodes[i].parent() else {
                return (crate::el::Cursor::Default, None, None);
            };
            i = parent;
        }
    }

    /// The pointer shape the shell should show: an active programmatic override
    /// ([`Tx::set_cursor`](crate::Tx::set_cursor)) while the pointer is inside the window, else
    /// the pressed element's while a gesture holds the pointer, else the one under it in the
    /// current frame (the held hover while moving layout holds it), from the nearest ancestor that
    /// sets one. The arrow while the pointer is outside the window.
    pub fn cursor(&self) -> crate::el::Cursor {
        let in_view = self.pointer.pos.filter(|&(x, y)| self.in_viewport(x, y));
        if let Some(override_cursor) = self.pointer.cursor_override {
            return if in_view.is_some() || self.pointer.hook_pointer.is_some() {
                override_cursor
            } else {
                crate::el::Cursor::Default
            };
        }
        let Some((x, y)) = in_view else { return crate::el::Cursor::Default };
        if let Some(pan) = self.autoscroll_cursor() { return pan; }
        self.resolve_cursor_at(x, y).0
    }


    /// Whether `n` carries an explicit [`crate::El::cursor`] (excluding the auto-assigned
    /// `TextFlags::SELECTABLE_CURSOR`) without registering its full box in `hit.hits`.
    #[inline]
    pub(in crate::runtime) fn is_handlerless_explicit_cursor(n: &Node) -> bool {
        let Some(h) = n.handlers.get() else { return false };
        if h.cursor.is_none()
            || n.text()
                .as_ref()
                .is_some_and(|t| t.flags.has(crate::el::TextFlags::SELECTABLE_CURSOR))
        {
            return false;
        }
        // Non-selectable linked text only pushes its link glyph boxes into `hit.hits`, leaving
        // the plain text around those links without a full-box hit rect.
        let link_only_hits = n.input.is_none()
            && n.text()
                .as_ref()
                .is_some_and(|t| !t.selectable && t.cold.get().is_some_and(|c| !c.links.is_empty()));
        if link_only_hits {
            return true;
        }
        !(n.vis_flags.hit()
            || h.takes_hit()
            || n.input.is_some()
            || n.role() == "textbox"
            || n.window_drag() != crate::el::WindowDrag::None
            || n.focus.get().is_some_and(|f| f.enabled)
            || n.vis.cold.get().is_some_and(|c| c.image_menu.is_some()))
    }

    /// The explicit cursor set on node `i`, or implicit `Cursor::Text` from
    /// `TextFlags::SELECTABLE_CURSOR` while text selection is enabled.
    #[inline]
    pub(in crate::runtime) fn explicit_cursor(&self, i: usize) -> Option<crate::el::Cursor> {
        let n = &self.tree.nodes[i];
        let Some(c) = n.handlers.cursor else {
            let auto = n.text()
                .as_ref()
                .is_some_and(|t| t.flags.has(crate::el::TextFlags::SELECTABLE_CURSOR));
            return (auto && self.is_selectable(i)).then_some(crate::el::Cursor::Text);
        };
        if n.text().is_some_and(|t| t.flags.has(crate::el::TextFlags::SELECTABLE_CURSOR))
            && !self.is_selectable(i)
        {
            return None;
        }
        Some(if n.flow() == crate::el::Flow::Rtl && n.vis.mirror_rtl {
            match c {
                crate::el::Cursor::ResizeNwse => crate::el::Cursor::ResizeNesw,
                crate::el::Cursor::ResizeNesw => crate::el::Cursor::ResizeNwse,
                other => other,
            }
        } else {
            c
        })
    }

    /// Whether node `i` is a control: has a control role, a press or drag handler, or a text field.
    #[inline]
    pub(in crate::runtime) fn is_control(&self, i: usize) -> bool {
        let n = &self.tree.nodes[i];
        CONTROL_ROLES.binary_search(&n.role()).is_ok()
            || n.input.is_some()
            || n.handlers.get().is_some_and(|h| {
                h.on_press.is_some()
                    || h.on_double_press.is_some()
                    || h.on_drag.is_some()
                    || h.drag_out.is_some()
                    || h.app_drag.is_some()
            })
    }

    /// Whether node `i` is a disabled control (`El::disabled` or `El::aria_disabled`, directly or
    /// through a disabled ancestor, or a `role("textbox")` wrapper whose editors are all disabled).
    #[inline]
    pub(in crate::runtime) fn is_disabled_control(&self, i: usize) -> bool {
        self.is_control(i) && (self.node_disabled(i) || self.disabled_textbox(i))
    }

    /// Whether node `i` or an ancestor opted out via [`El::no_disabled_cursor`].
    #[inline]
    pub(in crate::runtime) fn disabled_cursor_suppressed(&self, i: usize) -> bool {
        std::iter::successors(Some(i), |&p| self.tree.nodes[p].parent())
            .any(|k| self.tree.nodes[k].handlers.no_disabled_cursor)
    }

    /// Explicit cursor on disabled control `i` itself or on an enclosing disabled control
    /// (skipping non-control layout wrappers between them, never reading non-disabled ancestors).
    #[inline]
    pub(in crate::runtime) fn disabled_control_explicit_cursor(&self, i: usize) -> Option<crate::el::Cursor> {
        std::iter::successors(Some(i), |&p| self.tree.nodes[p].parent())
            .filter(|&p| p == i || self.is_disabled_control(p))
            .find_map(|p| self.explicit_cursor(p))
    }

    /// Whether node `i` is a disabled text input (itself or via a disabled ancestor), or a
    /// `role("textbox")` wrapper whose descendant text inputs are all disabled.
    pub(in crate::runtime) fn disabled_textbox(&self, i: usize) -> bool {
        if self.node_disabled(i) { return true; }
        let n = &self.tree.nodes[i];
        if n.input.is_some() || n.role() != "textbox" { return false; }
        let mut any = false;
        for j in (i + 1)..self.tree.nodes.len() {
            if !self.node_holds(i, j) { break; }
            if self.tree.nodes[j].input.is_some() {
                any = true;
                if !self.node_disabled(j) { return false; }
            }
        }
        any
    }
}
