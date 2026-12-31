//! Applying routed pointer, touch, pinch, keyboard, and text-input events on a `LayerSurface`'s
//! UI-thread [`State`].

use super::seat::{KeyPressState, PointerTarget, RoutedSeatEvent, SurfaceToken};
use super::*;

impl State {
    pub(super) fn apply_seat_event(
        &mut self,
        globals: &SharedGlobals,
        token: SurfaceToken,
        event: RoutedSeatEvent,
    ) {
        match event {
            RoutedSeatEvent::PointerTelemetry(telemetry) => {
                self.input.push(Input::PointerTelemetry(telemetry));
            }
            RoutedSeatEvent::PointerEnterOverlay { seat, serial, x, y } => {
                if let Some(prev) = self.pointer_over.get(&seat).and_then(|o| o.catcher_output()) {
                    self.step_catcher_gesture_on(seat, prev, outside_machine::GestureEvent::PointerLeave);
                }
                // Until the surface sets a cursor, the pointer keeps the one it arrived with.
                self.pointer_axes.remove(&seat);
                if self.take_held_pointer_buttons(seat) {
                    self.input.push(Input::Cancel);
                }
                self.pointer_over.insert(seat, Over::Overlay { serial, cursor: None, pos: (x, y) });
                self.pointer_seat = Some(seat);
                self.sync_over_summary();
                self.record_overlay_pointer(x, y);
                self.input.push(Input::Move(x, y));
            }
            RoutedSeatEvent::PointerEnterCatcher { seat, output, x, y } => {
                if self.take_held_pointer_buttons(seat) {
                    self.input.push(Input::Cancel);
                }
                self.pointer_over.insert(seat, Over::Catcher(output));
                if self.pointer_seat.is_none() || self.pointer_seat == Some(seat) {
                    self.pointer_seat = Some(seat);
                }
                self.sync_over_summary();
                self.record_catcher_pointer(output, x, y);
                self.step_catcher_gesture_on(seat, output, outside_machine::GestureEvent::PointerEnter { x, y });
            }
            RoutedSeatEvent::PointerMotion { seat, target, x, y } => {
                match (target, self.pointer_over.get_mut(&seat)) {
                    (PointerTarget::Overlay, Some(Over::Overlay { pos, .. })) => {
                        *pos = (x, y);
                        self.pointer_seat = Some(seat);
                        self.sync_over_summary();
                        self.record_overlay_pointer(x, y);
                        self.input.push(Input::Move(x, y));
                    }
                    (PointerTarget::Catcher(output), Some(&mut Over::Catcher(cur))) if cur == output => {
                        self.record_catcher_pointer(output, x, y);
                        self.step_catcher_gesture_on(seat, output, outside_machine::GestureEvent::PointerMotion { x, y });
                    }
                    _ => {}
                }
            }
            RoutedSeatEvent::PointerLeaveOverlay { seat } => {
                if self.pointer_over.get(&seat).is_some_and(|o| o.inside_overlay()) {
                    self.pointer_over.remove(&seat);
                    self.pointer_axes.remove(&seat);
                    let lost_capture = self.take_held_pointer_buttons(seat);
                    if self.pointer_seat == Some(seat) { self.pointer_seat = None; }
                    self.sync_over_summary();
                    if lost_capture {
                        // Wayland keeps an implicit grab while a button is held, so a leave with a
                        // button still down means the grab is gone and no release will follow.
                        self.input.push(Input::Cancel);
                    }
                    if !self.over.inside_overlay() {
                        self.last_pointer_local = None;
                        self.step_pinch(pinch::Event::Reset);
                        if !lost_capture {
                            self.input.push(Input::Leave);
                        }
                    }
                }
            }
            RoutedSeatEvent::PointerLeaveCatcher { seat, output } => {
                if self.pointer_over.get(&seat) == Some(&Over::Catcher(output)) {
                    self.pointer_over.remove(&seat);
                    if self.pointer_seat == Some(seat) { self.pointer_seat = None; }
                    self.sync_over_summary();
                }
                self.step_catcher_gesture_on(seat, output, outside_machine::GestureEvent::PointerLeave);
            }
            RoutedSeatEvent::PointerButton { seat, target, serial, button, pressed } => {
                match (target, self.pointer_over.get(&seat).copied()) {
                    (PointerTarget::Overlay, Some(Over::Overlay { pos: (x, y), .. })) => {
                        if pressed {
                            self.reset_compose();
                            self.input.push(Input::Move(x, y));
                            self.input_serial_seat = Some(seat);
                            self.last_press = Some((seat, serial, 0));
                        }
                        self.input_serial.step(activation_machine::InputEvent::PointerButton {
                            serial,
                            inside: true,
                            pressed,
                        });
                        self.dnd.record_pointer_button(serial, true, pressed);
                        self.record_pointer_button(seat, button, pressed);
                        match pointer::button_from_linux(button) {
                            crate::PointerButton::Primary => {
                                self.input.push(Input::Button(pressed));
                                if pressed && let Some((mods, mod_state)) = self.seat_xkb_mods(Some(seat)) {
                                    let merged = self.merge_focused_held_mods(Some(seat), mods);
                                    self.input.push(Input::KeyModifierState(mod_state));
                                    self.input.push(Input::Physical(
                                        crate::PhysicalInput::Modifiers(merged),
                                        None,
                                        None,
                                    ));
                                }
                            }
                            crate::PointerButton::Secondary => self.input.push(Input::Secondary(pressed)),
                            other => self.input.push(Input::ExtraButton(other, pressed)),
                        }
                    }
                    (PointerTarget::Catcher(output), Some(Over::Catcher(cur))) if cur == output => {
                        self.step_catcher_gesture_on(
                            seat,
                            output,
                            outside_machine::GestureEvent::PointerButton {
                                button: pointer::button_from_linux(button),
                                pressed,
                            },
                        );
                    }
                    _ => {}
                }
            }
            RoutedSeatEvent::PointerAxis { seat, axis, value, framed }
                if self.seat_over_overlay(seat) =>
            {
                self.step_pointer_for(seat, pointer::Event::Axis { axis, value });
                if !framed { self.flush_pointer_frame(seat, false); }
            }
            RoutedSeatEvent::PointerAxisSource { seat, source } if self.seat_over_overlay(seat) => {
                self.step_pointer_for(seat, pointer::Event::AxisSource(source));
            }
            RoutedSeatEvent::PointerAxisDiscrete { seat, axis, discrete }
                if self.seat_over_overlay(seat) =>
            {
                self.step_pointer_for(seat, pointer::Event::AxisDiscrete { axis, discrete });
            }
            RoutedSeatEvent::PointerAxisValue120 { seat, axis, value120 }
                if self.seat_over_overlay(seat) =>
            {
                self.step_pointer_for(seat, pointer::Event::AxisValue120 { axis, value120 });
            }
            RoutedSeatEvent::PointerAxisStop { seat, axis } if self.seat_over_overlay(seat) => {
                self.step_pointer_for(seat, pointer::Event::AxisStop { axis });
            }
            RoutedSeatEvent::PointerFrame { seat } if self.seat_over_overlay(seat) => {
                self.flush_pointer_frame(seat, true);
            }
            RoutedSeatEvent::PointerGone { seat, reset_dnd } => {
                let was_overlay = self.pointer_over.remove(&seat).is_some_and(|o| o.inside_overlay());
                self.pointer_axes.remove(&seat);
                let lost_capture = self.take_held_pointer_buttons(seat);
                if self.pointer_seat == Some(seat) { self.pointer_seat = None; }
                self.sync_over_summary();
                if was_overlay && lost_capture {
                    self.input.push(Input::Cancel);
                }
                if was_overlay && !self.over.inside_overlay() {
                    self.last_pointer_local = None;
                    self.step_pinch(pinch::Event::Reset);
                }
                self.step_all_catcher_gestures_for_seat(seat, outside_machine::GestureEvent::PointerLeave);
                if reset_dnd { self.dnd.reset_serial(); }
            }
            RoutedSeatEvent::PinchBegin => self.step_pinch(pinch::Event::Begin),
            RoutedSeatEvent::PinchUpdate { scale, rotation_cw_deg } => {
                self.step_pinch(pinch::Event::Update { scale, rotation_cw_deg });
            }
            RoutedSeatEvent::PinchEnd { cancelled } => self.step_pinch(pinch::Event::End { cancelled }),
            RoutedSeatEvent::PinchReset => self.step_pinch(pinch::Event::Reset),
            RoutedSeatEvent::TouchDownOverlay { seat, serial, id, x, y } => {
                self.record_overlay_pointer(x, y);
                self.input_serial.step(activation_machine::InputEvent::TouchDown { serial, ours: true });
                self.input_serial_seat = Some(seat);
                self.last_press = Some((seat, serial, 1));
                self.dnd.record_touch_down(serial, true);
                self.apply_touch(seat, touch::Event::Down { id, x, y });
            }
            RoutedSeatEvent::TouchDownCatcher { seat, output, id, x, y } => {
                self.record_catcher_pointer(output, x, y);
                self.step_catcher_gesture_on(seat, output, outside_machine::GestureEvent::TouchDown { id, x, y });
            }
            RoutedSeatEvent::TouchMotion { seat, id, x, y } => {
                if let Some(output) = self.catcher.touch_owner(seat, id) {
                    self.record_catcher_pointer(output, x, y);
                    self.step_catcher_gesture_on(seat, output, outside_machine::GestureEvent::TouchMotion { id, x, y });
                } else if self.fingers.contains_key(&seat) {
                    self.record_overlay_pointer(x, y);
                    self.apply_touch(seat, touch::Event::Motion { id, x, y });
                }
            }
            RoutedSeatEvent::TouchUp { seat, id } => {
                if let Some(output) = self.catcher.touch_owner(seat, id) {
                    self.step_catcher_gesture_on(seat, output, outside_machine::GestureEvent::TouchUp { id });
                } else {
                    self.apply_touch(seat, touch::Event::Up { id });
                }
            }
            RoutedSeatEvent::TouchCancel { seat } => {
                self.step_all_catcher_gestures_for_seat(seat, outside_machine::GestureEvent::TouchCancel);
                self.apply_touch(seat, touch::Event::Cancel);
            }
            RoutedSeatEvent::TouchGone { seat, reset_dnd } => {
                if let Some(mut finger) = self.fingers.remove(&seat) {
                    touch::step(&mut finger, touch::Event::Gone);
                }
                self.step_all_catcher_gestures_for_seat(seat, outside_machine::GestureEvent::TouchCancel);
                if reset_dnd { self.dnd.reset_serial(); }
            }
            RoutedSeatEvent::KeyboardKeymap { seat, map } => self.apply_keymap(seat, &map),
            RoutedSeatEvent::KeyboardModifiers { seat, mods } => {
                let emit = {
                    let kb = self.keyboards.entry(seat).or_default();
                    kb.mod_state = Some(mods);
                    let masks = kb.xkb_mod_masks;
                    kb.xkb.as_mut().map(|xkb| {
                        xkb.update_mask(mods.depressed, mods.latched, mods.locked, 0, 0, mods.group);
                        (key_modifier_state(xkb, masks), key_mods(xkb, masks))
                    })
                };
                if let Some((mod_state, logical_mods)) = emit
                    && (self.keyboard_seat == Some(seat)
                        || (self.focused_seats.is_empty() && self.keyboards.len() == 1))
                {
                    let merged = self.merge_focused_held_mods(Some(seat), logical_mods);
                    self.input.push(Input::KeyModifierState(mod_state));
                    self.input.push(Input::Physical(
                        crate::PhysicalInput::Modifiers(merged),
                        None,
                        None,
                    ));
                }
            }
            RoutedSeatEvent::KeyboardRepeatInfo { seat, rate, delay_ms } => {
                let kb = self.keyboards.entry(seat).or_default();
                repeat::step(&mut self.repeat_seq, &mut kb.repeat, repeat::Event::RepeatInfo { rate, delay_ms });
            }
            RoutedSeatEvent::KeyboardEnter { seat, serial, ours, keys } => {
                let (prev_seeded, prev_pressed) = self.take_seat_modifiers(seat);
                self.stop_repeat_for(seat);
                if ours {
                    let was_empty = self.focused_seats.is_empty();
                    self.focused_seats.insert(seat);
                    self.keyboard_seat = Some(seat);
                    if was_empty { self.reset_compose(); }
                    self.input_serial
                        .step(activation_machine::InputEvent::KeyboardEnter { serial, ours: true });
                    self.input_serial_seat = Some(seat);
                    self.step_keyboard_focus(keyboard::FocusEvent::EnterOurs);
                    if self.is_seat_focused(seat) {
                        let translated = self.keyboards.get_mut(&seat).and_then(|kb| {
                            let (entered, seeded) =
                                Self::translate_entered_keys(kb.xkb.as_ref()?, &keys);
                            kb.seeded_entered = seeded;
                            Some(entered)
                        });
                        self.finish_seat_modifier_drop(prev_seeded, prev_pressed);
                        if let Some(entered) = translated {
                            if !entered.is_empty() {
                                self.input.push(Input::EnteredKeys(entered));
                            }
                        } else if !keys.is_empty() {
                            self.keyboards.entry(seat).or_default().pending_entered_keys = keys;
                        }
                    }
                } else {
                    self.input_serial
                        .step(activation_machine::InputEvent::KeyboardEnter { serial, ours: false });
                    let removed = self.focused_seats.remove(&seat);
                    if self.keyboard_seat == Some(seat) {
                        self.keyboard_seat = self.focused_seats.iter().copied().min();
                    }
                    if removed && self.focused_seats.is_empty() {
                        self.reset_compose();
                        self.step_keyboard_focus(keyboard::FocusEvent::EnterOther);
                    } else {
                        self.finish_seat_modifier_drop(prev_seeded, prev_pressed);
                    }
                }
            }
            RoutedSeatEvent::KeyboardLeave { seat } => {
                let (prev_seeded, prev_pressed) = self.take_seat_modifiers(seat);
                self.stop_repeat_for(seat);
                let removed = self.focused_seats.remove(&seat);
                if self.keyboard_seat == Some(seat) {
                    self.keyboard_seat = self.focused_seats.iter().copied().min();
                }
                if removed && self.focused_seats.is_empty() {
                    self.reset_compose();
                    self.step_keyboard_focus(keyboard::FocusEvent::LeaveOurs);
                } else {
                    self.finish_seat_modifier_drop(prev_seeded, prev_pressed);
                }
            }
            RoutedSeatEvent::KeyboardKey { seat, serial, key, state }
                if self.is_seat_focused(seat) =>
            {
                use rune_runtime::runtime::input::modifier_keys::modifier;
                match state {
                    KeyPressState::Pressed => {
                        self.input_serial.step(activation_machine::InputEvent::Key {
                            serial,
                            focused: true,
                            pressed: true,
                        });
                        self.input_serial_seat = Some(seat);
                        self.last_press = Some((seat, serial, 2));
                        let emitted = self.emit_key(seat, key, true, false);
                        let kb = self.keyboards.entry(seat).or_default();
                        kb.seeded_entered.retain(|&(k, _, _)| k != key);
                        if let Some((code, logical)) = emitted
                            && modifier(code, logical).is_some()
                        {
                            kb.pressed_modifiers.retain(|&(k, _, _)| k != key);
                            kb.pressed_modifiers.push((key, code, logical));
                        }
                        let repeats = kb.xkb.as_ref().is_some_and(|xkb| {
                            keyboard::xkb_keycode(key)
                                .is_some_and(|code| xkb.keymap().key_repeats(xkb::Keycode::new(code)))
                        });
                        repeat::step(
                            &mut self.repeat_seq,
                            &mut kb.repeat,
                            repeat::Event::Press { key, repeats, now: crate::time::now() },
                        );
                    }
                    KeyPressState::Released => {
                        let emitted = self.emit_key(seat, key, false, false);
                        let mut released_mod = emitted.and_then(|(c, l)| modifier(c, l));
                        if let Some(kb) = self.keyboards.get_mut(&seat) {
                            for list in [&mut kb.seeded_entered, &mut kb.pressed_modifiers] {
                                list.retain(|&(k, code, logical)| {
                                    if k == key {
                                        if released_mod.is_none() {
                                            released_mod = modifier(code, logical);
                                        }
                                        false
                                    } else {
                                        true
                                    }
                                });
                            }
                            if kb.xkb.is_none() {
                                kb.pending_entered_keys.retain(|&k| k != key);
                            }
                            repeat::step(&mut self.repeat_seq, &mut kb.repeat, repeat::Event::Release { key });
                        }
                        if emitted.is_some()
                            && let Some(target) = released_mod
                        {
                            if let Some(holder) = self.focused_modifier_holder(Some(seat), target) {
                                self.input.push(Input::EnteredKeys(vec![holder]));
                            } else if self.keyboard_seat != Some(seat) && self.focused_seats.len() > 1 {
                                self.emit_keyboard_seat_modifiers();
                            }
                        }
                    }
                    KeyPressState::Repeated => { self.emit_key(seat, key, true, true); }
                }
            }
            RoutedSeatEvent::KeyboardGone { seat, remaining_keyboard } => {
                let (prev_seeded, prev_pressed) = self.keyboards.remove(&seat).map_or_else(
                    || (Vec::new(), Vec::new()),
                    |kb| (kb.seeded_entered, kb.pressed_modifiers),
                );
                let removed = self.focused_seats.remove(&seat);
                if self.keyboard_seat == Some(seat) {
                    self.keyboard_seat = self.focused_seats.iter().copied().min();
                }
                if self.input_serial_seat == Some(seat) {
                    self.input_serial.step(activation_machine::InputEvent::Reset);
                    self.input_serial_seat = None;
                }
                if self.last_press.is_some_and(|(s, _, _)| s == seat) {
                    self.last_press = None;
                }
                if !remaining_keyboard {
                    self.stop_surface_repeats();
                    self.compose.clear();
                    self.escape_cancel.reset();
                    self.focused_seats.clear();
                    self.keyboard_seat = None;
                    self.step_keyboard_focus(keyboard::FocusEvent::KeyboardGone);
                } else if removed && self.focused_seats.is_empty() {
                    self.reset_compose();
                    self.step_keyboard_focus(keyboard::FocusEvent::KeyboardGone);
                } else {
                    self.finish_seat_modifier_drop(prev_seeded, prev_pressed);
                }
            }
            RoutedSeatEvent::TextInputEnter { seat } => {
                self.text_input_seat = Some(seat);
                self.step_text_input(globals, token, text_input_machine::Event::Enter { ours: true });
            }
            RoutedSeatEvent::TextInputLeave { seat } => {
                if self.text_input_seat == Some(seat) {
                    self.text_input_seat = None;
                    self.step_text_input_local(text_input_machine::Event::Leave { ours: true });
                }
            }
            RoutedSeatEvent::TextInputPreedit { text, cursor_begin, cursor_end } => {
                self.step_text_input(
                    globals,
                    token,
                    text_input_machine::Event::Preedit { text, cursor_begin, cursor_end },
                );
            }
            RoutedSeatEvent::TextInputCommit { text } => {
                self.step_text_input(globals, token, text_input_machine::Event::Commit { text });
            }
            RoutedSeatEvent::TextInputDone => {
                self.step_text_input(globals, token, text_input_machine::Event::Done);
            }
            RoutedSeatEvent::TextInputGone { seat } => {
                if self.text_input_seat == Some(seat) {
                    self.text_input_seat = None;
                    self.reset_text_input_gone();
                }
            }
            _ => {}
        }
    }

