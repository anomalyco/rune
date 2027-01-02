//! Mouse button dispatch for [`RuntimeCore::button_down`] and [`RuntimeCore::button_up`], including
//! extra buttons (`Middle`, `Back`, `Forward`, `Other`) and passive [`El::on_any_press`] observers.
use super::*;

impl RuntimeCore {
    /// A mouse button went down at (x, y). The primary and secondary buttons do what
    /// [`Self::pointer_down`] and [`Self::secondary_down`] do. Another presses the innermost
    /// element there that takes it: one that opted in ([`El::pointer_buttons`]), whose `on_drag`
    /// and `on_press` follow as for the primary button; for the middle button, also a link of a
    /// text with `on_link`, or an element with [`El::on_middle_press`], each clicked when the
    /// button comes up over it.
    #[doc(hidden)] pub fn button_down(&mut self, app: &mut dyn AppDriver, x: f32, y: f32, button: PointerButton) {
        self.button_down_with_primary(app, x, y, button, cfg!(target_os = "linux"));
    }

    /// Queues passive [`El::on_any_press`] observers for a button-down that starts a new
    /// gesture, in reverse tree order (topmost live, allowed, non-exiting observer first), ahead
    /// of that press's normal target actions. Windows without an observer pay one cached boolean
    /// check.
    #[doc(hidden)] pub fn queue_any_press(
        &mut self,
        button: PointerButton,
        x: f32,
        y: f32,
        touch: bool,
        activation: Option<crate::PressActivation>,
    ) {
        if !self.tree.has_any_press { return; }
        let matched: rune_core::SmallVec<usize, 8> = match self.tree.fresh_input_indices() {
            Some(indices) => {
                let mut v: rune_core::SmallVec<usize, 8> = indices.any_press_nodes.iter().copied().filter(|&i| {
                    self.allowed(i) && !self.subtree_exiting(i) && !self.subtree_unmounted(i)
                }).collect();
                if v.len() > 1 {
                    v.sort_unstable_by(|&a, &b| crate::runtime::input::focus::cmp_preorder(&self.tree, b, a));
                }
                v
            }
            None => self.tree.walk_nodes_rev().filter_map(|(i, n)| {
                (n.handlers.get().is_some_and(|h| h.on_any_press.is_some())
                    && self.allowed(i) && !self.subtree_exiting(i) && !self.subtree_unmounted(i)).then_some(i)
            }).collect(),
        };
        for i in matched {
            let mut point = self.pointer_event(i, x, y).with_touch(touch);
            point.pressing = true;
            let path = self.tree.node(i).path.clone();
            self.frame.queue.push_press(Action::AnyPress(path, button, point), activation);
        }
    }

    #[doc(hidden)] pub fn button_down_with_primary(&mut self, app: &mut dyn AppDriver, x: f32, y: f32, button: PointerButton, primary_paste: bool) {
        match button {
            PointerButton::Primary => self.pointer_down(app, x, y),
            PointerButton::Secondary => self.secondary_down(x, y),
            _ => self.observe_pointer_down(x, y, Some(button), None, |rt| {
                rt.other_button_down(x, y, button, primary_paste);
            }),
        }
    }

    fn other_button_down(&mut self, x: f32, y: f32, button: PointerButton, primary_paste: bool) {
        self.cancel_pending_keymap();
        if !self.pointer.is_touch_input() {
            self.sync_primary_pointer(cx::PrimaryPointer::Hover);
        }
        if self.record_raw_pointer_button(button, true) {
            let _ = self.disarm_space_for_pointer(None);
            return;
        }
        let (x, y) = self.locked_point(x, y);
        self.interrupt_scroll_coast(None);
        let starts_gesture = !self.pointer.any_button_down() && !self.pointer.captured();
        self.pointer.note_button_down(button);
        self.queue_press_finish_ime();
        if self.finish_autoscroll_press(button, x, y, false, starts_gesture) { return; }
        if self.pointer.press.is_held() { self.pointer.clear_press_clicks(); return; }
        let activation = Some(self.classify_mouse_press());
        let prev_pos = self.pointer.pos;
        self.pointer.pos = Some((x, y));
        if starts_gesture { self.queue_any_press(button, x, y, false, activation); }
        self.release_hover_hold(); self.dismiss_help();
        if button == PointerButton::Middle { self.tint_down(x, y, button); }
        // On Linux a middle click in a text field pastes the primary selection there.
        #[cfg(any(target_os = "linux", any(test, feature = "test-helpers")))]
        if primary_paste && button == PointerButton::Middle && self.primary_paste_down(x, y) { let _ = self.disarm_space_for_pointer(None); self.pointer.clear_press_clicks(); return; }
        #[cfg(not(any(target_os = "linux", any(test, feature = "test-helpers"))))]
        let _ = primary_paste;
        if self.modal_blocking_point(x, y).is_some() { let _ = self.disarm_space_for_pointer(None); self.pointer.clear_press_clicks(); return; }
        let hit = self.top_hit_id_at(x, y).and_then(|id| self.tree.slot_of_id(id));
        self.queue_press_within(button, x, y, None, activation); let middle = button == PointerButton::Middle;
        let target = std::iter::successors(hit, |&i| self.tree.node(i).parent())
            .take_while(|&i| !self.subtree_exiting(i) && self.allowed(i))
            .find_map(|i| {
                if self.node_disabled(i) { return None; }
                let h = &self.tree.node(i).handlers;
                if self.takes_button(i, button) && (h.on_press.is_some() || h.on_drag.is_some()) { return Some((i, None)); }
                if !middle { return None; }
                if let Some(k) = self.middle_link_at(i, x, y) { return Some((i, Some(k))); }
                h.on_middle_press.is_some().then_some((i, None))
            });
        let Some((i, link)) = target else {
            let _ = self.disarm_space_for_pointer(None);
            self.pointer.clear_press_clicks();
            let chain = self.gesture_chain_from(self.raw_chain_start(x, y), |g| g.button.is_some());
            if !chain.is_empty() {
                self.frame.queue.push_press(Action::Gesture(chain, Gesture::Button { button, x, y, released: None }), activation);
            } else if middle {
                self.autoscroll_down(x, y);
            }
            return;
        };
        let now = self.input_clock();
        let path = self.tree.node(i).path.clone();
        let clicks = self.pointer.press_click(&path, button, now, (x, y), self.double_click_interval, false);
        let d = self.down_drag(i, x, y, clicks, false);
        let drag_handler = self.drags_with(i, button).then(|| self.tree.node(i).handlers.on_drag.clone()).flatten();
        let has_drag = drag_handler.is_some();
        let mut held = capture::Held::new(path.to_string(), d, button, (x, y), now, false, None).on_link(link).drag_handler(drag_handler).activation(activation).velocity(self.start_drag_velocity(false));
        held.click_slop = self.tree.node(i).handlers.click_slop;
        self.pointer.hold_press(held);
        self.begin_pressing_observer();
        if has_drag { self.frame.queue.push_press(Action::Drag(path, d, button), activation); }
        if prev_pos.is_some_and(|p| p != (x, y)) {
            self.refresh_hover(x, y);
        }
    }

    /// Element `i` opted in to `button` ([`El::pointer_buttons`]); every element takes the
    /// primary.
    #[doc(hidden)] pub fn takes_button(&self, i: usize, button: PointerButton) -> bool {
        button == PointerButton::Primary || self.tree.node(i).handlers.gestures.as_ref().is_some_and(|g| g.buttons & button.bit() != 0)
    }

    /// Element `i`'s `on_drag` hears a press of `button`.
    #[doc(hidden)] pub fn drags_with(&self, i: usize, button: PointerButton) -> bool {
        let n = self.tree.node(i);
        n.handlers.on_drag.is_some() && !self.drags_out(n) && self.takes_button(i, button)
    }

    /// The link of text `i` under (x, y) that a middle click opens: one its `on_link` hears.
    pub(in crate::runtime::input) fn middle_link_at(&self, i: usize, x: f32, y: f32) -> Option<usize> {
        self.tree.node(i).text()?.cold.on_link.as_ref()?;
        self.link_at(i, x, y)
    }

    /// A mouse button came up at (x, y): the release of [`Self::button_down`].
    #[doc(hidden)] pub fn button_up(&mut self, app: &dyn ViewDriver, x: f32, y: f32, button: PointerButton) {
        if matches!(button, PointerButton::Primary | PointerButton::Secondary) {
            return self.button_up_inner(app, x, y, button);
        }
        self.observe_pointer_up(x, y, Some(button), None, false, |rt| {
            rt.button_up_inner(app, x, y, button);
        });
    }

    fn button_up_inner(&mut self, app: &dyn ViewDriver, x: f32, y: f32, button: PointerButton) {
        if !matches!(button, PointerButton::Primary | PointerButton::Secondary)
            && self.record_raw_pointer_button(button, false)
        {
            return;
        }
        let (x, y) = self.locked_point(x, y);
        self.pointer.note_button_up(button);
        self.pointer.release_tint(button);
        if button == PointerButton::Middle { self.frame.queue.note_middle_button_up(x, y); }
        if !matches!(button, PointerButton::Primary | PointerButton::Secondary) && self.pointer.autoscroll_release(button) { self.pointer.pos = Some((x, y)); return; }
        match button {
            PointerButton::Primary => self.pointer_up(app, x, y),
            PointerButton::Secondary => self.secondary_up(app, x, y),
            _ if self.pointer.press.held().is_some_and(|h| h.button == button) => self.release_capture(app, x, y),
            _ => {}
        }
    }
}
