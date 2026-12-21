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
                    self.step_catcher_gesture_on(prev, outside_machine::GestureEvent::PointerLeave);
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
                self.step_catcher_gesture_on(output, outside_machine::GestureEvent::PointerEnter { x, y });
            }
            RoutedSeatEvent::PointerMotion { x, y } => {
                if let Over::Overlay { pos, .. } = &mut self.over {
                    *pos = (x, y);
                    self.record_overlay_pointer(x, y);
                    self.input.push(Input::Move(x, y));
                } else if let Some(output) = self.over.catcher_output() {
                    self.record_catcher_pointer(output, x, y);
                    self.step_catcher_gesture_on(output, outside_machine::GestureEvent::PointerMotion { x, y });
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
                    self.step_catcher_gesture_on(output, outside_machine::GestureEvent::PointerLeave);
                }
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
                            if pressed && let Some(xkb) = &self.xkb {
                                let masks = self.xkb_mod_masks;
                                self.input.push(Input::KeyModifierState(key_modifier_state(xkb, masks)));
                                self.input.push(Input::Physical(
                                    crate::PhysicalInput::Modifiers(key_mods(xkb, masks)),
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
                if !framed {
                    self.flush_pointer_frame(false);
                }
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
                    self.step_all_catcher_gestures(outside_machine::GestureEvent::PointerLeave);
                }
                if reset_dnd {
                    self.dnd.reset_serial();
                }
            }
            RoutedSeatEvent::PinchBegin => self.step_pinch(pinch::Event::Begin),
            RoutedSeatEvent::PinchUpdate { scale, rotation_cw_deg } => {
                self.step_pinch(pinch::Event::Update { scale, rotation_cw_deg });
            }
            RoutedSeatEvent::PinchEnd { cancelled } => {
                self.step_pinch(pinch::Event::End { cancelled });
            }
            RoutedSeatEvent::PinchReset => self.step_pinch(pinch::Event::Reset),
            RoutedSeatEvent::TouchDownOverlay { seat, serial, id, x, y } => {
                self.record_overlay_pointer(x, y);
                self.input_serial.step(activation_machine::InputEvent::TouchDown { serial, ours: true });
                self.input_serial_seat = Some(seat);
                self.dnd.record_touch_down(serial, true);
                self.apply_touch(touch::Event::Down { id, x, y });
            }
            RoutedSeatEvent::TouchDownCatcher { output, id, x, y } => {
                self.record_catcher_pointer(output, x, y);
                self.step_catcher_gesture_on(output, outside_machine::GestureEvent::TouchDown { id, x, y });
            }
            RoutedSeatEvent::TouchMotion { id, x, y } => {
                if let Some(output) = self.catcher.touch_owner(id) {
                    self.record_catcher_pointer(output, x, y);
                    self.step_catcher_gesture_on(output, outside_machine::GestureEvent::TouchMotion { id, x, y });
                } else {
                    self.record_overlay_pointer(x, y);
                    self.apply_touch(touch::Event::Motion { id, x, y });
                }
            }
            RoutedSeatEvent::TouchUp { id } => {
                if let Some(output) = self.catcher.touch_owner(id) {
                    self.step_catcher_gesture_on(output, outside_machine::GestureEvent::TouchUp { id });
                } else {
                    self.apply_touch(touch::Event::Up { id });
                }
            }
            RoutedSeatEvent::TouchCancel => {
                self.step_all_catcher_gestures(outside_machine::GestureEvent::TouchCancel);
                self.apply_touch(touch::Event::Cancel);
            }
            RoutedSeatEvent::TouchGone { reset_dnd, .. } => {
                touch::step(&mut self.finger, touch::Event::Gone);
                self.step_all_catcher_gestures(outside_machine::GestureEvent::TouchCancel);
                if reset_dnd {
                    self.dnd.reset_serial();
                }
            }
            RoutedSeatEvent::KeyboardKeymap(map) => self.apply_keymap(&map),
            RoutedSeatEvent::KeyboardModifiers(mods) => {
                self.mod_state = Some(mods);
                let masks = self.xkb_mod_masks;
                if let Some(xkb) = &mut self.xkb {
                    xkb.update_mask(mods.depressed, mods.latched, mods.locked, 0, 0, mods.group);
                    self.input.push(Input::KeyModifierState(key_modifier_state(xkb, masks)));
                    self.input.push(Input::Physical(
                        crate::PhysicalInput::Modifiers(key_mods(xkb, masks)),
                        None,
                        None,
                    ));
                }
            }
            RoutedSeatEvent::KeyboardRepeatInfo { rate, delay_ms } => {
                self.step_repeat(repeat::Event::RepeatInfo { rate, delay_ms });
            }
            RoutedSeatEvent::KeyboardEnter { seat, serial, ours } => {
                if ours {
                    self.step_repeat(repeat::Event::Stop);
                    self.reset_compose();
                    self.keyboard_seat = Some(seat);
                    self.input_serial
                        .step(activation_machine::InputEvent::KeyboardEnter { serial, ours: true });
                    self.input_serial_seat = Some(seat);
                    self.step_keyboard_focus(keyboard::FocusEvent::EnterOurs);
                } else if self.keyboard_seat == Some(seat) || self.keyboard_seat.is_none() {
                    self.step_repeat(repeat::Event::Stop);
                    self.reset_compose();
                    if self.keyboard_seat == Some(seat) {
                        self.keyboard_seat = None;
                    }
                    self.input_serial
                        .step(activation_machine::InputEvent::KeyboardEnter { serial, ours: false });
                    self.step_keyboard_focus(keyboard::FocusEvent::EnterOther);
                }
            }
            RoutedSeatEvent::KeyboardLeave { seat } => {
                if self.keyboard_seat == Some(seat) || self.keyboard_seat.is_none() {
                    self.step_repeat(repeat::Event::Stop);
                    self.reset_compose();
                    if self.keyboard_seat == Some(seat) {
                        self.keyboard_seat = None;
                    }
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
                        self.emit_key(key, true, false);
                        let repeats = self.xkb.as_ref().is_some_and(|xkb| {
                            keyboard::xkb_keycode(key)
                                .is_some_and(|code| xkb.keymap().key_repeats(xkb::Keycode::new(code)))
                        });
                        self.step_repeat(repeat::Event::Press { key, repeats, now: crate::time::now() });
                    }
                    KeyPressState::Released => {
                        self.emit_key(key, false, false);
                        self.step_repeat(repeat::Event::Release { key });
                    }
                    KeyPressState::Repeated => self.emit_key(key, true, true),
                }
            }
            RoutedSeatEvent::KeyboardGone { seat, remaining_keyboard } => {
                if self.input_serial_seat == Some(seat) {
                    self.input_serial.step(activation_machine::InputEvent::Reset);
                    self.input_serial_seat = None;
                }
                if !remaining_keyboard {
                    self.xkb = None;
                    self.compose.clear();
                    self.escape_cancel.reset();
                    self.mod_state = None;
                    self.keyboard_seat = None;
                    self.step_repeat(repeat::Event::KeyboardGone);
                    self.step_keyboard_focus(keyboard::FocusEvent::KeyboardGone);
                } else if self.keyboard_seat == Some(seat) {
                    self.keyboard_seat = None;
                    self.reset_compose();
                    self.step_repeat(repeat::Event::KeyboardGone);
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

    fn apply_touch(&mut self, event: touch::Event) {
        for effect in touch::step(&mut self.finger, event) {
            self.input.push(match effect {
                touch::Effect::Move(x, y) => Input::Move(x, y),
                touch::Effect::Press => Input::Button(true),
                touch::Effect::Release => Input::Button(false),
                touch::Effect::Leave => Input::Leave,
                touch::Effect::Cancel => Input::Cancel,
            });
        }
    }

    fn apply_keymap(&mut self, map: &str) {
        self.xkb = keymap::compile_keymap_ref(map).and_then(|compiled| {
            let mut xkb_state = xkb::State::new(&compiled.keymap)?;
            self.xkb_mod_masks = compiled.mod_masks;
            if let Some(m) = self.mod_state {
                xkb_state.update_mask(m.depressed, m.latched, m.locked, 0, 0, m.group);
            }
            Some(xkb_state)
        });
        if self.xkb.is_none() {
            self.xkb_mod_masks = crate::input::xkb_mods::ResolvedModMasks::fallback();
        }
        self.compose.on_keymap(self.xkb.is_some());
        if let Some(held) = self.repeat.key()
            && !keyboard::xkb_keycode(held).is_some_and(|code| {
                self.xkb.as_ref().is_some_and(|xkb| xkb.keymap().key_repeats(xkb::Keycode::new(code)))
            })
        {
            self.step_repeat(repeat::Event::Stop);
        }
    }
}
