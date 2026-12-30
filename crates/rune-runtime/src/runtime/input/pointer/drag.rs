//! Drag lifecycle: cancel, held-drag sync and drag-out handoff.

use super::*;

impl RuntimeCore {
    #[doc(hidden)] pub fn cancel_pointer(&mut self) {
        let _ = self.cancel_pointer_unended_with(false);
    }

    /// Like [`Self::cancel_pointer`], omitting [`Self::pointer_leave`] so pointer position and
    /// hover state remain intact (used when a Wayland layer-shell overlay loses keyboard focus
    /// without a pointer leave event).
    #[doc(hidden)] pub fn cancel_pointer_keep_hover(&mut self) {
        let _ = self.cancel_pointer_unended_with(true);
    }

    /// Like [`Self::cancel_pointer`], preserving an active in-app payload drag owned by this
    /// window (along with its hover/preview and held primary mouse button) while cancelling any
    /// unrelated pointer/touch captures. Used on Wayland when `wl_data_device.start_drag` causes
    /// the compositor to emit `wl_pointer.leave` (`CaptureLost`), `wl_keyboard.leave`, or
    /// `wl_touch.cancel` while its DnD grab owns drop and cancellation.
    #[doc(hidden)] pub fn cancel_pointer_keep_app_drag(&mut self) {
        if !self.owns_active_app_drag() {
            self.cancel_pointer();
            return;
        }
        self.cancel_touch_contacts_keep_app_drag();
        self.cancel_raw_touches();
        self.cancel_gesture_arena();
        self.clear_observed_pointer_down();
        self.release_pointer_lock();
        self.cancel_pointer_gestures_inner(true);
        self.pointer.clear_non_primary_buttons_down();
        self.pointer.gesture_owners.clear();
        self.drag_files_leave();
    }

    /// Like [`Self::cancel_pointer`], returning any phased gesture owners left `Owned` after
    /// `cancel_touch_contacts(false)` (no `Ended` was synthesized because the touch contacts had
    /// already lifted or the gesture came from a trackpad).
    #[doc(hidden)] pub fn cancel_pointer_unended(&mut self) -> Option<Box<capture::GestureOwners>> {
        self.cancel_pointer_unended_with(false)
    }

    fn cancel_pointer_unended_with(&mut self, keep_hover: bool) -> Option<Box<capture::GestureOwners>> {
        // Snapshot whether a real `pointer_leave()` already arrived during capture before
        // cancellation drops `held.left` / secondary / long-press / app-drag preview state;
        // otherwise keeping stale coordinates would resurrect hover on the next frame.
        let was_left = keep_hover && (self.pointer.left() || self.pointer.app_drag.preview.pointer_left());
        self.cancel_touch_contacts(false);
        self.cancel_raw_touches();
        self.cancel_gesture_arena();
        let owners = &self.pointer.gesture_owners;
        let has_owned = matches!(owners.magnify, capture::GestureOwner::Owned(_))
            || matches!(owners.rotate, capture::GestureOwner::Owned(_))
            || matches!(owners.touch_wheel, capture::GestureOwner::Owned(_));
        let unended = has_owned.then(|| Box::new(std::mem::take(&mut self.pointer.gesture_owners)));
        self.clear_observed_pointer_down();
        self.cancel_pointer_keep_raw_touches_with(keep_hover && !was_left);
        unended
    }

    /// Cancels single-pointer / gesture capture without disturbing unrelated per-finger
    /// [`El::on_touch`](crate::El::on_touch) contacts (used by `TouchEffect::CancelPointer`).
    #[doc(hidden)] pub fn cancel_pointer_keep_raw_touches(&mut self) {
        self.cancel_pointer_keep_raw_touches_with(false);
    }

    fn cancel_pointer_keep_raw_touches_with(&mut self, keep_hover: bool) {
        self.release_pointer_lock();
        self.cancel_pointer_gestures();
        self.pointer.clear_buttons_down();
        self.pointer.gesture_owners.clear();
        if !keep_hover {
            self.pointer_leave();
        }
        self.drag_files_leave();
    }

    /// Cancels active press, drag, hold, titlebar, autoscroll, selection-handle, secondary, and
    /// tint capture without clearing `buttons_down`, `gesture_owners`, `pointer.pos`, pointer
    /// lock, or file-drag hover (used when cancelling touch contacts for a modal opening).
    #[doc(hidden)] pub fn cancel_pointer_gestures(&mut self) {
        self.cancel_pointer_gestures_inner(false);
    }

    #[doc(hidden)] pub fn cancel_pointer_gestures_inner(&mut self, keep_app_drag: bool) {
        // differs from dev: a cancelled press cannot pair with a click after refocusing.
        self.cancel_touch_hold();
        self.cancel_long_press();
        let _ = self.cancel_mouse_scroll_drag();
        self.host.titlebar.clear();
        self.pointer.autoscroll_cancel();
        let _ = self.cancel_drag_inner(false, keep_app_drag);
        self.drop_drag_out_request();
        self.release_handle_drag();
        self.edit.clear_input_click();
        self.edit.selectable.presses.clear();
        self.drop_press();
        self.pointer.clear_secondary();
        self.pointer.clear_tint();
    }

    /// Releases any active selection-handle drag (host-driven or runtime field/selectable).
    #[doc(hidden)] pub fn release_handle_drag(&mut self) {
        match &self.edit.handle_drag {
            crate::runtime::selection::touch_ui::HandleDrag::Idle => {}
            crate::runtime::selection::touch_ui::HandleDrag::Host(_) => {
                self.virtual_selection_edge_scroll_stop();
            }
            crate::runtime::selection::touch_ui::HandleDrag::Field(_)
            | crate::runtime::selection::touch_ui::HandleDrag::Selectable { .. } => {
                self.touch_handle_release();
            }
        }
    }

    /// End a held drag without a drop: its handler hears `Phase::Up` with [`Drag::cancelled`]
    /// and the release that follows does nothing. A press selecting text lets go where the
    /// selection stands, without a click. False when no drag is held.
    #[doc(hidden)] pub fn cancel_drag(&mut self) -> bool {
        self.cancel_drag_with(false)
    }

    /// [`Self::cancel_drag`] triggered by Escape: marks any queued cancelled `Phase::Up` with
    /// [`Drag::escaped`] as well as [`Drag::cancelled`].
    #[doc(hidden)] pub fn escape_drag(&mut self) -> bool {
        let was_left = self.pointer.left() || self.pointer.app_drag.preview.pointer_left();
        let cancelled = self.cancel_drag_with(true);
        if cancelled {
            if was_left || self.pointer.pos.is_some_and(|(x, y)| !self.in_viewport(x, y)) {
                self.leave_after_release(was_left);
            } else if let Some((x, y)) = self.pointer.pos {
                self.refresh_hover(x, y);
            }
        }
        cancelled
    }

    fn cancel_drag_with(&mut self, escaped: bool) -> bool {
        self.cancel_drag_inner(escaped, false)
    }

    #[doc(hidden)] pub fn cancel_drag_inner(&mut self, escaped: bool, keep_app_drag: bool) -> bool {
        if !(keep_app_drag && self.owns_active_app_drag()) && self.cancel_app_drag_with(escaped) {
            return true;
        }
        if self.cancel_edge_drag_with(escaped) { return true; }
        if self.cancel_long_press_drag_with(escaped) { return true; }
        if self.cancel_mouse_scroll_drag().is_some() { return true; }
        if self.edit.text_drag.cancel() {
            self.finish_cancelled_text_drag();
            return true;
        }
        if self.cancel_drag_at_with(self.pointer.pos, escaped) { return true; }
        if !self.edit.selectable.phase.dragging() || self.edit.input_click.captured() { return false; }
        self.drop_press();
        true
    }

    /// Clears input/selection click state and releases any held press after `TextDragState`
    /// cancels outside `release`, so a later button release cannot fire an ancestor `on_press`.
    #[inline]
    #[doc(hidden)] pub fn finish_cancelled_text_drag(&mut self) {
        self.edit.input_click.clear();
        self.edit.selectable.presses.clear();
        self.drop_press();
    }

    /// Lets go of the held press without a click: a cancel, a drag-out taking the pointer, a
    /// modal opening. Every press that ends this way, and every release, ends the selection
    /// drag it was making, and with it the list's edge scroll. Returns the press.
    #[doc(hidden)] pub fn drop_press(&mut self) -> Option<Box<capture::Held>> {
        self.select_step(selectable::phase::Event::Release);
        if self.pointer.file_drag_pos().is_none() {
            self.stop_drag_edge_scroll();
        }
        self.pointer.long_press.disarm_mouse();
        self.pointer.end_press_repeat();
        let held = self.pointer.press.drop_held();
        if held.is_some() {
            self.pointer.hover_dirty = true;
        }
        self.sync_pressing_observer(false);
        held
    }

    /// [`Self::cancel_drag`], its last report at `point`, or where the press began.
    #[doc(hidden)] pub fn cancel_drag_at(&mut self, point: Option<(f32, f32)>) -> bool {
        self.cancel_drag_at_with(point, false)
    }

    fn cancel_drag_at_with(&mut self, point: Option<(f32, f32)>, escaped: bool) -> bool {
        if self.edit.input_click.captured() { return false; }
        let Some(held) = self.pointer.press.held() else { return false };
        let Some(fallback) = held.drag_handler.clone() else { return false };
        let live = self.node_index(&held.path).filter(|&i| self.drags_with(i, held.button));
        let handler = live.and_then(|i| self.tree.node(i).handlers.on_drag.clone()).unwrap_or(fallback);
        let node_path = live.map_or_else(|| types::NodePath::from(held.path.as_str()), |i| self.tree.node(i).path.clone());
        let at = held.at;
        let (x, y) = point.unwrap_or(at);
        let (dx, dy) = (x - at.0, y - at.1);
        let [lx, ly] = match live {
            Some(i) if self.tree.built || self.tree.built_id_at(i) == Some(self.tree.node(i).id) => self.to_local(i, x, y),
            _ => [held.drag.start_x + dx, held.drag.start_y + dy],
        };
        let screen = self.screen_at(x, y);
        let Some(held) = self.drop_press() else { return false };
        if held.button == crate::PointerButton::Secondary { self.pointer.clear_secondary(); }
        let time = self.sample_drag_time(&held.vel);
        let d = Drag { phase: Phase::Up, x: lx, y: ly, dx, dy, cancelled: true, escaped, window: [x, y], screen, velocity: [0.0; 2], time, frame_id: self.frame.active_frame_id(), telemetry: self.pointer.drag_telemetry(held.drag.telemetry), ..held.drag };
        self.pointer.push_drag_gone(held.path, handler);
        self.frame.queue.push_press(Action::Drag(node_path, d, held.button), held.activation);
        self.pointer.end_press_repeat();
        true
    }

    /// Before `apply` mutates `self.scene` and replaces `self.tree.nodes`: if the held press's or
    /// active `on_long_press_drag`'s path left `nodes` only because a sibling shifted an unkeyed
    /// ancestor's index, returns its unique new path so the gesture follows the element across
    /// the commit.
    #[doc(hidden)] pub fn rebound_press_path(&self, old: &types::OldTreeView<'_>) -> Option<String> {
        let (old_path, long_press_drag, is_drag, button) = if let Some(held) = self.pointer.press.held() {
            (held.path.as_str(), false, held.drag_handler.is_some(), held.button)
        } else {
            (self.pointer.long_press.active_drag_path()?, true, false, crate::PointerButton::Primary)
        };
        if self.tree.find_present_slot(|n| n.path == old_path).is_some() { return None; }
        let matches = |n: &Node| {
            selectable::same_keyed_path(old_path, &n.path)
                && if long_press_drag {
                    n.handlers.long_press.as_deref().is_some_and(|s| s.on_drag.is_some())
                } else {
                    !is_drag || (n.handlers.on_drag.is_some() && !self.drags_out(n)
                        && (button == crate::PointerButton::Primary
                            || n.handlers.gestures.as_ref().is_some_and(|g| g.buttons & button.bit() != 0)))
                }
        };
        let mut found = self.tree.walk_present_nodes().filter(|(_, n)| matches(n));
        let (next_slot, next) = found.next()?;
        if found.next().is_some() { return None; }
        // Do not steal another element that was already live at `next.path` before this commit.
        let already_live = old
            .old_slot_by_id(next.id, Some(next_slot))
            .is_some_and(|oi| old.old_is_present(oi) && !matches!(self.scene_phase_at(next_slot, next.id), Some(PresencePhase::Exiting { .. })));
        (!already_live).then(|| next.path.to_string())
    }

    /// Whether `path` belongs to a row that is still present in a live, interactive virtual list
    /// (`El::virtual_rows` / `El::virtualize`) and only left `self.tree.nodes` because its row
    /// scrolled outside the mounted window.
    ///
    /// Returns `false` if the row was deleted from the list's keys, if the row is mounted (so a
    /// removed descendant or dropped `on_drag` handler truly ended the drag), or if the virtual
    /// list container itself left the tree, started exiting, or became inert / modal-blocked.
    #[doc(hidden)] pub fn virtual_drag_alive(&self, path: &str) -> bool {
        for (vpath, v) in &self.commit.virtuals {
            let Some(rest) = path.strip_prefix(vpath.as_str()).and_then(|r| r.strip_prefix('/')) else {
                continue;
            };
            if rest.is_empty() {
                continue;
            }
            let Some(vi) = self.live_index(vpath) else {
                continue;
            };
            if !self.allowed(vi) || self.node_disabled(vi) {
                continue;
            }
            if let Some(row_idx) = matching_virtual_row_index(v, rest)
                && !v.is_mounted(row_idx)
            {
                return true;
            }
        }
        false
    }

    /// After a commit: a held drag whose element left the tree, started exiting, turned inert
    /// or stopped dragging ends with a cancelled `Phase::Up` (unless it lives inside an unmounted
    /// virtual row that is still present in a live virtual list); one that stayed live refreshes
    /// its fallback handler from the new view.
    #[doc(hidden)] pub fn sync_held_drag(&mut self, app: &dyn ViewDriver) {
        self.sync_held_raw_touches();
        self.sync_held_edge_drag();
        self.sync_long_press();
        self.sync_held_gesture_arena(app);
        self.sync_pressing_observer(true);
        let Some((path, button, has_drag)) = self.pointer.press.held()
            .map(|h| (h.path.clone(), h.button, h.drag_handler.is_some()))
        else { return };
        if !has_drag {
            if self.node_index(&path).is_some_and(|i| !self.allowed(i) || self.node_press_disabled(i)) {
                self.drop_press();
            }
            return;
        }
        if let Some(i) = self.node_index(&path)
            && self.allowed(i)
            && !self.node_disabled(i)
            && self.drags_with(i, button)
        {
            let fresh = self.tree.node(i).handlers.on_drag.clone();
            if let Some(held) = self.pointer.press.held_mut() {
                held.drag_handler = fresh;
            }
            return;
        }
        if self.virtual_drag_alive(&path) {
            return;
        }
        self.cancel_drag();
    }

    /// The button is up, so the held press can no longer start a drag-out; it stays a press.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn disarm_drag_out(&mut self) {
        self.pointer.disarm_drag_out();
    }

    /// The held press crossed the drag threshold on a `drag_out` element: ask the host for an
    /// OS drag and hand it the pointer, so nothing stays pressed or hovered after the drop.
    /// False when the element offers nothing this time and the press stays a press.
    #[doc(hidden)] pub fn start_drag_out(&mut self, app: &dyn ViewDriver, path: String) -> bool {
        let Some(held) = self.pointer.press.held_mut() else { return false };
        held.drag_out = None;
        let (press, activation) = (held.at, held.activation);
        let Some(i) = self.live_index(&path).filter(|&i| self.allowed(i) && !self.node_disabled(i)) else { return false };
        let Some(f) = self.tree.node(i).handlers.drag_out.clone() else { return false };
        let Some(item) = f(app.states_ref()).filter(|item| !item.is_empty()) else { return false };
        let n = self.tree.node(i);
        let node_path = n.path.clone();
        let r = self.offset_xywh_for_presented(i, self.paint.drawn.get(i).copied().unwrap_or_else(|| self.target_rect_in_window(i)));
        let clip = self.presented_clip_for(i, self.screen_clip_of_parent(n.parent()).map(|v| v / self.env.scale), false);
        let (x0, y0) = (r[0].max(clip[0]), r[1].max(clip[1]));
        let rect = [x0, y0, ((r[0] + r[2]).min(clip[2]) - x0).max(0.0), ((r[1] + r[3]).min(clip[3]) - y0).max(0.0)];
        log_event!(self, "drag-out {path}");
        self.drop_drag_out_request();
        self.frame.queue.push_press(Action::DragStart(node_path), activation);
        self.pointer.drag_out_request = Some(crate::drag_out::DragOutStart { path, item, rect, bounds: r, press });
        self.drop_press();
        self.pointer_leave();
        true
    }

    /// Whether a primary-button pointer press currently held by this runtime is owned by an
    /// `on_drag` handler (eligible for [`crate::Tx::start_drag_out`]).
    #[inline]
    #[doc(hidden)] pub fn has_held_primary_drag(&self) -> bool {
        !self.edit.input_click.captured()
            && self.pointer.press.held().is_some_and(|h| {
                h.button == crate::PointerButton::Primary && h.drag_handler.is_some()
            })
    }

    /// Starts an OS `drag_out` session carrying `item` from the currently held primary `on_drag`
    /// press (from [`crate::Tx::start_drag_out`]), ending the `on_drag` gesture with a cancelled
    /// `Phase::Up`. Returns `false` without disturbing the press when `item` is empty, OS drags
    /// are unsupported, or no primary `on_drag` press is held.
    #[doc(hidden)] pub fn start_drag_out_from_held_drag(&mut self, item: crate::DragItem) -> bool {
        if !self.pointer.os_drag || item.is_empty() || self.edit.input_click.captured() {
            return false;
        }
        let (path, press, activation) = {
            let Some(held) = self.pointer.press.held() else { return false };
            if held.button != crate::PointerButton::Primary || held.drag_handler.is_none() {
                return false;
            }
            (held.path.clone(), held.at, held.activation)
        };
        let at = self.pointer.pos.unwrap_or(press);
        let live = self.live_index(&path);
        let (node_path, rect, bounds, on_start, on_end) = match live {
            Some(i) => {
                let n = self.tree.node(i);
                let r = self.offset_xywh_for_presented(
                    i,
                    self.paint.drawn.get(i).copied().unwrap_or_else(|| self.target_rect_in_window(i)),
                );
                let clip = self.presented_clip_for(
                    i,
                    self.screen_clip_of_parent(n.parent()).map(|v| v / self.env.scale),
                    false,
                );
                let (x0, y0) = (r[0].max(clip[0]), r[1].max(clip[1]));
                let rect = [
                    x0,
                    y0,
                    ((r[0] + r[2]).min(clip[2]) - x0).max(0.0),
                    ((r[1] + r[3]).min(clip[3]) - y0).max(0.0),
                ];
                (
                    n.path.clone(),
                    rect,
                    r,
                    n.handlers.on_drag_start.clone(),
                    n.handlers.on_drag_end.clone(),
                )
            }
            None => (
                types::NodePath::from(path.as_str()),
                [at.0, at.1, 0.0, 0.0],
                [at.0, at.1, 0.0, 0.0],
                None,
                None,
            ),
        };
        if !self.cancel_drag_at_with(self.pointer.pos, false) {
            return false;
        }
        self.pointer.note_button_up(crate::PointerButton::Primary);
        self.pointer_leave();
        self.pointer.app_drag.push_handoff_fallbacks(&path, on_start, on_end);
        log_event!(self, "drag-out {path}");
        self.drop_drag_out_request();
        self.frame.queue.push_press(Action::DragStart(node_path), activation);
        self.pointer.drag_out_request = Some(crate::drag_out::DragOutStart {
            path,
            item,
            rect,
            bounds,
            press,
        });
        true
    }

    /// A request no host took (headless tools, a cancelled press) ends as `Cancelled`, queued
    /// behind its start, so `on_drag_start` is always followed by `on_drag_end`.
    #[doc(hidden)] pub fn drop_drag_out_request(&mut self) {
        if let Some(start) = self.pointer.drag_out_request.take() {
            self.frame.queue.push(Action::DragEnd(start.path.into(), crate::DragOutcome::Cancelled));
        }
    }

    /// Starts a press-only `capture::Held` on an `El::aria_disabled` node that opted into
    /// `El::aria_disabled_pressable(true)`: skips links, window drag/resize, textboxes, pointer
    /// lock, double-press, drag/drag-out/app-drag, and mouse long-press while preserving press
    /// focus, `press_on_down`, click/touch slop, and scroll cancellation.
    #[doc(hidden)] pub fn begin_aria_disabled_press(
        &mut self,
        ti: usize,
        x: f32,
        y: f32,
        prev_pos: Option<(f32, f32)>,
        touch: bool,
        activation: Option<crate::PressActivation>,
    ) -> bool {
        self.host.titlebar.other_press();
        let now = self.input_clock();
        let path = self.tree.node(ti).path.clone();
        let clicks = self.pointer.press_click(
            &path,
            crate::PointerButton::Primary,
            now,
            (x, y),
            self.double_click_interval,
            touch,
        );
        if !touch {
            self.apply_press_focus(ti, x, y, false);
        }
        let n = self.tree.node(ti);
        let d = self.down_drag(ti, x, y, clicks, touch);
        let on_down = !touch && n.handlers.press_on_down && n.handlers.on_press.is_some();
        let click_slop = n.handlers.click_slop.filter(|_| !touch);
        let on_down_point = on_down.then(|| self.pointer_event(ti, x, y).with_touch(false));
        let mut held = capture::Held::new(path.to_string(), d, crate::PointerButton::Primary, (x, y), now, false, None)
            .pressed_on_down(on_down)
            .activation(activation)
            .velocity(self.start_drag_velocity(touch));
        held.click_slop = click_slop;
        held.touch = touch;
        self.pointer.hold_press(held);
        self.begin_pressing_observer();
        if let Some(point) = on_down_point {
            self.frame.queue.push_press(
                Action::Press(path.to_string(), crate::PointerButton::Primary, false, Some(point), clicks),
                activation,
            );
        }
        if !touch && prev_pos.is_some_and(|p| p != (x, y)) {
            self.refresh_hover(x, y);
        }
        true
    }

    /// A release outside the window, or after the pointer left during the press, ends the hover.
    #[doc(hidden)] pub fn leave_after_release(&mut self, left: bool) {
        if self.pointer_captured() { return; }
        if left || self.pointer.pos.is_some_and(|(x, y)| !self.in_viewport(x, y)) {
            self.pointer_leave();
        }
    }
}

/// Matches the virtual row key prefix of `rest` (the path suffix after `vpath/`), checking the
/// full suffix first and walking back across `/` boundaries so row keys containing `/` still
/// resolve without allocating.
fn matching_virtual_row_index(v: &crate::el::virtual_list::VirtualList, rest: &str) -> Option<usize> {
    if let Some(i) = v.index_of(rest) {
        return Some(i);
    }
    let mut end = rest.len();
    while let Some(slash) = rest[..end].rfind('/') {
        if let Some(i) = v.index_of(&rest[..slash]) {
            return Some(i);
        }
        end = slash;
    }
    None
}
