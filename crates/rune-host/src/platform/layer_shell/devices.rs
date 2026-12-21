//! Applying routed pointer, touch, pinch, keyboard, and text-input events on a `LayerSurface`'s
//! UI-thread [`State`].

use super::seat::{KeyPressState, RoutedSeatEvent, SurfaceToken};
use super::*;

impl State {
    pub(super) fn apply_seat_event(
        &mut self,
        globals: &SharedGlobals,
        token: SurfaceToken,
        event: RoutedSeatEvent,
    ) {
        match event {
            RoutedSeatEvent::PointerEnterOverlay { seat, serial, x, y } => {
                if let Some(prev) = self.over.catcher_output() {
                    self.step_catcher_gesture_on(seat, prev, outside_machine::GestureEvent::PointerLeave);
                }
                // Until the surface sets a cursor, the pointer keeps the one it arrived with.
                self.step_pointer(pointer::Event::Reset);
                self.over = Over::Overlay { serial, cursor: None, pos: (x, y) };
                self.pointer_seat = Some(seat);
                self.record_overlay_pointer(x, y);
                self.input.push(Input::Move(x, y));
            }
            RoutedSeatEvent::PointerEnterCatcher { seat, output, x, y } => {
                self.over = Over::Catcher(output);
                self.pointer_seat = Some(seat);
                self.record_catcher_pointer(output, x, y);
                self.step_catcher_gesture_on(seat, output, outside_machine::GestureEvent::PointerEnter { x, y });
            }
            RoutedSeatEvent::PointerMotion { seat, x, y } => {
                if let Over::Overlay { pos, .. } = &mut self.over {
                    *pos = (x, y);
                    self.record_overlay_pointer(x, y);
                    self.input.push(Input::Move(x, y));
                } else if let Some(output) = self.over.catcher_output() {
                    self.record_catcher_pointer(output, x, y);
                    self.step_catcher_gesture_on(seat, output, outside_machine::GestureEvent::PointerMotion { x, y });
                }
            }
            RoutedSeatEvent::PointerLeaveOverlay { seat } => {
                if self.over.inside_overlay() && self.pointer_seat == Some(seat) {
                    self.over = Over::Outside;
                    self.pointer_seat = None;
                    self.last_pointer_local = None;
                    self.step_pointer(pointer::Event::Reset);
                    self.step_pinch(pinch::Event::Reset);
                    self.input.push(Input::Leave);
                }
            }
            RoutedSeatEvent::PointerLeaveCatcher { seat, output } => {
                if self.over == Over::Catcher(output) && self.pointer_seat == Some(seat) {
                    self.over = Over::Outside;
                    self.pointer_seat = None;
                }
                self.step_catcher_gesture_on(seat, output, outside_machine::GestureEvent::PointerLeave);
            }
            RoutedSeatEvent::PointerButton { seat, serial, button, pressed } => {
                if let Over::Overlay { pos: (x, y), .. } = self.over {
                    if pressed {
                        self.reset_compose();
                        self.input.push(Input::Move(x, y));
                        self.input_serial_seat = Some(seat);
                    }
                    self.input_serial.step(activation_machine::InputEvent::PointerButton {
                        serial,
                        inside: true,
                        pressed,
                    });
                    self.dnd.record_pointer_button(serial, true, pressed);
                    match pointer::button_from_linux(button) {
                        crate::PointerButton::Primary => {
                            self.input.push(Input::Button(pressed));
                            if pressed && let Some((mods, mod_state)) = self.seat_xkb_mods(Some(seat)) {
                                self.input.push(Input::KeyModifierState(mod_state));
                                self.input.push(Input::Physical(
                                    crate::PhysicalInput::Modifiers(mods),
                                    None,
                                    None,
                                ));
                            }
                        }
                        crate::PointerButton::Secondary => self.input.push(Input::Secondary(pressed)),
                        other => self.input.push(Input::ExtraButton(other, pressed)),
                    }
                } else if let Some(output) = self.over.catcher_output() {
                    self.step_catcher_gesture_on(
                        seat,
                        output,
                        outside_machine::GestureEvent::PointerButton {
                            button: pointer::button_from_linux(button),
                            pressed,
                        },
                    );
                }
            }
            RoutedSeatEvent::PointerAxis { axis, value, framed } if self.over.inside_overlay() => {
                self.step_pointer(pointer::Event::Axis { axis, value });
                if !framed { self.flush_pointer_frame(false); }
            }
            RoutedSeatEvent::PointerAxisSource(source) if self.over.inside_overlay() => {
                self.step_pointer(pointer::Event::AxisSource(source));
            }
            RoutedSeatEvent::PointerAxisDiscrete { axis, discrete } if self.over.inside_overlay() => {
                self.step_pointer(pointer::Event::AxisDiscrete { axis, discrete });
            }
            RoutedSeatEvent::PointerAxisValue120 { axis, value120 } if self.over.inside_overlay() => {
                self.step_pointer(pointer::Event::AxisValue120 { axis, value120 });
            }
            RoutedSeatEvent::PointerAxisStop { axis } if self.over.inside_overlay() => {
                self.step_pointer(pointer::Event::AxisStop { axis });
            }
            RoutedSeatEvent::PointerFrame if self.over.inside_overlay() => {
                self.flush_pointer_frame(true);
            }
            RoutedSeatEvent::PointerGone { seat, reset_dnd } => {
                if self.pointer_seat == Some(seat) {
                    self.over = Over::Outside;
                    self.pointer_seat = None;
                    self.last_pointer_local = None;
                    self.step_pointer(pointer::Event::Reset);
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
                        || (self.keyboard_seat.is_none() && self.keyboards.len() == 1))
                {
                    self.input.push(Input::KeyModifierState(mod_state));
                    self.input.push(Input::Physical(
                        crate::PhysicalInput::Modifiers(logical_mods),
                        None,
                        None,
                    ));
                }
            }
            RoutedSeatEvent::KeyboardRepeatInfo { seat, rate, delay_ms } => {
                let cleared = {
                    let kb = self.keyboards.entry(seat).or_default();
                    repeat::step(&mut self.repeat_seq, &mut kb.repeat, repeat::Event::RepeatInfo { rate, delay_ms });
                    kb.repeat.deadline().is_none()
                };
                if cleared && self.repeating_seat == Some(seat) {
                    self.repeating_seat = None;
                }
            }
            RoutedSeatEvent::KeyboardEnter { seat, serial, ours } => {
                if ours {
                    self.stop_all_repeats();
                    self.reset_compose();
                    self.keyboard_seat = Some(seat);
                    self.input_serial
                        .step(activation_machine::InputEvent::KeyboardEnter { serial, ours: true });
                    self.input_serial_seat = Some(seat);
                    self.step_keyboard_focus(keyboard::FocusEvent::EnterOurs);
                } else {
                    self.stop_repeat_for(seat);
                    if self.keyboard_seat == Some(seat) || self.keyboard_seat.is_none() {
                        self.reset_compose();
                        if self.keyboard_seat == Some(seat) { self.keyboard_seat = None; }
                        self.input_serial
                            .step(activation_machine::InputEvent::KeyboardEnter { serial, ours: false });
                        self.step_keyboard_focus(keyboard::FocusEvent::EnterOther);
                    }
                }
            }
            RoutedSeatEvent::KeyboardLeave { seat } => {
                self.stop_repeat_for(seat);
                if self.keyboard_seat == Some(seat) || self.keyboard_seat.is_none() {
                    self.reset_compose();
                    if self.keyboard_seat == Some(seat) { self.keyboard_seat = None; }
                    self.step_keyboard_focus(keyboard::FocusEvent::LeaveOurs);
                }
            }
            RoutedSeatEvent::KeyboardKey { seat, serial, key, state }
                if self.keyboard_focus.focused() =>
            {
                match state {
                    KeyPressState::Pressed => {
                        self.input_serial.step(activation_machine::InputEvent::Key {
                            serial,
                            focused: true,
                            pressed: true,
                        });
                        self.input_serial_seat = Some(seat);
                        self.emit_key(seat, key, true, false);
                        if self.repeating_seat != Some(seat) {
                            self.stop_all_repeats();
                        }
                        let armed = {
                            let kb = self.keyboards.entry(seat).or_default();
                            let repeats = kb.xkb.as_ref().is_some_and(|xkb| {
                                keyboard::xkb_keycode(key)
                                    .is_some_and(|code| xkb.keymap().key_repeats(xkb::Keycode::new(code)))
                            });
                            repeat::step(
                                &mut self.repeat_seq,
                                &mut kb.repeat,
                                repeat::Event::Press { key, repeats, now: crate::time::now() },
                            );
                            kb.repeat.deadline().is_some()
                        };
                        if armed {
                            self.repeating_seat = Some(seat);
                        } else if self.repeating_seat == Some(seat) {
                            self.repeating_seat = None;
                        }
                    }
                    KeyPressState::Released => {
                        self.emit_key(seat, key, false, false);
                        let cleared = if let Some(kb) = self.keyboards.get_mut(&seat) {
                            repeat::step(&mut self.repeat_seq, &mut kb.repeat, repeat::Event::Release { key });
                            kb.repeat.deadline().is_none()
                        } else {
                            false
                        };
                        if cleared && self.repeating_seat == Some(seat) {
                            self.repeating_seat = None;
                        }
                    }
                    KeyPressState::Repeated => self.emit_key(seat, key, true, true),
                }
            }
            RoutedSeatEvent::KeyboardGone { seat, remaining_keyboard } => {
                self.keyboards.remove(&seat);
                if self.repeating_seat == Some(seat) { self.repeating_seat = None; }
                if self.input_serial_seat == Some(seat) {
                    self.input_serial.step(activation_machine::InputEvent::Reset);
                    self.input_serial_seat = None;
                }
                if !remaining_keyboard {
                    self.compose.clear();
                    self.escape_cancel.reset();
                    self.keyboard_seat = None;
                    self.repeating_seat = None;
                    self.step_keyboard_focus(keyboard::FocusEvent::KeyboardGone);
                } else if self.keyboard_seat == Some(seat) {
                    self.keyboard_seat = None;
                    self.reset_compose();
                    self.step_keyboard_focus(keyboard::FocusEvent::KeyboardGone);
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
        let (stop_repeating, has_any_xkb) = {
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
            let stop = kb.repeat.key().is_some_and(|held| {
                !keyboard::xkb_keycode(held).is_some_and(|code| {
                    kb.xkb.as_ref().is_some_and(|xkb| xkb.keymap().key_repeats(xkb::Keycode::new(code)))
                })
            });
            if stop {
                repeat::step(&mut self.repeat_seq, &mut kb.repeat, repeat::Event::Stop);
            }
            (stop, self.keyboards.values().any(|k| k.xkb.is_some()))
        };
        if stop_repeating && self.repeating_seat == Some(seat) {
            self.repeating_seat = None;
        }
        self.compose.on_keymap(has_any_xkb);
    }
}
