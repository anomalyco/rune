//! Press and release entry: pointer down and up, press focus and the deferred release.

use super::*;

impl RuntimeCore {
    /// The press `Drag` of element `i`: its local point, box, scroll offsets and screen point at
    /// window (x, y), with `clicks` presses so far.
    pub(in crate::runtime) fn down_drag(&self, i: usize, x: f32, y: f32, clicks: u32, touch: bool) -> Drag {
        let n = &self.tree.nodes[i];
        let r = n.target;
        let [lx, ly] = self.to_local(i, x, y);
        Drag {
            phase: Phase::Down,
            x: lx,
            y: ly,
            w: r[2] - r[0],
            h: r[3] - r[1],
            start_x: lx,
            start_y: ly,
            dx: 0.0,
            dy: 0.0,
            data: 0.0,
            data_xy: [0.0; 2],
            data_rect: [0.0; 4],
            clicks,
            cancelled: false,
            escaped: false,
            rtl: n.flow() == crate::el::Flow::Rtl,
            touch,
            window: [x, y],
            screen: self.screen_at(x, y),
            edge: None,
            press_mods: self.kbd.held_mods,
            velocity: [0.0; 2],
            time: self.event_time_for(touch),
            telemetry: self.pointer.current_telemetry_with_touch(touch),
        }
    }

    /// Classifies a mouse button-down that starts a gesture, using the window's focus state
    /// and any platform verdict scoped by the host (`WM_MOUSEACTIVATE` / `acceptsFirstMouse:`).
    pub(in crate::runtime) fn classify_mouse_press(&mut self) -> crate::PressActivation {
        if self.host.nonactivating_overlay {
            return crate::PressActivation::Ordinary;
        }
        self.host.press_activation.on_mouse_press(crate::input::press_activation::current())
    }

    pub(crate) fn pointer_down(&mut self, app: &mut dyn AppDriver, x: f32, y: f32) {
        let _ = self.press_down(app, x, y, false);
    }

    /// Queues the focus or blur change caused by a primary press on non-textbox node `ti` at
    /// `(x, y)`. Mouse presses run this on down; touch presses defer it until tap-up so panning
    /// a scroll view keeps any focused field and soft keyboard open.
    pub(in crate::runtime) fn apply_press_focus(&mut self, ti: usize, x: f32, y: f32, on_link: bool) {
        let n = &self.tree.nodes[ti];
        // Clicking a link leaves focus where it is (a composer keeps typing). Selectable text
        // off its links isn't a control: the press blurs, as a click on plain content does.
        // Inside a control that owns its keyboard (`El::on_key`), a click on any part of it
        // focuses it, as a click on a table view's row focuses the table.
        // So does a click on plain content in a focusable scroll region, as a web page focuses a
        // `tabIndex` scroller (a `ScrollView`) clicked where nothing inside takes focus; and a
        // press on a layer that hands focus below it (`El::press_focuses_below`) focuses the one
        // under the pointer.
        // A control that keeps the field's focus on a press (`preserve_focus_on_press`) doesn't
        // take focus on click, and a click on its unfocusable descendants doesn't focus an
        // `on_key` or scroll ancestor either (explicitly focusable descendants still take focus).
        // A control suppressed by `El::keyboard_focus_only` (or `Cx::keyboard_focus_only` without
        // `El::focus_on_press`) does not take focus on click either; for focus it falls through
        // like a press on plain content (focusing a qualifying ancestor or blurring).
        if n.focus.below && !on_link {
            match self.scroll_region_below(ti, x, y) {
                Some(r) => self.frame.queue.push(Action::FocusControl(self.tree.nodes[r].path.to_string())),
                None if self.kbd.focus.path().is_some() => self.frame.queue.push(Action::Blur),
                None => {}
            }
        }
        let (preserve_focus, keeps) = (self.press_keeps_focus(ti), self.press_keeps_selection(ti));
        let takes_focus = self.allows_press_focus(n)
            && ((n.focus.enabled && !n.focus.preserve_on_press.focus) || (self.takes_focus(n) && !preserve_focus))
            && !focus::ancestor_disabled(&self.tree.nodes, ti);
        let keyed = (!takes_focus && !self.is_selectable(ti) && !preserve_focus).then(|| std::iter::successors(n.parent(), |&p| self.tree.nodes[p].parent())
            .take_while(|&p| self.allowed(p))
            .find(|&p| (self.tree.nodes[p].focus.key.is_some() || self.focuses_on_click(p)) && self.can_focus(p) && self.allows_press_focus(&self.tree.nodes[p]))).flatten();
        let in_textbox = std::iter::successors(n.parent(), |&p| self.tree.nodes[p].parent()).any(|p| self.textbox_input(p).is_some());
        let below = n.focus.below;
        let caret_host = (!below && !on_link && !keeps && !preserve_focus)
            .then(|| self.selectable_at(x, y).and_then(|s| self.caret_browsing_host_of(s)))
            .flatten()
            .filter(|&h| self.can_focus(h) && self.allows_press_focus(&self.tree.nodes[h]));
        if !below && !on_link && !keeps && takes_focus && !self.is_selectable(ti) {
            self.frame.queue.push(Action::FocusControl(n.path.to_string()));
        } else if let Some(host) = caret_host {
            self.frame.queue.push(Action::FocusControl(self.tree.nodes[host].path.to_string()));
        } else if !below && !on_link && !keeps && let Some(p) = keyed {
            self.frame.queue.push(Action::FocusControl(self.tree.nodes[p].path.to_string()));
        } else if !below && !on_link && !in_textbox && !preserve_focus {
            // Tab goes on from here, as from a browser's click on plain content.
            if self.commit.defaults.web_focus { self.kbd.focus.step(focus_machine::FocusEvent::StartAt(n.path.to_string())); }
            if self.kbd.focus.path().is_some() { self.frame.queue.push(Action::Blur); }
        }
    }

