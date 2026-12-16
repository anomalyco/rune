use rune_core::linux_wayland::protocol::wl_pointer::{self, WlPointer};
use rune_core::linux_wayland::{Proxy, WEnum};

use super::super::dispatch::QueueState;
use super::super::types::{WirePopupEvent, WirePopupKey, WirePopupPhase};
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

fn is_popup_done(state: &QueueState, key: WirePopupKey) -> bool {
    state
        .staged
        .get(&key)
        .is_some_and(|s| s.phase == WirePopupPhase::Done)
}

fn sync_pointer_mods(state: &mut QueueState, seat: u32, key: WirePopupKey, force: bool) {
    let sync = state.seats.get_mut(&seat).and_then(|entry| {
        if !entry.input.keymap.has_mod_state() {
            return None;
        }
        let snap = entry.input.keymap.current_mods();
        if !force && !entry.input.pointer_needs_mod_sync(key, snap) {
            return None;
        }
        entry.input.note_pointer_mods_sent(key, snap);
        Some(snap)
    });
    if let Some((mods, modifier_state)) = sync {
        state.push_event(
            key.host_id,
            WirePopupEvent::KeyboardModifiers {
                id: key.popup_id,
                mods,
                modifier_state,
            },
        );
    }
}

/// Reconciles `PopupHost` hover after delivering a captured button event to `target_key` while the
/// seat's pointer focus is elsewhere. `PopupHost::route_pointer_button` updates host hover to the
/// event's popup, so without reconciliation `target_key` stays hover-wedged (and a sibling popup on
/// the same host loses hover).
fn reconcile_off_popup_hover(
    state: &mut QueueState,
    seat: u32,
    target_key: WirePopupKey,
    focus: SeatPointerFocus,
) {
    match focus {
        SeatPointerFocus::OnPopup { key, .. } if key == target_key => {}
        SeatPointerFocus::OnPopup { key: hover, x, y } if hover.host_id == target_key.host_id => {
            state.push_event(
                target_key.host_id,
                WirePopupEvent::PointerLeave {
                    id: target_key.popup_id,
                },
            );
            sync_pointer_mods(state, seat, hover, false);
            state.push_event(
                hover.host_id,
                WirePopupEvent::PointerEnter {
                    id: hover.popup_id,
                    x,
                    y,
                },
            );
        }
        SeatPointerFocus::OnPopup { .. }
        | SeatPointerFocus::OnOtherSurface
        | SeatPointerFocus::Outside => {
            state.push_event(
                target_key.host_id,
                WirePopupEvent::PointerLeave {
                    id: target_key.popup_id,
                },
            );
        }
    }
}

