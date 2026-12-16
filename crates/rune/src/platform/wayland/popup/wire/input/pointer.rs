use rune_core::linux_wayland::protocol::wl_pointer::{self, WlPointer};
use rune_core::linux_wayland::{Proxy, WEnum};

use super::super::dispatch::QueueState;
use super::super::types::WirePopupEvent;
use super::{PointerFocusEffect, PointerFocusEvent, SeatPointerFocus, step_pointer_focus};
use crate::machine::Effects;
use crate::platform::layer_shell_machine::pointer::{
    self, Axis, AxisSource, button_from_linux, clean_wire,
};

fn pointer_axis(axis: wl_pointer::Axis) -> Option<Axis> {
    match axis {
        wl_pointer::Axis::VerticalScroll => Some(Axis::Vertical),
        wl_pointer::Axis::HorizontalScroll => Some(Axis::Horizontal),
        _ => None,
    }
}

fn pointer_axis_source(source: wl_pointer::AxisSource) -> Option<AxisSource> {
    match source {
        wl_pointer::AxisSource::Wheel => Some(AxisSource::Wheel),
        wl_pointer::AxisSource::Finger => Some(AxisSource::Finger),
        wl_pointer::AxisSource::Continuous => Some(AxisSource::Continuous),
        wl_pointer::AxisSource::WheelTilt => Some(AxisSource::WheelTilt),
        _ => None,
    }
}

fn step_seat_axis(state: &mut QueueState, seat: u32, ev: pointer::Event) -> bool {
    let Some(entry) = state.seats.get_mut(&seat) else {
        return false;
    };
    if !matches!(entry.input.pointer_focus, SeatPointerFocus::OnPopup { .. }) {
        return false;
    }
    let _ = pointer::step(&mut entry.input.pointer_axis, ev);
    true
}

fn flush_pointer_axis(state: &mut QueueState, seat: u32, framed: bool) {
    let Some(entry) = state.seats.get_mut(&seat) else {
        return;
    };
    let SeatPointerFocus::OnPopup { key, x, y } = entry.input.pointer_focus else {
        let _ = pointer::step(&mut entry.input.pointer_axis, pointer::Event::Reset);
        return;
    };
    let (mods, _) = entry.input.keymap.current_mods();
    let effects = pointer::step(
        &mut entry.input.pointer_axis,
        pointer::Event::Frame { mods, framed },
    );
    for effect in effects {
        let pointer::Effect::Wheel(wheel) = effect;
        state.push_event(
            key.host_id,
            WirePopupEvent::PointerWheel {
                id: key.popup_id,
                x,
                y,
                wheel,
            },
        );
    }
}

pub(in super::super) fn apply_pointer_focus_event(
    state: &mut QueueState,
    seat: u32,
    event: PointerFocusEvent,
) {
    let Some(entry) = state.seats.get_mut(&seat) else {
        return;
    };
    match event {
        PointerFocusEvent::Reset { .. } => entry.input.pressed_buttons.clear_all(),
        PointerFocusEvent::PopupDestroyed { key } => entry.input.pressed_buttons.clear_popup(key),
        PointerFocusEvent::EnterPopup { key, x, y } => {
            entry.input.pressed_buttons.update_pos(key, x, y);
        }
        PointerFocusEvent::Motion { x, y } => {
            if let SeatPointerFocus::OnPopup { key, .. } = entry.input.pointer_focus {
                entry.input.pressed_buttons.update_pos(key, x, y);
            }
        }
        PointerFocusEvent::EnterOther
        | PointerFocusEvent::LeavePopup { .. }
        | PointerFocusEvent::LeaveOther => {}
    }
    let effects = step_pointer_focus(&mut entry.input.pointer_focus, event);
    let mut queued = Effects::none();
    for effect in effects {
        match effect {
            PointerFocusEffect::ResetAxis => {
                let _ = pointer::step(&mut entry.input.pointer_axis, pointer::Event::Reset);
            }
            other => queued.push(other),
        }
    }
    for effect in queued {
        match effect {
            PointerFocusEffect::Leave(key) => {
                state.push_event(
                    key.host_id,
                    WirePopupEvent::PointerLeave { id: key.popup_id },
                );
            }
            PointerFocusEffect::Enter { key, x, y } => {
                state.push_event(
                    key.host_id,
                    WirePopupEvent::PointerEnter {
                        id: key.popup_id,
                        x,
                        y,
                    },
                );
            }
            PointerFocusEffect::Motion { key, x, y } => {
                state.push_event(
                    key.host_id,
                    WirePopupEvent::PointerMotion {
                        id: key.popup_id,
                        x,
                        y,
                    },
                );
            }
            PointerFocusEffect::ResetAxis => {}
        }
    }
}

