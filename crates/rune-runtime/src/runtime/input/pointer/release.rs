//! Pointer release handling and press-drag-release menu command activation.

use super::*;

impl RuntimeCore {
    #[doc(hidden)] pub fn release_capture(&mut self, app: &dyn ViewDriver, x: f32, y: f32) {
        self.release_capture_with(app, x, y, true);
    }

    pub(super) fn release_capture_with(
        &mut self,
        app: &dyn ViewDriver,
        x: f32,
        y: f32,
        allow_menu_drag: bool,
    ) {
        // Hosts release at the last position they saw, which a leave doesn't move.
        let left = self.pointer.press.held().is_some_and(|h| h.left);
        let _ = self.release_inner(app, x, y, true, allow_menu_drag);
        self.leave_after_release(left);
    }

    /// Releases the held press at (x, y), returning whether the press travelled past its click slop (`El::click_slop`, else `CLICK_SLOP`) for mouse/pen or `TOUCH_SLOP` for touch.
    #[doc(hidden)] pub fn release(&mut self, app: &dyn ViewDriver, x: f32, y: f32) -> bool {
        self.release_inner(app, x, y, true, true)
    }

    /// Like [`Self::release`], deferring the post-release hover refresh to a caller (such as
    /// `secondary_up`) that clears additional capture state before syncing hover once.
    #[doc(hidden)] pub fn release_without_hover_sync(&mut self, app: &dyn ViewDriver, x: f32, y: f32) -> bool {
        self.release_inner(app, x, y, false, false)
    }

    /// Whether the currently held press is a pure primary mouse `El::press_on_down` press that may
    /// activate a leaf menu item if released over one (press-drag-release).
    #[inline]
    fn can_menu_drag_release(&self) -> bool {
        self.pointer.press.held().is_some_and(|h| {
            h.pressed_on_down
                && !h.touch
                && h.button == crate::PointerButton::Primary
                && h.modified_press.is_none()
                && h.drag_handler.is_none()
                && h.drag_out.is_none()
                && !self.pointer.app_drag.is_pending()
                && !self.edit.selectable.phase.dragging()
        })
    }

    /// Activates a leaf `menuitem`, `menuitemcheckbox`, or `menuitemradio` inside an enclosing
    /// `role="menu"` when a pure `El::press_on_down` menu trigger (`HasPopup::Menu`) is released
    /// over it after dragging past click slop.
    ///
    /// Disabled items, separators, menu padding, sibling `menubar` triggers, and submenu triggers
    /// (`expanded` or `has_popup`) are ignored so the open menu stays intact.
    fn queue_menu_drag_release(
        &mut self,
        origin: usize,
        x: f32,
        y: f32,
        activation: Option<crate::PressActivation>,
    ) {
        if !self.in_viewport(x, y) || self.node_disabled(origin) {
            return;
        }
        let on = self.tree.node(origin);
        if on.handlers.app_drag.as_ref().is_some_and(|s| s.payload.is_some())
            || !on.a11y.more.as_ref().is_some_and(|m| m.has_popup == Some(crate::HasPopup::Menu))
        {
            return;
        }
        let Some(ti) = self.primary_target(x, y) else {
            return;
        };
        if ti == origin
            || self.node_holds(origin, ti)
            || !self.allowed(ti)
            || self.subtree_exiting(ti)
            || self.node_press_disabled(ti)
        {
            return;
        }
        let tn = self.tree.node(ti);
        if tn.handlers.on_press.is_none()
            || tn.handlers.press_on_down
            || !self.takes_button(ti, crate::PointerButton::Primary)
            || !matches!(tn.role(), "menuitem" | "menuitemcheckbox" | "menuitemradio")
            || tn.a11y.expanded.is_some()
            || tn.a11y.more.as_ref().is_some_and(|m| m.has_popup.is_some())
        {
            return;
        }
        let mut cur = tn.parent();
        let mut in_menu = false;
        while let Some(p) = cur {
            let pn = self.tree.node(p);
            match pn.role() {
                "menu" => {
                    in_menu = true;
                    break;
                }
                "menubar" => break,
                _ => cur = pn.parent(),
            }
        }
        if !in_menu {
            return;
        }
        let target_path = tn.path.to_string();
        let point = Some(self.pointer_event(ti, x, y).with_touch(false));
        self.frame.queue.push_press(
            Action::Press(target_path, crate::PointerButton::Primary, false, point, 1),
            activation,
        );
    }

    fn release_inner(
        &mut self,
        app: &dyn ViewDriver,
        x: f32,
        y: f32,
        sync_hover: bool,
        allow_menu_drag: bool,
    ) -> bool {
        // Sample before clearing `drag_out` below so draggable triggers never count as pure menu
        // triggers.
        let menu_drag_release = allow_menu_drag && self.can_menu_drag_release();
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
        let now = self.input_clock();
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
        } else if menu_drag_release && moved && !left && !selected && !text_drag_was_active && !has_drag {
            self.queue_menu_drag_release(i, x, y, activation);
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