    /// A primary press at (x, y); `touch`: a finger's, which never runs `on_press` on the way
    /// down (`El::press_on_down` is a mouse's) and defers focus, blur and selection until the
    /// finger lifts as a tap. Returns whether the press reached content (not swallowed by a modal,
    /// autoscroll, another held button, or a resize edge).
    pub(in crate::runtime) fn press_down(&mut self, app: &mut dyn AppDriver, x: f32, y: f32, touch: bool) -> bool {
        self.kbd.access_keys.disarm_alt_tap();
        self.cancel_pending_keymap();
        if !touch && !self.pointer.is_touch_input() {
            self.sync_primary_pointer(cx::PrimaryPointer::Hover);
        }
        if !touch && self.record_raw_pointer_button(crate::PointerButton::Primary, true) {
            return false;
        }
        self.sync_pointer_lock();
        let (x, y) = self.locked_point(x, y);
        if !touch { self.interrupt_scroll_coast(None); }
        let starts_gesture = !self.pointer.any_button_down() && !self.pointer.captured();
        self.pointer.note_button_down(crate::PointerButton::Primary);
        // A press ends a middle-click autoscroll, and does nothing else.
        if self.pointer.autoscroll_press(crate::PointerButton::Primary) {
            if !touch { self.queue_press_finish_ime(); }
            self.pointer.clear_press_clicks();
            self.pointer.pos = Some((x, y));
            return false;
        }
        if self.pointer.press.held().is_some_and(|h| h.button != crate::PointerButton::Primary) {
            if !touch { self.queue_press_finish_ime(); }
            self.pointer.clear_press_clicks();
            self.pointer.pos = Some((x, y));
            return false;
        }
        let activation = (!touch).then(|| self.classify_mouse_press());
        // A second primary press while one is already held (for example mouse and touch sharing
        // one pointer on a layer-shell overlay, or a lost release) ends the held drag or press
        // cleanly before targeting the new one.
        self.cancel_edge_drag();
        self.cancel_long_press();
        if self.pointer.press.is_held() || self.edit.selectable.phase.drag_active() {
            if self.edit.input_click.captured() {
                self.edit.clear_input_click();
            }
            if !self.cancel_drag() {
                self.drop_press();
            }
            self.pointer.end_press_repeat();
            self.pointer.clear_press_clicks();
        }
        let _ = self.cancel_app_drag_with(false);
        self.drop_drag_out_request();
        // A host that didn't act on the last press's request mustn't get it with this one.
        self.host.titlebar.action = None;
        let prev_pos = self.pointer.pos;
        self.pointer.pos = Some((x, y));
        self.pointer.telemetry.last_metrics = self.pointer.telemetry.active.and_then(|t| t.metrics);
        self.sync_presented_scroll_chrome_for_input();
        let modified_target = self.modified_press_target(x, y);
        let target = self.primary_target(x, y).filter(|&ti| {
            !(modified_target.is_none()
                && crate::edit::held(self.kbd.held_mods, self.kbd.key_platform) != 0
                && self.top_hit(x, y).is_some_and(|top| !self.node_holds(ti, top)))
        });
        if !touch {
            let defer_ime_to_input_down = modified_target.is_none()
                && !self.edit.app_ime_composing()
                && self.modal_blocking_point(x, y).is_none()
                && target.is_some_and(|ti| {
                    !self.bare_drag_region(ti)
                        && self.bare_resize_edge(ti).is_none()
                        && self.textbox_input(ti).is_some_and(|ji| {
                            !self.node_disabled(ji)
                                && self.kbd.focus.path() == Some(self.tree.nodes[ji].path.as_str())
                        })
                });
            if defer_ime_to_input_down {
                self.note_press_dead_key_reset();
            } else {
                self.queue_press_finish_ime();
            }
        }
        if starts_gesture { self.queue_any_press(crate::PointerButton::Primary, x, y, touch, activation); }
        // A press is the hand's: hover follows the pointer through moving layout.
        self.release_hover_hold();
        self.kbd.focus.step(focus_machine::FocusEvent::Pointed);
        self.dismiss_help();
        // A press cancels the waits to report an enter; the next move after it starts them again.
        self.pointer.press_hover_delays();
        self.pointer.hover_paused = true;
        if !touch && (modified_target.is_some() || target.and_then(|t| self.textbox_input(t)).is_none()) {
            self.edit.clear_input_click();
        }
        if let Some(i) = self.modal_blocking_point(x, y) {
            if !touch { self.cancel_gesture_arena(); }
            self.pointer.clear_press_clicks();
            self.host.titlebar.other_press();
            if self.tree.nodes[i].handlers.modal.as_ref().is_some_and(|m| m.outside && m.dismiss.is_some()) {
                self.frame.queue.push_press(Action::Dismiss(self.tree.nodes[i].path.to_string()), activation);
            }
            return false;
        }
        if modified_target.is_none() && target.is_none() && self.point_in_any_modal(x, y) {
            if !touch { self.cancel_gesture_arena(); }
            self.pointer.clear_press_clicks();
            self.host.titlebar.other_press();
            return false;
        }
        if let Some(mi) = modified_target {
            self.pointer.press.take_first();
            self.host.titlebar.other_press();
            let now = self.now_clock();
            let path = self.tree.nodes[mi].path.clone();
            let clicks = self.pointer.press_click(&path, crate::PointerButton::Primary, now, (x, y), self.double_click_interval, touch);
            let d = self.down_drag(mi, x, y, clicks, touch);
            let click_slop = self.tree.nodes[mi].handlers.click_slop.filter(|_| !touch);
            let mut held = capture::Held::new(
                path.to_string(),
                d,
                crate::PointerButton::Primary,
                (x, y),
                now,
                false,
                None,
            )
            .modified_press(Some(self.kbd.held_mods))
            .activation(activation)
            .velocity(self.start_drag_velocity(touch));
            held.click_slop = click_slop;
            held.touch = touch;
            self.pointer.hold_press(held);
            if !touch && prev_pos.is_some_and(|p| p != (x, y)) {
                self.refresh_hover(x, y);
            }
            return true;
        }
        if !touch && !target.is_some_and(|ti| self.bare_resize_edge(ti).is_some()) {
            let now = self.input_clock();
            if self.arena_pointer_down(
                app,
                crate::runtime::input::arena::MOUSE_CONTACT_ID,
                (x, y),
                now,
                false,
                activation,
            ) {
                return true;
            }
        }
        self.playground_pointer_down(app, x);
        if !touch {
            self.press_selection_for(target, x, y, false);
            // Inside a draggable row, dragging drags the row; clicks still select words and lines.
            if target.is_some_and(|t| !self.node_disabled(t) && (self.tree.nodes[t].handlers.on_drag.is_some() || self.tree.nodes[t].handlers.drag_out.is_some() || self.tree.nodes[t].handlers.app_drag.is_some())) {
                self.select_step(selectable::phase::Event::Release);
            }
        }
        let Some(ti) = target else {
            self.pointer.clear_press_clicks();
            let now = self.input_clock();
            self.host.titlebar.press_empty(now, x, y, self.double_click_interval, touch);
            if !touch && self.kbd.focus.path().is_some() && !self.armed_marker_in_focused_caret_host() {
                self.frame.queue.push(Action::Blur);
            }
            return true;
        };
        // Any press breaks a pending pair unless it's the second press of it.
        let pending = self.pointer.press.take_first();
        if self.node_disabled(ti) {
            self.pointer.clear_press_clicks();
            self.host.titlebar.other_press();
            if let Some(ji) = self.textbox_input(ti) {
                let now = self.now_clock();
                if touch { self.input_touch_down(ji, (x, y), now, false, None); }
                else {
                    self.input_down(ji, (x, y), now, false, None, ji == ti, activation);
                    if prev_pos.is_some_and(|p| p != (x, y)) { self.refresh_hover(x, y); }
                }
            } else if !touch {
                self.apply_press_focus(ti, x, y, false);
                if prev_pos.is_some_and(|p| p != (x, y)) { self.refresh_hover(x, y); }
            }
            return true;
        }
        let link = self.link_at(ti, x, y).filter(|_| !self.edit.selectable.phase.dragging());
        let on_link = link.is_some();
        if self.bare_drag_region(ti) {
            self.pointer.clear_press_clicks();
            let now = self.input_clock();
            let defer = !touch && self.host.titlebar.defer_mouse_drag();
            let double_click = self.tree.nodes[ti].window_drag() == crate::el::WindowDrag::Drag;
            self.host.titlebar.press_region(now, x, y, self.double_click_interval, defer, touch, double_click);
            if !touch && self.kbd.focus.path().is_some() && !self.press_keeps_focus(ti) {
                self.frame.queue.push(Action::Blur);
            }
            return true;
        }
        if let Some(edge) = self.bare_resize_edge(ti) {
            self.pointer.clear_press_clicks();
            self.host.titlebar.press_resize(edge);
            return false;
        }
        self.host.titlebar.other_press();
        let now = self.now_clock();
        let n = &self.tree.nodes[ti];
        let clicks = self.pointer.press_click(&n.path, crate::PointerButton::Primary, now, (x, y), self.double_click_interval, touch);
        let second = n.handlers.on_double_press.is_some() && pending.is_some_and(|first| {
            first.path == n.path
                && first.touch == touch
                && press_run::follows(first.at, first.point, now, (x, y), self.double_click_interval, touch)
        });
        if let Some(ji) = self.textbox_input(ti) {
            if touch {
                self.input_touch_down(ji, (x, y), now, second, link.filter(|_| ji == ti));
            } else {
                self.input_down(ji, (x, y), now, second, link.filter(|_| ji == ti), ji == ti, activation);
                if prev_pos.is_some_and(|p| p != (x, y)) {
                    self.refresh_hover(x, y);
                }
                self.arm_mouse_long_press((x, y), now, activation);
            }
            return true;
        }
        self.try_capture_pointer_lock(ti, x, y, touch);
        if !touch {
            self.apply_press_focus(ti, x, y, on_link);
        }
        let n = &self.tree.nodes[ti];
        let d = self.down_drag(ti, x, y, clicks, touch);
        let path = n.path.clone();
        let threshold = n.handlers.drag_threshold.unwrap_or(crate::drag_out::DRAG_THRESHOLD);
        let drag_out = self.drags_out(n).then_some(threshold);
        let app_drag_threshold = n.handlers.app_drag.as_ref().is_some_and(|s| s.payload.is_some()).then_some(threshold);
        let drag_handler = (drag_out.is_none() && app_drag_threshold.is_none()).then(|| n.handlers.on_drag.clone()).flatten();
        if drag_handler.is_some() {
            self.frame.queue.push_press(Action::Drag(path.to_string(), d, crate::PointerButton::Primary), activation);
        }
        let on_down = !touch && n.handlers.press_on_down && n.handlers.on_press.is_some();
        if on_down {
            let point = self.pointer_event(ti, x, y).with_touch(false);
            self.frame.queue.push_press(Action::Press(path.to_string(), crate::PointerButton::Primary, false, Some(point), clicks), activation);
        }
        let click_slop = n.handlers.click_slop.filter(|_| !touch);
        let mut held = capture::Held::new(path.to_string(), d, crate::PointerButton::Primary, (x, y), now, second, drag_out).on_link(link).pressed_on_down(on_down).drag_handler(drag_handler).activation(activation).velocity(self.start_drag_velocity(touch));
        held.click_slop = click_slop;
        held.touch = touch;
        self.pointer.hold_press(held);
        self.begin_pressing_observer();
        if !touch && prev_pos.is_some_and(|p| p != (x, y)) {
            self.refresh_hover(x, y);
        }
        if let Some(threshold) = app_drag_threshold {
            self.arm_app_drag(path.to_string(), (x, y), threshold);
        }
        if !touch {
            self.arm_mouse_long_press((x, y), now, activation);
        }
        true
    }