    fn seat_over_overlay(&self, seat: u32) -> bool {
        self.pointer_over.get(&seat).is_some_and(|o| o.inside_overlay())
    }

    fn record_pointer_button(&mut self, seat: u32, button: u32, pressed: bool) {
        if pressed {
            let held = self.pointer_buttons.entry(seat).or_default();
            if !held.contains(&button) {
                held.push(button);
            }
        } else if let Some(held) = self.pointer_buttons.get_mut(&seat) {
            held.retain(|&b| b != button);
            if held.is_empty() {
                self.pointer_buttons.remove(&seat);
            }
        }
    }

    fn take_held_pointer_buttons(&mut self, seat: u32) -> bool {
        self.pointer_buttons.remove(&seat).is_some_and(|held| !held.is_empty())
    }

    fn apply_touch(&mut self, seat: u32, event: touch::Event) {
        let effects = match event {
            touch::Event::Down { .. } => {
                let finger = self.fingers.entry(seat).or_default();
                let effects = touch::step(finger, event);
                if *finger == touch::State::Up { self.fingers.remove(&seat); }
                effects
            }
            _ => {
                let Some(finger) = self.fingers.get_mut(&seat) else { return };
                let effects = touch::step(finger, event);
                if *finger == touch::State::Up { self.fingers.remove(&seat); }
                effects
            }
        };
        for effect in effects {
            self.input.push(match effect {
                touch::Effect::Move(x, y) => Input::Move(x, y),
                touch::Effect::Press => Input::Button(true),
                touch::Effect::Release => Input::Button(false),
                touch::Effect::Leave => Input::Leave,
                touch::Effect::Cancel => Input::Cancel,
            });
        }
    }

