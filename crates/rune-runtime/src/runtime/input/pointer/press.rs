//! Press and release entry: pointer down and up, press focus and the deferred release.

use super::*;

impl RuntimeCore {
    /// The press `Drag` of element `i`: its local point, box, scroll offsets and screen point at
    /// window (x, y), with `clicks` presses so far.
    #[doc(hidden)] pub fn down_drag(&self, i: usize, x: f32, y: f32, clicks: u32, touch: bool) -> Drag {
        let n = self.tree.node(i);
        let r = self.node_target(i);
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
            frame_id: self.frame.active_frame_id(),
            telemetry: self.pointer.current_telemetry_with_touch(touch),
        }
    }

    /// Classifies a mouse button-down that starts a gesture, using the window's focus state
    /// and any platform verdict scoped by the host (`WM_MOUSEACTIVATE` / `acceptsFirstMouse:`).
    #[doc(hidden)] pub fn classify_mouse_press(&mut self) -> crate::PressActivation {
        if self.host.nonactivating_overlay {
            return crate::PressActivation::Ordinary;
        }
        self.host.press_activation.on_mouse_press(crate::input::press_activation::current())
    }

    /// Queues [`El::on_press_within`] handlers on the topmost live, allowed element under `(x, y)`
    /// and its ancestors, innermost first, after the press's focus or blur action is queued.
    #[doc(hidden)] pub fn queue_press_within(
        &mut self,
        button: crate::PointerButton,
        x: f32,
        y: f32,
        primary_target: Option<usize>,
        activation: Option<crate::PressActivation>,
    ) {
        let Some(start) = self.top_hit(x, y) else { return };
        let mut cur = Some(start);
        let mut paths: Vec<types::NodePath> = Vec::new();
        while let Some(i) = cur {
            if self.subtree_exiting(i) || !self.allowed(i) { break; }
            let n = self.tree.node(i);
            if let Some(r) = n.handlers.get().and_then(|h| h.rare_get()) {
                if r.on_press_within.is_some() { paths.push(n.path.clone()); }
                if button == crate::PointerButton::Primary
                    && r.keeps_press_from_within
                    && primary_target.is_none_or(|ti| ti == i || !self.node_holds(i, ti))
                {
                    break;
                }
            }
            cur = n.parent();
        }
        for path in paths {
            self.frame.queue.push_press(Action::PressWithin(path, button), activation);
        }
    }

    #[doc(hidden)] pub fn pointer_down(&mut self, app: &mut dyn AppDriver, x: f32, y: f32) {
        self.observe_pointer_down(x, y, true, None, |rt| { let _ = rt.press_down(app, x, y, false); });
    }

    /// Queues the focus or blur change caused by a primary press on non-textbox node `ti` at
    /// `(x, y)`. Mouse presses run this on down; touch presses defer it until tap-up so panning
    /// a scroll view keeps any focused field and soft keyboard open.
    #[doc(hidden)] pub fn apply_press_focus(&mut self, ti: usize, x: f32, y: f32, on_link: bool) {
        let n = self.tree.node(ti);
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
                Some(r) => self.frame.queue.push(Action::FocusControl(self.tree.node(r).path.to_string())),
                None if self.kbd.focus.path().is_some() => self.frame.queue.push(Action::Blur),
                None => {}
            }
        }
        let (preserve_focus, keeps) = (self.press_keeps_focus(ti), self.press_keeps_selection(ti));
        let control_preserves = self.commit.defaults.controls_preserve_focus_on_press
            && n.focus.press_focus != crate::el::PressFocus::OnPress
            && n.handlers.on_press.is_some()
            && n.focus.key.is_none()
            && n.focus.physical.is_none()
            && focus::PRESSABLE_ROLES.binary_search(&n.role()).is_ok();
        let takes_focus = !control_preserves
            && self.allows_press_focus(n)
            && ((n.focus.enabled && !n.focus.preserve_on_press.focus) || (self.takes_focus(n) && !preserve_focus))
            && !focus::ancestor_disabled_tree(&self.tree, ti);
        let keyed = (!takes_focus && !self.is_selectable(ti) && !preserve_focus).then(|| std::iter::successors(n.parent(), |&p| self.tree.node(p).parent())
            .take_while(|&p| self.allowed(p))
            .find(|&p| (self.tree.node(p).focus.key.is_some() || (!control_preserves && self.focuses_on_click(p))) && self.can_focus(p) && self.allows_press_focus(self.tree.node(p)))).flatten();
        let in_textbox = std::iter::successors(n.parent(), |&p| self.tree.node(p).parent()).any(|p| self.textbox_input(p).is_some());
        let below = n.focus.below;
        let caret_host = (!below && !on_link && !keeps && !preserve_focus && !control_preserves)
            .then(|| self.selectable_at(x, y).and_then(|s| self.caret_browsing_host_of(s)))
            .flatten()
            .filter(|&h| self.can_focus(h) && self.allows_press_focus(self.tree.node(h)));
        if !below && !on_link && !keeps && takes_focus && !self.is_selectable(ti) {
            self.frame.queue.push(Action::FocusControl(n.path.to_string()));
        } else if let Some(host) = caret_host {
            self.frame.queue.push(Action::FocusControl(self.tree.node(host).path.to_string()));
        } else if !below && !on_link && !keeps && let Some(p) = keyed {
            self.frame.queue.push(Action::FocusControl(self.tree.node(p).path.to_string()));
        } else if !below && !on_link && !in_textbox && !preserve_focus && !control_preserves {
            // Tab goes on from here, as from a browser's click on plain content.
            if self.commit.defaults.web_focus { self.kbd.focus.step(focus_machine::FocusEvent::StartAt(n.path.to_string())); }
            if self.kbd.focus.path().is_some() { self.frame.queue.push(Action::Blur); }
        }
    }

    /// A primary press at (x, y); `touch`: a finger's, which never runs `on_press` on the way
    /// down (`El::press_on_down` is a mouse's) and defers focus, blur and selection until the
    /// finger lifts as a tap. Returns whether the press reached content (not swallowed by a modal,
    /// autoscroll, another held button, or a resize edge).
    #[doc(hidden)] pub fn press_down(&mut self, app: &mut dyn AppDriver, x: f32, y: f32, touch: bool) -> bool {
        self.kbd.access_keys.disarm_alt_tap();
        self.cancel_pending_keymap();
        if !touch && !self.pointer.is_touch_input() {
            self.sync_primary_pointer(cx::PrimaryPointer::Hover);
        }
        if !touch && self.record_raw_pointer_button(crate::PointerButton::Primary, true) {
            let _ = self.disarm_space_for_pointer(None);
            return false;
        }
        self.sync_pointer_lock();
        let (x, y) = self.locked_point(x, y);
        let can_catch_scroll_drag = !touch && self.can_start_mouse_scroll_catch(x, y);
        if !touch && !can_catch_scroll_drag {
            self.interrupt_scroll_coast(None);
        }
        let starts_gesture = !self.pointer.any_button_down() && !self.pointer.captured();
        self.pointer.note_primary_down(touch);
        // A press ends a middle-click autoscroll, and does nothing else.
        if self.pointer.autoscroll_press(crate::PointerButton::Primary) {
            let _ = self.disarm_space_for_pointer(None);
            if !touch { self.queue_press_finish_ime(); }
            self.pointer.clear_press_clicks();
            self.pointer.pos = Some((x, y));
            if can_catch_scroll_drag {
                self.interrupt_scroll_coast(None);
            }
            return false;
        }
        if self.pointer.press.held().is_some_and(|h| h.button != crate::PointerButton::Primary) {
            let _ = self.disarm_space_for_pointer(None);
            if !touch { self.queue_press_finish_ime(); }
            self.pointer.clear_press_clicks();
            self.pointer.pos = Some((x, y));
            if can_catch_scroll_drag {
                self.interrupt_scroll_coast(None);
            }
            return false;
        }
        let activation = (!touch).then(|| self.classify_mouse_press());
        // A second primary press while one is already held (for example mouse and touch sharing
        // one pointer on a layer-shell overlay, or a lost release) ends the held drag or press
        // cleanly before targeting the new one.
        self.cancel_edge_drag();
        self.cancel_long_press();
        let _ = self.cancel_mouse_scroll_drag();
        if self.pointer.press.is_held() || self.edit.selectable.phase.drag_active() || self.edit.text_drag.is_engaged() {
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
                                && self.kbd.focus.path() == Some(self.tree.node(ji).path.as_str())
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
        self.kbd.pending_nav_key = false;
        self.dismiss_help();
        // A press cancels the waits to report an enter; the next move after it starts them again.
        self.pointer.press_hover_delays();
        self.pointer.hover_paused = true;
        if !touch && (modified_target.is_some() || target.and_then(|t| self.textbox_input(t)).is_none()) {
            self.edit.clear_input_click();
        }
        if let Some(i) = self.modal_blocking_point(x, y) {
            let _ = self.disarm_space_for_pointer(None);
            if !touch { self.cancel_gesture_arena(); }
            self.pointer.clear_press_clicks();
            self.host.titlebar.other_press();
            if let Some(m) = self.tree.node(i).handlers.modal.as_ref()
                && m.outside
                && m.dismiss.is_some()
            {
                let modal = self.tree.node(i).path.to_string();
                let repost = m.primary_repost;
                let outer = if repost { self.outer_modal_path(i) } else { None };
                let anchor = if repost {
                    self.tree.node(i).above.as_ref().filter(|a| !a.backdrop && !a.key.is_empty()).and_then(|a| {
                        crate::runtime::anchor::scope_index_live_in_tree(&self.tree, None, i, a, |j| {
                            self.subtree_exiting(j) || self.subtree_unmounted(j)
                        })
                    }).map(|j| self.tree.node(j).path.to_string())
                } else {
                    None
                };
                self.frame.queue.push_press(Action::Dismiss(modal.clone()), activation);
                if repost {
                    self.frame.queue.push_press(
                        Action::PrimaryRepost(Box::new(crate::runtime::input::action::PrimaryRepost {
                            modal,
                            outer,
                            anchor,
                            down: (x, y),
                            up: None,
                            touch,
                        })),
                        activation,
                    );
                }
            }
            if can_catch_scroll_drag {
                self.interrupt_scroll_coast(None);
            }
            return false;
        }
        if modified_target.is_none() && target.is_none() && self.point_in_any_modal(x, y) {
            let _ = self.disarm_space_for_pointer(None);
            if !touch { self.cancel_gesture_arena(); }
            self.pointer.clear_press_clicks();
            self.host.titlebar.other_press();
            if can_catch_scroll_drag {
                self.interrupt_scroll_coast(None);
            }
            self.queue_press_within(crate::PointerButton::Primary, x, y, None, activation);
            return false;
        }
        if let Some(mi) = modified_target {
            let _ = self.disarm_space_for_pointer(None);
            self.pointer.press.take_first();
            self.host.titlebar.other_press();
            let now = self.now_clock();
            let path = self.tree.node(mi).path.clone();
            let clicks = self.pointer.press_click(&path, crate::PointerButton::Primary, now, (x, y), self.double_click_interval, touch);
            let d = self.down_drag(mi, x, y, clicks, touch);
            let click_slop = self.tree.node(mi).handlers.click_slop.filter(|_| !touch);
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
            if can_catch_scroll_drag {
                self.interrupt_scroll_coast(None);
            }
            self.queue_press_within(crate::PointerButton::Primary, x, y, Some(mi), activation);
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
                if can_catch_scroll_drag {
                    self.interrupt_scroll_coast(None);
                }
                let _ = self.disarm_space_for_pointer(None);
                self.queue_press_within(crate::PointerButton::Primary, x, y, target, activation);
                return true;
            }
        }
        if can_catch_scroll_drag {
            if self.try_catch_mouse_scroll_drag(x, y, target) {
                self.queue_press_within(crate::PointerButton::Primary, x, y, target, activation);
                return true;
            }
            self.interrupt_scroll_coast(None);
        }
        self.playground_pointer_down(app, x);
        if !touch {
            self.press_selection_for(target, x, y, false);
            // Inside a draggable row, dragging drags the row; clicks still select words and lines.
            if target.is_some_and(|t| !self.node_disabled(t) && (self.tree.node(t).handlers.on_drag.is_some() || self.tree.node(t).handlers.drag_out.is_some() || self.tree.node(t).handlers.app_drag.is_some())) {
                self.select_step(selectable::phase::Event::Release);
            }
        }
        let Some(ti) = target else {
            let _ = self.disarm_space_for_pointer(None);
            self.pointer.clear_press_clicks();
            let now = self.input_clock();
            self.host.titlebar.press_empty(now, x, y, self.double_click_interval, touch);
            if !touch && self.kbd.focus.path().is_some() && !self.armed_marker_in_focused_caret_host() {
                self.frame.queue.push(Action::Blur);
            }
            self.queue_press_within(crate::PointerButton::Primary, x, y, None, activation);
            if !touch {
                self.arm_mouse_scroll_drag(x, y, None);
            }
            return true;
        };
        // Any press breaks a pending pair unless it's the second press of it.
        let pending = self.pointer.press.take_first();
        if self.node_disabled(ti) {
            if !self.node_press_disabled(ti) && self.tree.node(ti).handlers.on_press.is_some() {
                let out = self.begin_aria_disabled_press(ti, x, y, prev_pos, touch, activation);
                self.queue_press_within(crate::PointerButton::Primary, x, y, Some(ti), activation);
                return out;
            }
            let _ = self.disarm_space_for_pointer(None);
            self.pointer.clear_press_clicks();
            self.host.titlebar.other_press();
            if !touch {
                if let Some(tb) = self.textbox_input(ti) {
                    self.frame.queue.push(Action::FocusControl(self.tree.node(tb).path.to_string()));
                } else {
                    self.apply_press_focus(ti, x, y, false);
                }
                if prev_pos.is_some_and(|p| p != (x, y)) { self.refresh_hover(x, y); }
                if self.textbox_input(ti).is_none() {
                    self.arm_mouse_scroll_drag(x, y, Some(ti));
                }
            }
            self.queue_press_within(crate::PointerButton::Primary, x, y, Some(ti), activation);
            return true;
        }
        let link = self.link_at(ti, x, y).filter(|_| !self.edit.selectable.phase.dragging());
        let on_link = link.is_some();
        if self.bare_drag_region(ti) {
            let _ = self.disarm_space_for_pointer(None);
            self.pointer.clear_press_clicks();
            let now = self.input_clock();
            let defer = !touch && self.host.titlebar.defer_mouse_drag();
            let double_click = self.tree.node(ti).window_drag().allows_double_click();
            self.host.titlebar.press_region(now, x, y, self.double_click_interval, defer, touch, double_click);
            if !touch && self.kbd.focus.path().is_some() && !self.press_keeps_focus(ti) {
                self.frame.queue.push(Action::Blur);
            }
            self.queue_press_within(crate::PointerButton::Primary, x, y, Some(ti), activation);
            return true;
        }
        if let Some(edge) = self.bare_resize_edge(ti) {
            let _ = self.disarm_space_for_pointer(None);
            self.pointer.clear_press_clicks();
            self.host.titlebar.press_resize(edge);
            return false;
        }
        self.host.titlebar.other_press();
        let now = self.now_clock();
        let n = self.tree.node(ti);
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
            self.queue_press_within(crate::PointerButton::Primary, x, y, Some(ti), activation);
            return true;
        }
        self.try_capture_pointer_lock(ti, x, y, touch);
        if !touch {
            self.apply_press_focus(ti, x, y, on_link);
        }
        self.queue_press_within(crate::PointerButton::Primary, x, y, Some(ti), activation);
        let n = self.tree.node(ti);
        let d = self.down_drag(ti, x, y, clicks, touch);
        let path = n.path.clone();
        let threshold = n.handlers.drag_threshold.unwrap_or(crate::drag_out::DRAG_THRESHOLD);
        let drag_out = self.drags_out(n).then_some(threshold);
        let app_drag_threshold = n.handlers.app_drag.as_ref().is_some_and(|s| s.payload.is_some()).then_some(threshold);
        let drag_handler = (drag_out.is_none() && app_drag_threshold.is_none()).then(|| n.handlers.on_drag.clone()).flatten();
        let has_drag = drag_handler.is_some();
        let on_down = !touch && n.handlers.press_on_down && n.handlers.on_press.is_some();
        let click_slop = n.handlers.click_slop.filter(|_| !touch);
        let on_down_point = on_down.then(|| self.pointer_event(ti, x, y).with_touch(false));
        let mut held = capture::Held::new(path.to_string(), d, crate::PointerButton::Primary, (x, y), now, second, drag_out).on_link(link).pressed_on_down(on_down).drag_handler(drag_handler).activation(activation).velocity(self.start_drag_velocity(touch));
        held.click_slop = click_slop;
        held.touch = touch;
        self.pointer.hold_press(held);
        self.begin_pressing_observer();
        if has_drag {
            self.frame.queue.push_press(Action::Drag(path.clone(), d, crate::PointerButton::Primary), activation);
        }
        if let Some(point) = on_down_point {
            self.frame.queue.push_press(Action::Press(path.to_string(), crate::PointerButton::Primary, false, Some(point), clicks), activation);
        }
        if !touch && prev_pos.is_some_and(|p| p != (x, y)) {
            self.refresh_hover(x, y);
        }
        if let Some(threshold) = app_drag_threshold {
            self.arm_app_drag(path, (x, y), threshold);
        }
        if !touch {
            self.arm_mouse_long_press((x, y), now, activation);
            self.arm_mouse_scroll_drag(x, y, Some(ti));
        }
        true
    }

    /// Replays an outside primary press (`El::modal_primary_repost`) after `Action::Dismiss`
    /// commits so `ModalScope` and hit-testing reflect the post-dismiss tree.
    #[doc(hidden)] pub fn run_primary_repost(
        &mut self,
        app: &mut dyn AppDriver,
        repost: crate::runtime::input::action::PrimaryRepost,
    ) -> bool {
        let crate::runtime::input::action::PrimaryRepost { modal, outer, anchor, down, up, touch } = repost;
        if !self.repost_allowed(&modal, outer.as_deref()) {
            return false;
        }
        if !self.tree.built {
            self.scene.present();
            self.begin_exit_mask();
            self.build();
            self.end_exit_mask();
        }
        if let Some(anchor_path) = anchor.as_deref()
            && let Some(anchor_idx) = self.tree.find_path(anchor_path, |j| !self.subtree_exiting(j) && !self.subtree_unmounted(j))
            && let Some(hit) = self.top_hit(down.0, down.1)
            && (hit == anchor_idx || self.node_holds(anchor_idx, hit))
        {
            return false;
        }
        // Keep the primary button marked down so the replayed press does not emit a second
        // `on_any_press` for the same physical gesture.
        self.pointer.note_primary_down(touch);
        let reached = self.press_down(app, down.0, down.1, touch);
        if let Some((ux, uy)) = up {
            self.pointer_up_inner(app, ux, uy);
            if touch {
                self.pointer.note_primary_up(true);
            }
        }
        reached
    }

    #[doc(hidden)] pub fn pointer_up(&mut self, app: &dyn ViewDriver, x: f32, y: f32) {
        self.observe_pointer_up(x, y, true, None, false, |rt| rt.pointer_up_inner(app, x, y));
    }
    fn pointer_up_inner(&mut self, app: &dyn ViewDriver, x: f32, y: f32) {
        if !self.pointer.is_touch_input() {
            self.sync_primary_pointer(cx::PrimaryPointer::Hover);
        }
        if self.record_raw_pointer_button(crate::PointerButton::Primary, false) {
            return;
        }
        let (x, y) = self.locked_point(x, y);
        self.pointer.note_primary_up(self.pointer.touch.in_touch);
        if self.frame.queue.attach_primary_repost_up((x, y)) {
            self.pointer.pos = Some((x, y));
            return;
        }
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
        if let Some(left) = self.finish_mouse_scroll_drag_on_up(x, y) {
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
    #[doc(hidden)] pub fn pointer_release_lost(&mut self, app: &dyn ViewDriver, x: f32, y: f32) {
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
        if let Some(left) = self.cancel_mouse_scroll_drag() {
            self.pointer.pos = Some((x, y));
            self.leave_after_release(left);
            return;
        }
        if self.cancel_app_drag_with(false) || self.cancel_long_press_drag_with(false) {
            self.pointer.pos = Some((x, y));
            self.leave_after_release(false);
            return;
        }
        if self.edit.text_drag.cancel() {
            let left = self.pointer.press.held().is_some_and(|h| h.left);
            self.finish_cancelled_text_drag();
            self.pointer.clear_press_clicks();
            self.move_pointer(app, x, y, false, true);
            self.leave_after_release(left);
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
    #[cfg(all(any(test, feature = "test-helpers"), target_os = "macos"))]
    #[doc(hidden)] pub fn take_queued_pointer(&mut self) -> Vec<Option<Drag>> {
        self.pointer.clear_drag_gone();
        let heard = self.frame.queue.iter().filter_map(|action| match action {
            Action::Drag(_, drag, _) => Some(Some(*drag)),
            Action::Press(..) => Some(None),
            _ => None,
        }).collect();
        self.frame.queue.retain(|_| false);
        self.pointer.clear_pressing_pending();
        heard
    }

    #[cfg(all(any(test, feature = "test-helpers"), target_os = "macos"))]
    #[inline]
    #[doc(hidden)] pub fn end_click_run(&mut self) {
        self.pointer.end_click_run();
    }

    #[doc(hidden)] pub fn release_capture(&mut self, app: &dyn ViewDriver, x: f32, y: f32) {
        // Hosts release at the last position they saw, which a leave doesn't move.
        let left = self.pointer.press.held().is_some_and(|h| h.left);
        let _ = self.release(app, x, y);
        self.leave_after_release(left);
    }

    /// Releases the held press at (x, y), returning whether the press travelled past its click slop (`El::click_slop`, else `CLICK_SLOP`) for mouse/pen or `TOUCH_SLOP` for touch.
    #[doc(hidden)] pub fn release(&mut self, app: &dyn ViewDriver, x: f32, y: f32) -> bool {
        self.release_inner(app, x, y, true)
    }

    /// Like [`Self::release`], deferring the post-release hover refresh to a caller (such as
    /// `secondary_up`) that clears additional capture state before syncing hover once.
    #[doc(hidden)] pub fn release_without_hover_sync(&mut self, app: &dyn ViewDriver, x: f32, y: f32) -> bool {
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
                self.step_text_drag_move(app, x, y, false);
            }
        } else if moved || !self.pointer.left() {
            self.move_pointer(app, x, y, moved, !self.pointer.is_touch_input());
        }
        let text_drag_was_active = self.edit.text_drag.is_active();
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
        let first = if !input_capture && !text_drag_was_active && !h.hit.second() && h.inside() && !h.moved && now - h.down_at <= interval
            && h.button == crate::PointerButton::Primary
            && h.modified_press.is_none()
            && let Some(i) = self.live_index(&h.path)
            && self.tree.node(i).handlers.on_double_press.is_some()
        {
            Some(capture::FirstClick { path: self.tree.node(i).path.clone(), at: h.down_at, point: h.at, touch: h.touch })
        } else {
            None
        };
        let Some(held) = self.pointer.press.release(first) else { return false };
        self.sync_pressing_observer(false);
        let (inside, double) = (held.inside(), held.hit.second());
        let capture::Held { path, drag: d, button, at, down_at, moved, left, link, pressed_on_down, drag_handler, modified_press, activation, vel, .. } = *held;
        if moved || text_drag_was_active { self.pointer.clear_press_clicks(); }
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
                let node_path = types::NodePath::from(path.as_str());
                self.pointer.push_drag_gone(path, handler);
                self.frame.queue.push_press(
                    Action::Drag(
                        node_path,
                        Drag { phase: Phase::Up, x: lx, y: ly, dx, dy, window: [x, y], screen: self.screen_at(x, y), velocity: self.sample_drag_velocity(&vel), time: self.sample_drag_time(&vel), frame_id: self.frame.active_frame_id(), telemetry: self.pointer.drag_telemetry(d.telemetry), ..d },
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
        let n = self.tree.node(i);
        // A button the element didn't opt in to is the middle button's click on a link or on
        // `on_middle_press`: neither its `on_press` nor its `on_drag` hears it. Secondary
        // clicks go to `on_secondary_press`, never `on_press`.
        let opted = self.takes_button(i, button);
        let secondary = button == crate::PointerButton::Secondary;
        let (has_drag, has_press, has_double) = (
            drag_handler.is_some() && self.drags_with(i, button),
            !self.node_press_disabled(i) && !secondary && opted && n.handlers.on_press.is_some(),
            !disabled && n.handlers.on_double_press.is_some(),
        );
        let middle_press = !disabled && button == crate::PointerButton::Middle && !opted && link.is_none() && n.handlers.on_middle_press.is_some();
        if has_drag {
            let (dx, dy) = (x - at.0, y - at.1);
            let [lx, ly] = self.to_local(i, x, y);
            self.frame.queue.push_press(Action::Drag(self.tree.node(i).path.clone(), Drag { phase: Phase::Up, x: lx, y: ly, dx, dy, window: [x, y], screen: self.screen_at(x, y), velocity: self.sample_drag_velocity(&vel), time: self.sample_drag_time(&vel), frame_id: self.frame.active_frame_id(), telemetry: self.pointer.drag_telemetry(d.telemetry), ..d }, button), activation);
        }
        // A press that travelled past `CLICK_SLOP` (mouse) or `TOUCH_SLOP` (touch) latched
        // `moved = true` in `move_pointer`: even if it returns before release, it is a drag.
        if !disabled && !text_drag_was_active && let Some(k) = link.filter(|_| inside && !moved) { self.link_up(&path, k, x, y, button, held.touch, press_clicks, activation); }
        let press = has_press && inside && !selected && !text_drag_was_active && !pressed_on_down && !(has_drag && moved);
        let middle = middle_press && inside;
        let click = !moved && now - down_at <= interval;
        let double_press = has_double && inside && click && !text_drag_was_active && button == crate::PointerButton::Primary && double;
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
}