    pub(crate) fn pointer_up(&mut self, app: &dyn ViewDriver, x: f32, y: f32) {
        if !self.pointer.is_touch_input() {
            self.sync_primary_pointer(cx::PrimaryPointer::Hover);
        }
        if self.record_raw_pointer_button(crate::PointerButton::Primary, false) {
            return;
        }
        let (x, y) = self.locked_point(x, y);
        self.pointer.note_button_up(crate::PointerButton::Primary);
        if !self.pointer.is_touch_input() && self.pointer.gesture_arena.has_mouse_contact() {
            let left = self.pointer.left();
            let now = self.input_clock();
            if self.arena_pointer_up(
                app,
                crate::runtime::input::arena::MOUSE_CONTACT_ID,
                (x, y),
                now,
                false,
                false,
            ) {
                self.pointer.pos = Some((x, y));
                if self.in_viewport(x, y) {
                    self.pointer.set_left(false);
                }
                if !left {
                    self.refresh_hover(x, y);
                }
                self.leave_after_release(left);
                return;
            }
        }
        self.pointer.long_press.disarm_mouse();
        if self.pointer.autoscroll_release(crate::PointerButton::Primary) { self.pointer.pos = Some((x, y)); return; }
        #[cfg(target_os = "linux")]
        self.primary_released();
        self.host.titlebar.release_primary();
        if self.finish_app_drag_on_up(x, y) {
            self.pointer.pos = Some((x, y));
            if self.in_viewport(x, y) {
                self.pointer.set_left(false);
            }
            self.leave_after_release(false);
            return;
        }
        if let Some(left) = self.finish_long_press_drag_on_up(x, y) {
            self.pointer.pos = Some((x, y));
            self.pointer.telemetry.last_metrics = self.pointer.telemetry.active.and_then(|t| t.metrics);
            if self.in_viewport(x, y) {
                self.pointer.set_left(false);
            }
            if !left && !self.pointer.is_touch_input() {
                self.refresh_hover(x, y);
            }
            self.leave_after_release(left);
            return;
        }
        if self.pointer.press.held().is_some_and(|h| h.button != crate::PointerButton::Primary) {
            self.pointer.pos = Some((x, y));
            return;
        }
        self.release_capture(app, x, y);
    }