    fn apply_keymap(&mut self, seat: u32, map: &str) {
        let compiled = keymap::compile_keymap_ref(map);
        let focused = self.is_seat_focused(seat);
        let (has_any_xkb, entered) = {
            let kb = self.keyboards.entry(seat).or_default();
            kb.xkb = compiled.and_then(|compiled| {
                let mut xkb_state = xkb::State::new(&compiled.keymap)?;
                kb.xkb_mod_masks = compiled.mod_masks;
                if let Some(m) = kb.mod_state {
                    xkb_state.update_mask(m.depressed, m.latched, m.locked, 0, 0, m.group);
                }
                Some(xkb_state)
            });
            if kb.xkb.is_none() {
                kb.xkb_mod_masks = crate::input::xkb_mods::ResolvedModMasks::fallback();
            }
            if kb.repeat.key().is_some_and(|held| {
                !keyboard::xkb_keycode(held).is_some_and(|code| {
                    kb.xkb.as_ref().is_some_and(|xkb| xkb.keymap().key_repeats(xkb::Keycode::new(code)))
                })
            }) {
                repeat::step(&mut self.repeat_seq, &mut kb.repeat, repeat::Event::Stop);
            }
            let entered = if let Some(xkb) = kb.xkb.as_ref() {
                let pending = std::mem::take(&mut kb.pending_entered_keys);
                if focused && !pending.is_empty() {
                    let (entered, seeded) = Self::translate_entered_keys(xkb, &pending);
                    kb.seeded_entered = seeded;
                    entered
                } else {
                    if !focused {
                        kb.seeded_entered.clear();
                        kb.pressed_modifiers.clear();
                    }
                    Vec::new()
                }
            } else {
                if !focused {
                    kb.pending_entered_keys.clear();
                    kb.seeded_entered.clear();
                    kb.pressed_modifiers.clear();
                }
                Vec::new()
            };
            (self.keyboards.values().any(|k| k.xkb.is_some()), entered)
        };
        self.compose.on_keymap(has_any_xkb);
        if !entered.is_empty() {
            self.input.push(Input::EnteredKeys(entered));
        }
    }

