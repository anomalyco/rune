//! Pointer, touch and keyboard events from the surface's own seat.

use super::*;

fn pointer_axis(axis: wl_pointer::Axis) -> Option<pointer::Axis> {
    match axis {
        wl_pointer::Axis::VerticalScroll => Some(pointer::Axis::Vertical),
        wl_pointer::Axis::HorizontalScroll => Some(pointer::Axis::Horizontal),
        _ => None,
    }
}

fn pointer_axis_source(source: wl_pointer::AxisSource) -> Option<pointer::AxisSource> {
    match source {
        wl_pointer::AxisSource::Wheel => Some(pointer::AxisSource::Wheel),
        wl_pointer::AxisSource::Finger => Some(pointer::AxisSource::Finger),
        wl_pointer::AxisSource::Continuous => Some(pointer::AxisSource::Continuous),
        wl_pointer::AxisSource::WheelTilt => Some(pointer::AxisSource::WheelTilt),
        _ => None,
    }
}

impl Dispatch<WlPointer, ()> for State {
    fn event(state: &mut Self, wl_pointer: &WlPointer, event: wl_pointer::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match event {
            wl_pointer::Event::Enter { serial, surface, surface_x, surface_y } => {
                let was_overlay = state.over.inside_overlay();
                let prev_catcher = state.over.catcher_output();
                let over_overlay = state.want_overlay_pointer && state.surface.as_ref() == Some(&surface);
                let next_catcher = state.catcher.output_for_surface(&surface);
                if was_overlay && !over_overlay {
                    state.step_pointer(pointer::Event::Reset);
                    state.step_pinch(pinch::Event::Reset);
                    state.input.push(Input::Leave);
                }
                if let Some(prev) = prev_catcher && next_catcher != Some(prev) {
                    state.step_catcher_gesture_on(prev, outside_machine::GestureEvent::PointerLeave);
                }
                if was_overlay && !over_overlay {
                    state.last_pointer_local = None;
                }
                if over_overlay {
                    // Until the surface sets a cursor, the pointer keeps the one it arrived with.
                    let (x, y) = (pointer::clean_wire(surface_x), pointer::clean_wire(surface_y));
                    state.step_pointer(pointer::Event::Reset);
                    state.over = Over::Overlay { serial, cursor: None, pos: (x, y) };
                    state.record_overlay_pointer(x, y);
                    state.input.push(Input::Move(x, y));
                } else if let Some(output_id) = next_catcher {
                    let (x, y) = (pointer::clean_wire(surface_x), pointer::clean_wire(surface_y));
                    state.over = Over::Catcher(output_id);
                    state.record_catcher_pointer(output_id, x, y);
                    state.step_catcher_gesture_on(output_id, outside_machine::GestureEvent::PointerEnter { x, y });
                } else {
                    state.over = Over::Outside;
                }
            }
            wl_pointer::Event::Motion { surface_x, surface_y, .. } if state.over.inside_overlay() => {
                let (x, y) = (pointer::clean_wire(surface_x), pointer::clean_wire(surface_y));
                if let Over::Overlay { pos, .. } = &mut state.over {
                    *pos = (x, y);
                }
                state.record_overlay_pointer(x, y);
                state.input.push(Input::Move(x, y));
            }
            wl_pointer::Event::Motion { surface_x, surface_y, .. } if state.over.catcher_output().is_some() => {
                if let Some(output_id) = state.over.catcher_output() {
                    let (x, y) = (pointer::clean_wire(surface_x), pointer::clean_wire(surface_y));
                    state.record_catcher_pointer(output_id, x, y);
                    state.step_catcher_gesture_on(output_id, outside_machine::GestureEvent::PointerMotion { x, y });
                }
            }
            wl_pointer::Event::Leave { surface, .. } if state.over.inside_overlay() && state.surface.as_ref() == Some(&surface) => {
                state.over = Over::Outside;
                state.last_pointer_local = None;
                state.step_pointer(pointer::Event::Reset);
                state.step_pinch(pinch::Event::Reset);
                state.input.push(Input::Leave);
            }
            wl_pointer::Event::Leave { surface, .. } if state.over.catcher_output().is_some() && state.catcher.output_for_surface(&surface) == state.over.catcher_output() => {
                if let Some(output_id) = state.over.catcher_output() {
                    state.over = Over::Outside;
                    state.step_catcher_gesture_on(output_id, outside_machine::GestureEvent::PointerLeave);
                }
            }
            wl_pointer::Event::Button { serial, button, state: rune_core::linux_wayland::WEnum::Value(button_state), .. } if state.over.inside_overlay() => {
                let pressed = button_state == wl_pointer::ButtonState::Pressed;
                if pressed {
                    state.reset_compose();
                    if let Over::Overlay { pos: (x, y), .. } = state.over {
                        state.input.push(Input::Move(x, y));
                    }
                }
                state.input_serial.step(activation_machine::InputEvent::PointerButton { serial, inside: true, pressed });
                state.dnd.record_pointer_button(serial, true, pressed);
                match pointer::button_from_linux(button) {
                    crate::PointerButton::Primary => {
                        state.input.push(Input::Button(pressed));
                        if pressed && let Some(xkb) = &state.xkb {
                            let masks = state.xkb_mod_masks;
                            state.input.push(Input::KeyModifierState(key_modifier_state(xkb, masks)));
                            state.input.push(Input::Physical(crate::PhysicalInput::Modifiers(key_mods(xkb, masks)), None, None));
                        }
                    }
                    crate::PointerButton::Secondary => state.input.push(Input::Secondary(pressed)),
                    other => state.input.push(Input::ExtraButton(other, pressed)),
                }
            }
            wl_pointer::Event::Button { button, state: rune_core::linux_wayland::WEnum::Value(button_state), .. } if state.over.catcher_output().is_some() => {
                if let Some(output_id) = state.over.catcher_output() {
                    let pressed = button_state == wl_pointer::ButtonState::Pressed;
                    state.step_catcher_gesture_on(output_id, outside_machine::GestureEvent::PointerButton {
                        button: pointer::button_from_linux(button),
                        pressed,
                    });
                }
            }
            wl_pointer::Event::Axis { axis: rune_core::linux_wayland::WEnum::Value(axis), value, .. } if state.over.inside_overlay() => {
                if let Some(axis) = pointer_axis(axis) {
                    state.step_pointer(pointer::Event::Axis { axis, value });
                    if wl_pointer.version() < 5 { state.flush_pointer_frame(false); }
                }
            }
            wl_pointer::Event::AxisSource { axis_source: rune_core::linux_wayland::WEnum::Value(source) } if state.over.inside_overlay() => {
                if let Some(source) = pointer_axis_source(source) { state.step_pointer(pointer::Event::AxisSource(source)); }
            }
            wl_pointer::Event::AxisDiscrete { axis: rune_core::linux_wayland::WEnum::Value(axis), discrete } if state.over.inside_overlay() => {
                if let Some(axis) = pointer_axis(axis) { state.step_pointer(pointer::Event::AxisDiscrete { axis, discrete }); }
            }
            wl_pointer::Event::AxisValue120 { axis: rune_core::linux_wayland::WEnum::Value(axis), value120 } if state.over.inside_overlay() => {
                if let Some(axis) = pointer_axis(axis) { state.step_pointer(pointer::Event::AxisValue120 { axis, value120 }); }
            }
            wl_pointer::Event::AxisStop { axis: rune_core::linux_wayland::WEnum::Value(axis), .. } if state.over.inside_overlay() => {
                if let Some(axis) = pointer_axis(axis) { state.step_pointer(pointer::Event::AxisStop { axis }); }
            }
            wl_pointer::Event::Frame if state.over.inside_overlay() => state.flush_pointer_frame(true),
            _ => {}
        }
    }
}
impl Dispatch<ZwpPointerGesturePinchV1, ()> for State {
    fn event(state: &mut Self, _: &ZwpPointerGesturePinchV1, event: zwp_pointer_gesture_pinch_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match event {
            zwp_pointer_gesture_pinch_v1::Event::Begin { surface, .. } => {
                if state.want_overlay_pointer && state.surface.as_ref() == Some(&surface) {
                    state.step_pinch(pinch::Event::Begin);
                } else {
                    state.step_pinch(pinch::Event::Reset);
                }
            }
            zwp_pointer_gesture_pinch_v1::Event::Update { scale, rotation, .. } => {
                state.step_pinch(pinch::Event::Update { scale, rotation_cw_deg: rotation });
            }
            zwp_pointer_gesture_pinch_v1::Event::End { cancelled, .. } => {
                state.step_pinch(pinch::Event::End { cancelled: cancelled != 0 });
            }
            _ => {}
        }
    }
}
impl Dispatch<WlTouch, ()> for State {
    fn event(state: &mut Self, _: &WlTouch, event: wl_touch::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        use touch::Event as Touch;
        let event = match event {
            wl_touch::Event::Down { serial, surface, id, x, y, .. } => {
                if let Some(output_id) = state.catcher.output_for_surface(&surface) {
                    let (x, y) = (pointer::clean_wire(x), pointer::clean_wire(y));
                    state.record_catcher_pointer(output_id, x, y);
                    state.step_catcher_gesture_on(output_id, outside_machine::GestureEvent::TouchDown { id, x, y });
                    return;
                }
                if !(state.want_overlay_pointer && state.surface.as_ref() == Some(&surface)) {
                    return;
                }
                let (x, y) = (pointer::clean_wire(x), pointer::clean_wire(y));
                state.record_overlay_pointer(x, y);
                state.input_serial.step(activation_machine::InputEvent::TouchDown { serial, ours: true });
                state.dnd.record_touch_down(serial, true);
                Touch::Down { id, x, y }
            }
            wl_touch::Event::Motion { id, x, y, .. } => {
                let (x, y) = (pointer::clean_wire(x), pointer::clean_wire(y));
                if let Some(output_id) = state.catcher.touch_owner(id) {
                    state.record_catcher_pointer(output_id, x, y);
                    state.step_catcher_gesture_on(output_id, outside_machine::GestureEvent::TouchMotion { id, x, y });
                    return;
                }
                state.record_overlay_pointer(x, y);
                Touch::Motion { id, x, y }
            }
            wl_touch::Event::Up { id, .. } => {
                if let Some(output_id) = state.catcher.touch_owner(id) {
                    state.step_catcher_gesture_on(output_id, outside_machine::GestureEvent::TouchUp { id });
                    return;
                }
                Touch::Up { id }
            }
            wl_touch::Event::Cancel => {
                state.step_all_catcher_gestures(outside_machine::GestureEvent::TouchCancel);
                Touch::Cancel
            }
            _ => return,
        };
        for effect in touch::step(&mut state.finger, event) {
            state.input.push(match effect {
                touch::Effect::Move(x, y) => Input::Move(x, y),
                touch::Effect::Press => Input::Button(true),
                touch::Effect::Release => Input::Button(false),
                touch::Effect::Leave => Input::Leave,
                touch::Effect::Cancel => Input::Cancel,
            });
        }
    }
}
impl Dispatch<WlKeyboard, ()> for State {
    fn event(state: &mut Self, _: &WlKeyboard, event: wl_keyboard::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match event {
            wl_keyboard::Event::Enter { serial, surface, .. } => {
                state.step_repeat(repeat::Event::Stop);
                state.reset_compose();
                let ours = state.surface.as_ref() == Some(&surface);
                state.input_serial.step(activation_machine::InputEvent::KeyboardEnter { serial, ours });
                let focus_event = if ours {
                    keyboard::FocusEvent::EnterOurs
                } else {
                    keyboard::FocusEvent::EnterOther
                };
                state.step_keyboard_focus(focus_event);
            }
            wl_keyboard::Event::Leave { surface, .. } if state.surface.as_ref() == Some(&surface) => {
                state.step_repeat(repeat::Event::Stop);
                state.reset_compose();
                state.step_keyboard_focus(keyboard::FocusEvent::LeaveOurs);
            }
            wl_keyboard::Event::Keymap { format: rune_core::linux_wayland::WEnum::Value(wl_keyboard::KeymapFormat::XkbV1), fd, size } => {
                if let Some(map) = read_keymap_fd(fd, size) {
                    state.xkb = keymap::compile_keymap(map).and_then(|compiled| {
                        let mut xkb_state = xkb::State::new(&compiled.keymap)?;
                        state.xkb_mod_masks = compiled.mod_masks;
                        if let Some(m) = state.mod_state {
                            xkb_state.update_mask(m.depressed, m.latched, m.locked, 0, 0, m.group);
                        }
                        Some(xkb_state)
                    });
                    if state.xkb.is_none() {
                        state.xkb_mod_masks = crate::input::xkb_mods::ResolvedModMasks::fallback();
                    }
                    state.compose.on_keymap(state.xkb.is_some());
                    if let Some(held) = state.repeat.key()
                        && !keyboard::xkb_keycode(held).is_some_and(|code| {
                            state.xkb.as_ref().is_some_and(|xkb| xkb.keymap().key_repeats(xkb::Keycode::new(code)))
                        })
                    {
                        state.step_repeat(repeat::Event::Stop);
                    }
                }
            }
            wl_keyboard::Event::Modifiers { mods_depressed, mods_latched, mods_locked, group, .. } => {
                state.mod_state = Some(keyboard::ModState { depressed: mods_depressed, latched: mods_latched, locked: mods_locked, group });
                let masks = state.xkb_mod_masks;
                if let Some(xkb) = &mut state.xkb {
                    xkb.update_mask(mods_depressed, mods_latched, mods_locked, 0, 0, group);
                    state.input.push(Input::KeyModifierState(key_modifier_state(xkb, masks)));
                    state.input.push(Input::Physical(crate::PhysicalInput::Modifiers(key_mods(xkb, masks)), None, None));
                }
            }
            wl_keyboard::Event::RepeatInfo { rate, delay } => {
                state.step_repeat(repeat::Event::RepeatInfo { rate, delay_ms: delay });
            }
            wl_keyboard::Event::Key { serial, key, state: rune_core::linux_wayland::WEnum::Value(key_state), .. } if state.keyboard_focus.focused() => {
                match key_state {
                    wl_keyboard::KeyState::Pressed => {
                        state.input_serial.step(activation_machine::InputEvent::Key { serial, focused: true, pressed: true });
                        state.emit_key(key, true, false);
                        let repeats = state.xkb.as_ref().is_some_and(|xkb| {
                            keyboard::xkb_keycode(key).is_some_and(|code| xkb.keymap().key_repeats(xkb::Keycode::new(code)))
                        });
                        state.step_repeat(repeat::Event::Press { key, repeats, now: crate::time::now() });
                    }
                    wl_keyboard::KeyState::Released => {
                        state.emit_key(key, false, false);
                        state.step_repeat(repeat::Event::Release { key });
                    }
                    wl_keyboard::KeyState::Repeated => {
                        state.emit_key(key, true, true);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}