pub(in super::super) fn handle_pointer_event(
    state: &mut QueueState,
    wl_pointer: &WlPointer,
    seat: u32,
    event: wl_pointer::Event,
) {
    match event {
        wl_pointer::Event::Enter {
            surface,
            surface_x,
            surface_y,
            ..
        } => {
            let sid = surface.id().protocol_id();
            let focus_ev = match state.surface_to_popup.get(&sid).copied() {
                Some(key) => PointerFocusEvent::EnterPopup {
                    key,
                    x: clean_wire(surface_x),
                    y: clean_wire(surface_y),
                },
                None => PointerFocusEvent::EnterOther,
            };
            apply_pointer_focus_event(state, seat, focus_ev);
        }
        wl_pointer::Event::Motion {
            surface_x,
            surface_y,
            ..
        } => {
            apply_pointer_focus_event(
                state,
                seat,
                PointerFocusEvent::Motion {
                    x: clean_wire(surface_x),
                    y: clean_wire(surface_y),
                },
            );
        }
        wl_pointer::Event::Leave { surface, .. } => {
            let sid = surface.id().protocol_id();
            let focus_ev = match state.surface_to_popup.get(&sid).copied() {
                Some(key) => PointerFocusEvent::LeavePopup { key },
                None => PointerFocusEvent::LeaveOther,
            };
            apply_pointer_focus_event(state, seat, focus_ev);
        }
        wl_pointer::Event::Button {
            serial,
            button,
            state: WEnum::Value(btn_state),
            ..
        } => {
            let pressed = btn_state == wl_pointer::ButtonState::Pressed;
            let mapped = button_from_linux(button);
            let focus = state
                .seats
                .get(&seat)
                .map(|e| e.input.pointer_focus)
                .unwrap_or_default();
            if pressed {
                match focus {
                    SeatPointerFocus::OnPopup { key, x, y } => {
                        let mod_sync = state.seats.get_mut(&seat).and_then(|entry| {
                            entry.input.pressed_buttons.press(key, button, x, y);
                            entry
                                .input
                                .keymap
                                .has_mod_state()
                                .then(|| entry.input.keymap.current_mods())
                        });
                        if let Some((mods, modifier_state)) = mod_sync {
                            state.push_event(
                                key.host_id,
                                WirePopupEvent::KeyboardModifiers {
                                    id: key.popup_id,
                                    mods,
                                    modifier_state,
                                },
                            );
                        }
                        state.push_event(
                            key.host_id,
                            WirePopupEvent::PointerButton {
                                id: key.popup_id,
                                seat,
                                serial,
                                button: mapped,
                                pressed: true,
                                x,
                                y,
                            },
                        );
                        state.broadcast_event_except(
                            key.host_id,
                            WirePopupEvent::OutsidePointerPress,
                        );
                    }
                    SeatPointerFocus::OnOtherSurface => {
                        state.broadcast_event(WirePopupEvent::OutsidePointerPress);
                    }
                    SeatPointerFocus::Outside => {}
                }
            } else {
                let captured = state
                    .seats
                    .get_mut(&seat)
                    .and_then(|entry| entry.input.pressed_buttons.release(button));
                let target = match (captured, focus) {
                    (Some((cap_key, _)), SeatPointerFocus::OnPopup { key, x, y })
                        if cap_key == key =>
                    {
                        Some((key, x, y))
                    }
                    // Release arriving after `wl_pointer.leave` (or after dragging onto another
                    // surface) still delivers to the popup holding the press capture.
                    (Some((cap_key, (cx, cy))), _) => Some((cap_key, cx, cy)),
                    (None, SeatPointerFocus::OnPopup { key, x, y }) => Some((key, x, y)),
                    (None, SeatPointerFocus::OnOtherSurface | SeatPointerFocus::Outside) => None,
                };
                if let Some((key, x, y)) = target {
                    state.push_event(
                        key.host_id,
                        WirePopupEvent::PointerButton {
                            id: key.popup_id,
                            seat,
                            serial,
                            button: mapped,
                            pressed: false,
                            x,
                            y,
                        },
                    );
                }
            }
        }
        wl_pointer::Event::Axis {
            axis: WEnum::Value(axis),
            value,
            ..
        } => {
            if let Some(axis) = pointer_axis(axis)
                && step_seat_axis(state, seat, pointer::Event::Axis { axis, value })
                && wl_pointer.version() < 5
            {
                flush_pointer_axis(state, seat, false);
            }
        }
        wl_pointer::Event::AxisSource {
            axis_source: WEnum::Value(source),
        } => {
            if let Some(source) = pointer_axis_source(source) {
                let _ = step_seat_axis(state, seat, pointer::Event::AxisSource(source));
            }
        }
        wl_pointer::Event::AxisDiscrete {
            axis: WEnum::Value(axis),
            discrete,
        } => {
            if let Some(axis) = pointer_axis(axis) {
                let _ =
                    step_seat_axis(state, seat, pointer::Event::AxisDiscrete { axis, discrete });
            }
        }
        wl_pointer::Event::AxisValue120 {
            axis: WEnum::Value(axis),
            value120,
        } => {
            if let Some(axis) = pointer_axis(axis) {
                let _ =
                    step_seat_axis(state, seat, pointer::Event::AxisValue120 { axis, value120 });
            }
        }
        wl_pointer::Event::AxisStop {
            axis: WEnum::Value(axis),
            ..
        } => {
            if let Some(axis) = pointer_axis(axis) {
                let _ = step_seat_axis(state, seat, pointer::Event::AxisStop { axis });
            }
        }
        wl_pointer::Event::Frame => flush_pointer_axis(state, seat, true),
        _ => {}
    }
}