    pub(super) fn focused_modifier_holder(
        &self,
        exclude_seat: Option<u32>,
        target: crate::Modifier,
    ) -> Option<(rune_el::shortcuts::PhysicalKeyCode, Option<crate::Modifier>)> {
        use rune_runtime::runtime::input::modifier_keys::modifier;
        let mut best: Option<(u32, rune_el::shortcuts::PhysicalKeyCode, Option<crate::Modifier>)> = None;
        for &other in &self.focused_seats {
            if Some(other) == exclude_seat || best.is_some_and(|(id, _, _)| other >= id) {
                continue;
            }
            let Some(kb) = self.keyboards.get(&other) else { continue };
            if let Some(&(_, code, logical)) = kb
                .seeded_entered
                .iter()
                .chain(&kb.pressed_modifiers)
                .find(|&&(_, oc, ol)| modifier(oc, ol) == Some(target))
            {
                best = Some((other, code, logical));
            }
        }
        best.map(|(_, code, logical)| (code, logical))
    }

    fn merge_focused_held_mods(&self, exclude_seat: Option<u32>, mut mods: crate::Mods) -> crate::Mods {
        if !self.keyboard_focus.focused()
            || self.focused_seats.is_empty()
            || (self.focused_seats.len() == 1
                && exclude_seat.is_some_and(|s| self.focused_seats.contains(&s)))
        {
            return mods;
        }
        use crate::Modifier::*;
        use rune_runtime::runtime::input::modifier_keys::modifier;
        for &other in &self.focused_seats {
            if Some(other) == exclude_seat { continue; }
            let Some(kb) = self.keyboards.get(&other) else { continue };
            for &(_, code, logical) in kb.seeded_entered.iter().chain(&kb.pressed_modifiers) {
                match modifier(code, logical) {
                    Some(ShiftLeft | ShiftRight) => mods.shift = true,
                    Some(ControlLeft | ControlRight) => {
                        mods.ctrl = true;
                        mods.cmd = true;
                    }
                    Some(AltLeft | AltRight) => mods.alt = true,
                    Some(SuperLeft | SuperRight) => mods.logo = true,
                    _ => {}
                }
            }
        }
        mods
    }

    fn emit_keyboard_seat_modifiers(&mut self) {
        if !self.keyboard_focus.focused() || self.focused_seats.is_empty() {
            return;
        }
        if let Some(ks) = self.keyboard_seat
            && let Some((logical_mods, mod_state)) = self.seat_xkb_mods(Some(ks))
        {
            let merged = self.merge_focused_held_mods(Some(ks), logical_mods);
            self.input.push(Input::KeyModifierState(mod_state));
            self.input.push(Input::Physical(
                crate::PhysicalInput::Modifiers(merged),
                None,
                None,
            ));
        }
    }

    fn finish_seat_modifier_drop(
        &mut self,
        mut prev_seeded: Vec<super::SeededKey>,
        prev_pressed: Vec<super::SeededKey>,
    ) {
        prev_seeded.extend(prev_pressed);
        if self.emit_clear_entered(prev_seeded) {
            self.emit_keyboard_seat_modifiers();
        }
    }
}