/// Flushes stale captured buttons on `seat` with synthetic releases (`serial: 0`) and reconciles
/// hover back to `focus` (e.g. when the same button is pressed again elsewhere after a lost
/// release over another client).
fn release_captured_buttons(state: &mut QueueState, seat: u32, focus: SeatPointerFocus) {
    let taken = state
        .seats
        .get_mut(&seat)
        .and_then(|entry| entry.input.pressed_buttons.take_all());
    let Some((cap_key, (cx, cy), buttons, len)) = taken else {
        return;
    };
    if is_popup_done(state, cap_key) {
        return;
    }
    for &btn in &buttons[..usize::from(len)] {
        state.push_event(
            cap_key.host_id,
            WirePopupEvent::PointerButton {
                id: cap_key.popup_id,
                seat,
                serial: 0,
                button: button_from_linux(btn),
                pressed: false,
                x: cx,
                y: cy,
            },
        );
    }
    reconcile_off_popup_hover(state, seat, cap_key, focus);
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
    let taken_on_reset = match event {
        PointerFocusEvent::Reset { .. } => {
            entry.input.clear_pointer_mods();
            entry.input.pressed_buttons.take_all()
        }
        PointerFocusEvent::PopupDestroyed { key } => {
            entry.input.clear_pointer_mods_for(key);
            entry.input.pressed_buttons.clear_popup(key);
            None
        }
        PointerFocusEvent::EnterPopup { key, x, y } => {
            entry.input.pressed_buttons.update_pos(key, x, y);
            None
        }
        PointerFocusEvent::Motion { x, y } => {
            if let SeatPointerFocus::OnPopup { key, .. } = entry.input.pointer_focus {
                entry.input.pressed_buttons.update_pos(key, x, y);
            }
            None
        }
        PointerFocusEvent::EnterOther
        | PointerFocusEvent::LeavePopup { .. }
        | PointerFocusEvent::LeaveOther => None,
    };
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
    let mut left_capture_owner = false;
    if matches!(event, PointerFocusEvent::Reset { emit_leave: true })
        && let Some((cap_key, (cx, cy), buttons, len)) = taken_on_reset
        && !is_popup_done(state, cap_key)
    {
        for &btn in &buttons[..usize::from(len)] {
            state.push_event(
                cap_key.host_id,
                WirePopupEvent::PointerButton {
                    id: cap_key.popup_id,
                    seat,
                    serial: 0,
                    button: button_from_linux(btn),
                    pressed: false,
                    x: cx,
                    y: cy,
                },
            );
        }
        state.push_event(
            cap_key.host_id,
            WirePopupEvent::PointerLeave {
                id: cap_key.popup_id,
            },
        );
        left_capture_owner = true;
    }
    for effect in queued {
        match effect {
            PointerFocusEffect::Leave(key) => {
                if let Some(entry) = state.seats.get_mut(&seat) {
                    entry.input.clear_pointer_mods_for(key);
                }
                if !(left_capture_owner
                    && matches!(taken_on_reset, Some((cap_key, ..)) if cap_key == key))
                {
                    state.push_event(
                        key.host_id,
                        WirePopupEvent::PointerLeave { id: key.popup_id },
                    );
                }
            }
            PointerFocusEffect::Enter { key, x, y } => {
                sync_pointer_mods(state, seat, key, false);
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
                sync_pointer_mods(state, seat, key, false);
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
            // Drop lingering capture owned by a popup that already received `xdg_popup.popup_done`
            // before its host calls `destroy_popup`, so a dead popup cannot swallow subsequent
            // clicks or releases.
            let done_owner = state
                .seats
                .get(&seat)
                .and_then(|e| e.input.pressed_buttons.owner())
                .map(|(k, _)| k)
                .filter(|&k| is_popup_done(state, k));
            if let Some(dead_key) = done_owner
                && let Some(entry) = state.seats.get_mut(&seat)
            {
                entry.input.pressed_buttons.clear_popup(dead_key);
            }
            let focus = state
                .seats
                .get(&seat)
                .map(|e| e.input.pointer_focus)
                .unwrap_or_default();
            if pressed {
                if let Some(entry) = state.seats.get_mut(&seat) {
                    entry.input.keymap.reset_compose();
                }
                let active_capture = state.seats.get(&seat).and_then(|e| {
                    let (cap_key, _) = e.input.pressed_buttons.owner()?;
                    Some((cap_key, e.input.pressed_buttons.contains(button)))
                });
                if let Some((cap_key, already_held)) = active_capture {
                    let on_owner =
                        matches!(focus, SeatPointerFocus::OnPopup { key, .. } if key == cap_key);
                    if !on_owner {
                        if already_held {
                            // The same physical button cannot press twice without a release: its
                            // prior release was lost off-popup (e.g. over another client). Flush
                            // the stale capture before routing this fresh press to `focus`.
                            release_captured_buttons(state, seat, focus);
                        } else if let Some((owner, (cx, cy))) = state
                            .seats
                            .get_mut(&seat)
                            .and_then(|e| e.input.pressed_buttons.press_captured(button))
                        {
                            // Chorded press while another button captures `owner`: keep routing to
                            // `owner` so two popups never capture simultaneously and an off-popup
                            // chord does not dismiss the popup mid-drag, then reconcile hover.
                            sync_pointer_mods(state, seat, owner, true);
                            state.push_event(
                                owner.host_id,
                                WirePopupEvent::PointerButton {
                                    id: owner.popup_id,
                                    seat,
                                    serial,
                                    button: mapped,
                                    pressed: true,
                                    x: cx,
                                    y: cy,
                                },
                            );
                            reconcile_off_popup_hover(state, seat, owner, focus);
                            return;
                        }
                    }
                }
                match focus {
                    SeatPointerFocus::OnPopup { key, x, y } => {
                        if !is_popup_done(state, key) {
                            if let Some(entry) = state.seats.get_mut(&seat) {
                                entry.input.pressed_buttons.press(key, button, x, y);
                            }
                            sync_pointer_mods(state, seat, key, true);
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
                    SeatPointerFocus::OnOtherSurface | SeatPointerFocus::Outside => {
                        state.broadcast_event(WirePopupEvent::OutsidePointerPress);
                    }
                }
            } else {
                let captured = state
                    .seats
                    .get_mut(&seat)
                    .and_then(|entry| entry.input.pressed_buttons.release(button));
                let (target, off_popup_capture) = match (captured, focus) {
                    (Some((cap_key, _)), SeatPointerFocus::OnPopup { key, x, y })
                        if cap_key == key =>
                    {
                        (Some((key, x, y)), false)
                    }
                    // Release arriving after `wl_pointer.leave` (or after dragging onto another
                    // surface) still delivers to the popup holding the press capture, followed by
                    // hover reconciliation so `PopupHost` does not wedge hover onto `cap_key`.
                    (Some((cap_key, (cx, cy))), _) => (Some((cap_key, cx, cy)), true),
                    (None, SeatPointerFocus::OnPopup { key, x, y }) => (Some((key, x, y)), false),
                    (None, SeatPointerFocus::OnOtherSurface | SeatPointerFocus::Outside) => {
                        (None, false)
                    }
                };
                if let Some((key, x, y)) = target {
                    sync_pointer_mods(state, seat, key, false);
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
                    if off_popup_capture {
                        reconcile_off_popup_hover(state, seat, key, focus);
                    }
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