    /// The platform lost the release of a held press, so nothing was dropped: a held drag ends
    /// cancelled at (x, y), and any other press is released there.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) fn pointer_release_lost(&mut self, app: &dyn ViewDriver, x: f32, y: f32) {
        self.pointer.note_button_up(crate::PointerButton::Primary);
        if self.pointer.gesture_arena.has_mouse_contact() {
            let now = self.input_clock();
            if self.arena_pointer_up(
                app,
                crate::runtime::input::arena::MOUSE_CONTACT_ID,
                (x, y),
                now,
                false,
                true,
            ) {
                self.pointer.pos = Some((x, y));
                self.leave_after_release(false);
                return;
            }
        }
        self.pointer.long_press.disarm_mouse();
        if self.cancel_app_drag_with(false) || self.cancel_long_press_drag_with(false) {
            self.pointer.pos = Some((x, y));
            self.leave_after_release(false);
            return;
        }
        let held = self.pointer.press.held().filter(|h| h.button == crate::PointerButton::Primary)
            .map(|h| (h.left, h.moved || !h.within_slop((x, y))));
        if let Some((left, moved)) = held && self.cancel_drag_at(Some((x, y))) {
            // As a normal release: a press that dragged ends the run of clicks.
            if moved { self.pointer.clear_press_clicks(); }
            self.move_pointer(app, x, y, false, true);
            self.leave_after_release(left);
        } else {
            self.pointer_up(app, x, y);
        }
    }

    /// What input has queued for handlers, emptied: each drag event, `None` for a press.
    #[cfg(all(test, target_os = "macos"))]
    pub(crate) fn take_queued_pointer(&mut self) -> Vec<Option<Drag>> {
        self.pointer.clear_drag_gone();
        let heard = self.frame.queue.iter().filter_map(|action| match action {
            Action::Drag(_, drag, _) => Some(Some(*drag)),
            Action::Press(..) => Some(None),
            _ => None,
        }).collect();
        self.frame.queue.retain(|_| false);
        heard
    }

    #[cfg(all(test, target_os = "macos"))]
    #[inline]
    pub(crate) fn end_click_run(&mut self) {
        self.pointer.end_click_run();
    }

    pub(in crate::runtime) fn release_capture(&mut self, app: &dyn ViewDriver, x: f32, y: f32) {
        // Hosts release at the last position they saw, which a leave doesn't move.
        let left = self.pointer.press.held().is_some_and(|h| h.left);
        let _ = self.release(app, x, y);
        self.leave_after_release(left);
    }

    /// Releases the held press at (x, y), returning whether the press travelled past its click slop (`El::click_slop`, else `CLICK_SLOP`) for mouse/pen or `TOUCH_SLOP` for touch.
    pub(in crate::runtime) fn release(&mut self, app: &dyn ViewDriver, x: f32, y: f32) -> bool {
        self.release_inner(app, x, y, true)
    }

    /// Like [`Self::release`], deferring the post-release hover refresh to a caller (such as
    /// `secondary_up`) that clears additional capture state before syncing hover once.
    pub(in crate::runtime) fn release_without_hover_sync(&mut self, app: &dyn ViewDriver, x: f32, y: f32) -> bool {
        self.release_inner(app, x, y, false)
    }

    fn release_inner(&mut self, app: &dyn ViewDriver, x: f32, y: f32, sync_hover: bool) -> bool {
        // A release never starts a drag-out or a new ancestor drag claim.
        if let Some(held) = self.pointer.press.held_mut() {
            held.drag_out = None;
            let _ = super::claim::step_claim(&mut held.claim, super::claim::ClaimEvent::Settle);
        }
        let moved = self.pointer.pos != Some((x, y));
        let text_drag_engaged = self.edit.text_drag.is_engaged();
        if text_drag_engaged {
            self.pointer.pos = Some((x, y));
            if self.in_viewport(x, y) {
                self.pointer.set_left(false);
            }
            if moved || !self.pointer.left() {
                self.step_text_drag_move(x, y, false);
            }
        } else if moved || !self.pointer.left() {
            self.move_pointer(app, x, y, moved, !self.pointer.is_touch_input());
        }
        self.finish_text_drag_on_release(x, y);
        // A drag that selected text is a selection, not a press.
        let selected = self.selected_by_drag();
        self.select_step(selectable::phase::Event::Release);
        let input_following = self.edit.input_click.dragging_path().is_some();
        let input_capture = self.edit.input_click.end_press();
        self.pointer.long_press.disarm_mouse();
        self.pointer.end_press_repeat();
        let now = self.now_clock();
        let interval = self.double_click_interval;
        let Some(h) = self.pointer.press.held() else { return false };
        // Only clicks pair: a press that dragged or was held past the interval is neither half.
        let first = (!input_capture && !h.hit.second() && h.inside() && !h.moved && now - h.down_at <= interval
            && h.button == crate::PointerButton::Primary
            && h.modified_press.is_none()
            && self.live_index(&h.path).is_some_and(|i| self.tree.nodes[i].handlers.on_double_press.is_some()))
            .then(|| capture::FirstClick { path: h.path.clone(), at: h.down_at, point: h.at, touch: h.touch });
        let Some(held) = self.pointer.press.release(first) else { return false };
        self.sync_pressing_observer(false);
        let (inside, double) = (held.inside(), held.hit.second());
        let capture::Held { path, drag: d, button, at, down_at, moved, left, link, pressed_on_down, drag_handler, modified_press, activation, vel, .. } = *held;
        if moved { self.pointer.clear_press_clicks(); }
        let press_clicks = if held.touch {
            if inside && !moved {
                self.pointer.press_clicks.touch_tap(&path, button, now, (x, y), interval)
            } else {
                self.pointer.press_clicks.clear_touch_tap();
                d.clicks
            }
        } else {
            d.clicks
        };
        if input_capture {
            if input_following
                && inside
                && !moved
                && let Some(k) = link
                && (held.touch || self.live_index(&path).is_some_and(|i| !self.input_drag_selects(i, at, (x, y))))
            {
                self.link_up(&path, k, x, y, button, held.touch, press_clicks, activation);
            }
            if sync_hover && !left { self.refresh_hover(x, y); }
            return moved;
        }
        let Some(i) = self.live_index(&path) else {
            if let Some(handler) = drag_handler
                && self.virtual_drag_alive(&path)
            {
                let (dx, dy) = (x - at.0, y - at.1);
                let [lx, ly] = [d.start_x + dx, d.start_y + dy];
                self.pointer.push_drag_gone(path.clone(), handler);
                self.frame.queue.push_press(
                    Action::Drag(
                        path,
                        Drag { phase: Phase::Up, x: lx, y: ly, dx, dy, window: [x, y], screen: self.screen_at(x, y), velocity: self.sample_drag_velocity(&vel), time: self.sample_drag_time(&vel), telemetry: self.pointer.drag_telemetry(d.telemetry), ..d },
                        button,
                    ),
                    activation,
                );
            }
            if sync_hover && !left { self.refresh_hover(x, y); }
            return moved;
        };
        if let Some(mods) = modified_press {
            if inside && self.allowed(i) && !self.node_disabled(i) {
                let point = Some(self.pointer_event(i, x, y).with_touch(held.touch));
                self.frame.queue.push_press(Action::ModifiedPress(path, mods, held.touch, point, press_clicks), activation);
            }
            if sync_hover && !left { self.refresh_hover(x, y); }
            return moved;
        }
        let disabled = self.node_disabled(i);
        let n = &self.tree.nodes[i];
        // A button the element didn't opt in to is the middle button's click on a link or on
        // `on_middle_press`: neither its `on_press` nor its `on_drag` hears it. Secondary
        // clicks go to `on_secondary_press`, never `on_press`.
        let opted = self.takes_button(i, button);
        let secondary = button == crate::PointerButton::Secondary;
        let (has_drag, has_press, has_double) = (
            drag_handler.is_some() && self.drags_with(i, button),
            !disabled && !secondary && opted && n.handlers.on_press.is_some(),
            !disabled && n.handlers.on_double_press.is_some(),
        );
        let middle_press = !disabled && button == crate::PointerButton::Middle && !opted && link.is_none() && n.handlers.on_middle_press.is_some();
        if has_drag {
            let (dx, dy) = (x - at.0, y - at.1);
            let [lx, ly] = self.to_local(i, x, y);
            self.frame.queue.push_press(Action::Drag(path.clone(), Drag { phase: Phase::Up, x: lx, y: ly, dx, dy, window: [x, y], screen: self.screen_at(x, y), velocity: self.sample_drag_velocity(&vel), time: self.sample_drag_time(&vel), telemetry: self.pointer.drag_telemetry(d.telemetry), ..d }, button), activation);
        }
        // A press that travelled past `CLICK_SLOP` (mouse) or `TOUCH_SLOP` (touch) latched
        // `moved = true` in `move_pointer`: even if it returns before release, it is a drag.
        if !disabled && let Some(k) = link.filter(|_| inside && !moved) { self.link_up(&path, k, x, y, button, held.touch, press_clicks, activation); }
        let press = has_press && inside && !selected && !pressed_on_down && !(has_drag && moved);
        let middle = middle_press && inside;
        let click = !moved && now - down_at <= interval;
        let double_press = has_double && inside && click && button == crate::PointerButton::Primary && double;
        let point = (press || middle || double_press).then(|| self.pointer_event(i, x, y).with_touch(held.touch));
        if press {
            self.frame.queue.push_press(Action::Press(path.clone(), button, held.touch, point, press_clicks), activation);
        }
        if middle {
            self.frame.queue.push_press(Action::MiddlePress(path.clone(), point, press_clicks), activation);
        }
        if double_press {
            self.frame.queue.push_press(Action::DoublePress(path, held.touch, point, press_clicks), activation);
        }
        if sync_hover && !left { self.refresh_hover(x, y); }
        moved
    }

    /// Starts passive `El::on_pressing_change` observation for the newly held press, ending any
    /// previously observed press first (for example on ancestor drag claim).
    pub(in crate::runtime) fn begin_pressing_observer(&mut self) {
        self.end_pressing_observer(false);
        let Some(held) = self.pointer.press.held() else { return };
        if held.hit == capture::Hit::Cancelled {
            return;
        }
        let Some(i) = self.node_index(&held.path) else { return };
        if !self.allowed(i) || self.node_disabled(i) {
            return;
        }
        let Some(handler) = self.tree.nodes[i].handlers.get().and_then(|h| h.on_pressing_change.clone()) else {
            return;
        };
        let path = held.path.clone();
        let activation = held.activation;
        let id = self.pointer.next_pressing_id();
        self.pointer.pressing_observer = Some(Box::new(capture::PressingObserver {
            id,
            path: path.clone(),
            handler,
            activation,
            delivered: false,
        }));
        self.frame.queue.push_press(Action::PressingChange(path, true, id), activation);
    }

    /// Ends any active `El::on_pressing_change` observation, queuing a single `false` transition.
    fn end_pressing_observer(&mut self, observed: bool) {
        let Some(old) = self.pointer.pressing_observer.take() else { return };
        let capture::PressingObserver { id, path, handler, activation, delivered } = *old;
        self.pointer.push_pressing_gone(capture::PressingGone {
            id,
            path: path.clone(),
            handler,
            delivered,
        });
        let queued = self.frame.queue.len();
        let activation = (!observed).then_some(activation).flatten();
        self.frame.queue.push_press(Action::PressingChange(path, false, id), activation);
        if observed {
            self.frame.queue.observe_since(queued);
        }
    }

    /// Follows a held press whose path shifted across an unkeyed ancestor's sibling change,
    /// rebinding any pending `Action::PressingChange` queued for that press as well.
    pub(in crate::runtime) fn rebind_press_path(&mut self, next: &str) {
        if let Some(id) = self.pointer.rebind_press_path(next) {
            self.frame.queue.rebind_pressing_change(id, next);
        }
    }

    /// Delivers `false` to any already-notified `El::on_pressing_change` observer while the leaving
    /// playground stage's state is still alive, and discards any un-notified observer so queued
    /// `PressingChange` actions from the leaving stage cannot fire on the next stage.
    #[cfg(any(feature = "devtools", debug_assertions, test))]
    pub(in crate::runtime) fn finish_pressing_for_stage(&mut self, app: &mut dyn AppDriver) {
        let mut calls: Vec<(crate::el::WindowFocusFn, bool)> = Vec::new();
        let gone_list = self.pointer.take_all_pressing_gone();
        for gone in gone_list {
            if gone.delivered {
                let local = self.path_local_only(&gone.path);
                let f = self.node(&gone.path)
                    .and_then(|n| n.handlers.on_pressing_change.clone())
                    .unwrap_or(gone.handler);
                calls.push((f, local));
            }
        }
        if let Some(obs) = self.pointer.pressing_observer.take() && obs.delivered {
            let local = self.path_local_only(&obs.path);
            let f = self.node(&obs.path)
                .and_then(|n| n.handlers.on_pressing_change.clone())
                .unwrap_or(obs.handler);
            calls.push((f, local));
        }
        if calls.is_empty() {
            return;
        }
        let mut out = Tx::default();
        let mut dirty = false;
        let mut shared_dirty = false;
        for (f, node_local) in calls {
            let mut one = self.transaction(app);
            f(app.states(), false, &mut one);
            if node_local { one.local_only = true; }
            if std::mem::take(&mut one.live_only) {
                one.commit = Commit::Animate;
                one.motion = None;
                one.follow_edge = false;
                one.color_motion = None;
            } else {
                dirty = true;
                if !one.local_only { shared_dirty = true; }
            }
            action::merge(&mut out, one);
        }
        if dirty { self.commit.dirty = true; }
        if shared_dirty { app.notify_state_changed(); }
        self.latch_requests(app, &mut out);
        self.schedule_tx_wakes(&mut out);
        action::merge(&mut self.frame.pending, out);
    }

    /// Clears transient pointer state when leaving a stage or recovering from a panic, queuing
    /// `false` for any `El::on_pressing_change` observer that already delivered `true`.
    pub(in crate::runtime) fn clear_pointer_for_stage(&mut self) {
        let mut pending_false: Vec<capture::PressingGone> = self.pointer
            .take_all_pressing_gone()
            .into_iter()
            .filter(|g| g.delivered)
            .collect();
        if let Some(obs) = self.pointer.pressing_observer.take() && obs.delivered {
            let capture::PressingObserver { id, path, handler, delivered, .. } = *obs;
            let gone = capture::PressingGone { id, path: path.clone(), handler, delivered };
            let queued = self.frame.queue.len();
            self.frame.queue.push_press(Action::PressingChange(path, false, id), None);
            self.frame.queue.observe_since(queued);
            pending_false.push(gone);
        }
        self.pointer.clear_for_stage();
        for gone in pending_false {
            self.pointer.push_pressing_gone(gone);
        }
    }

    /// Verifies that any active `El::on_pressing_change` observer still owns a live, enabled,
    /// non-cancelled press; refreshes its fallback closure or queues its single `false` transition.
    pub(in crate::runtime) fn sync_pressing_observer(&mut self, observed: bool) {
        let Some(obs_path) = self.pointer.pressing_observer.as_deref().map(|o| o.path.as_str()) else {
            return;
        };
        let still_owns = self.pointer.press.held().is_some_and(|h| {
            h.hit != capture::Hit::Cancelled && h.path == obs_path
        });
        if still_owns
            && let Some(i) = self.node_index(obs_path)
            && self.allowed(i)
            && !self.node_disabled(i)
        {
            if let Some(fresh) = self.tree.nodes[i].handlers.get().and_then(|h| h.on_pressing_change.clone())
                && let Some(obs) = self.pointer.pressing_observer.as_deref_mut()
            {
                obs.handler = fresh;
            }
            return;
        }
        self.end_pressing_observer(observed);
    }

    /// Cancels any non-drag held press inside scrolling viewport `id` and notifies its
    /// `El::on_pressing_change` observer if ownership ended. Touch presses snap back to rest
    /// immediately so even a same-frame pan-and-lift never plays a release spring while scrolling.
    pub(in crate::runtime) fn scroll_cancels_press(&mut self, id: rune_motion::NodeId) {
        if let Some(node_id) = self.pointer.scroll_cancels_press(&self.tree, id) {
            self.snap_touch_press_tracks_to_rest(node_id);
        }
        self.sync_pressing_observer(false);
    }
}

#[cfg(test)]
#[path = "press_tests.rs"]
mod tests;
