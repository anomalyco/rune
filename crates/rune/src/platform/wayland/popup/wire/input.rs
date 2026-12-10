//! Explicit per-seat Wayland `wl_pointer` and `wl_keyboard` focus machines and wire event routing
//! for `xdg_popup` surfaces.
//!
//! Reuses `layer_shell_machine::pointer` for button mapping, coordinate sanitization, and
//! per-frame scroll-axis accumulation (`value120`, `discrete`, continuous/finger, `axis_stop`),
//! and delegates keymap/modifier/key translation to [`super::keymap::SeatKeymap`].

use wayland_client::protocol::wl_keyboard::{self, WlKeyboard};
use wayland_client::protocol::wl_pointer::{self, WlPointer};
use wayland_client::{Proxy, WEnum};

use super::dispatch::QueueState;
use super::keymap::SeatKeymap;
use super::types::{WireKeyEvent, WirePopupEvent, WirePopupKey};
use crate::machine::Effects;
use crate::platform::layer_shell_machine::pointer::{
    self, Axis, AxisSource, State as PointerAxisState, button_from_linux, clean_wire,
};

/// Explicit per-seat pointer focus state across popup and non-popup surfaces.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum SeatPointerFocus {
    /// Pointer is not over any known surface on this seat.
    #[default]
    Outside,
    /// Pointer is over `key`'s popup surface at surface-local logical coordinates `(x, y)`.
    OnPopup { key: WirePopupKey, x: f32, y: f32 },
    /// Pointer is over a non-popup surface (such as the parent toplevel); pressing a button here
    /// emits `OutsidePointerPress` for active hosts.
    OnOtherSurface,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum PointerFocusEvent {
    EnterPopup { key: WirePopupKey, x: f32, y: f32 },
    EnterOther,
    Motion { x: f32, y: f32 },
    LeavePopup { key: WirePopupKey },
    LeaveOther,
    Reset { emit_leave: bool },
    PopupDestroyed { key: WirePopupKey },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum PointerFocusEffect {
    Leave(WirePopupKey),
    Enter { key: WirePopupKey, x: f32, y: f32 },
    Motion { key: WirePopupKey, x: f32, y: f32 },
    ResetAxis,
}

pub(super) fn step_pointer_focus(
    state: &mut SeatPointerFocus,
    event: PointerFocusEvent,
) -> Effects<PointerFocusEffect> {
    match (*state, event) {
        (prev, PointerFocusEvent::EnterPopup { key, x, y }) => {
            *state = SeatPointerFocus::OnPopup { key, x, y };
            let mut out = Effects::one(PointerFocusEffect::ResetAxis);
            if let SeatPointerFocus::OnPopup { key: old, .. } = prev
                && old != key
            {
                out.push(PointerFocusEffect::Leave(old));
            }
            out.push(PointerFocusEffect::Enter { key, x, y });
            out
        }
        (SeatPointerFocus::OnPopup { key: old, .. }, PointerFocusEvent::EnterOther) => {
            *state = SeatPointerFocus::OnOtherSurface;
            Effects::two(
                PointerFocusEffect::ResetAxis,
                PointerFocusEffect::Leave(old),
            )
        }
        (_, PointerFocusEvent::EnterOther) => {
            *state = SeatPointerFocus::OnOtherSurface;
            Effects::none()
        }
        (SeatPointerFocus::OnPopup { key, .. }, PointerFocusEvent::Motion { x, y }) => {
            *state = SeatPointerFocus::OnPopup { key, x, y };
            Effects::one(PointerFocusEffect::Motion { key, x, y })
        }
        (SeatPointerFocus::OnPopup { key: cur, .. }, PointerFocusEvent::LeavePopup { key })
            if cur == key =>
        {
            *state = SeatPointerFocus::Outside;
            Effects::two(
                PointerFocusEffect::ResetAxis,
                PointerFocusEffect::Leave(cur),
            )
        }
        (SeatPointerFocus::OnOtherSurface, PointerFocusEvent::LeaveOther) => {
            *state = SeatPointerFocus::Outside;
            Effects::none()
        }
        (SeatPointerFocus::OnPopup { key, .. }, PointerFocusEvent::Reset { emit_leave }) => {
            *state = SeatPointerFocus::Outside;
            if emit_leave {
                Effects::two(
                    PointerFocusEffect::ResetAxis,
                    PointerFocusEffect::Leave(key),
                )
            } else {
                Effects::one(PointerFocusEffect::ResetAxis)
            }
        }
        (_, PointerFocusEvent::Reset { .. }) => {
            *state = SeatPointerFocus::Outside;
            Effects::one(PointerFocusEffect::ResetAxis)
        }
        (SeatPointerFocus::OnPopup { key: cur, .. }, PointerFocusEvent::PopupDestroyed { key })
            if cur == key =>
        {
            *state = SeatPointerFocus::Outside;
            Effects::one(PointerFocusEffect::ResetAxis)
        }
        _ => Effects::none(),
    }
}

/// Explicit per-seat keyboard focus state across popup surfaces.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum SeatKeyboardFocus {
    #[default]
    Outside,
    OnPopup {
        key: WirePopupKey,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum KeyboardFocusEvent {
    Enter(Option<WirePopupKey>),
    Leave(WirePopupKey),
    Reset { emit_leave: bool },
    PopupDestroyed(WirePopupKey),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum KeyboardFocusEffect {
    Focus { key: WirePopupKey, focused: bool },
}

pub(super) fn step_keyboard_focus(
    state: &mut SeatKeyboardFocus,
    event: KeyboardFocusEvent,
) -> Effects<KeyboardFocusEffect> {
    match (*state, event) {
        (SeatKeyboardFocus::OnPopup { key: old }, KeyboardFocusEvent::Enter(Some(new_key)))
            if old == new_key =>
        {
            Effects::none()
        }
        (SeatKeyboardFocus::OnPopup { key: old }, KeyboardFocusEvent::Enter(Some(new_key))) => {
            *state = SeatKeyboardFocus::OnPopup { key: new_key };
            Effects::two(
                KeyboardFocusEffect::Focus {
                    key: old,
                    focused: false,
                },
                KeyboardFocusEffect::Focus {
                    key: new_key,
                    focused: true,
                },
            )
        }
        (SeatKeyboardFocus::Outside, KeyboardFocusEvent::Enter(Some(new_key))) => {
            *state = SeatKeyboardFocus::OnPopup { key: new_key };
            Effects::one(KeyboardFocusEffect::Focus {
                key: new_key,
                focused: true,
            })
        }
        (SeatKeyboardFocus::OnPopup { key: old }, KeyboardFocusEvent::Enter(None)) => {
            *state = SeatKeyboardFocus::Outside;
            Effects::one(KeyboardFocusEffect::Focus {
                key: old,
                focused: false,
            })
        }
        (SeatKeyboardFocus::OnPopup { key: cur }, KeyboardFocusEvent::Leave(key)) if cur == key => {
            *state = SeatKeyboardFocus::Outside;
            Effects::one(KeyboardFocusEffect::Focus {
                key: cur,
                focused: false,
            })
        }
        (SeatKeyboardFocus::OnPopup { key }, KeyboardFocusEvent::Reset { emit_leave }) => {
            *state = SeatKeyboardFocus::Outside;
            if emit_leave {
                Effects::one(KeyboardFocusEffect::Focus {
                    key,
                    focused: false,
                })
            } else {
                Effects::none()
            }
        }
        (SeatKeyboardFocus::OnPopup { key: cur }, KeyboardFocusEvent::PopupDestroyed(key))
            if cur == key =>
        {
            *state = SeatKeyboardFocus::Outside;
            Effects::none()
        }
        _ => Effects::none(),
    }
}

const MAX_HELD_POINTER_BUTTONS: usize = 8;

/// Explicit stack-allocated press-capture state per seat (zero heap allocations) so a
/// `wl_pointer.button(Released)` delivered after `wl_pointer.leave` still releases the popup
/// whose `RuntimeCore` received the press instead of leaving pointer capture stuck.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum SeatPressedButtons {
    #[default]
    None,
    Held {
        key: WirePopupKey,
        last_pos: (f32, f32),
        buttons: [u32; MAX_HELD_POINTER_BUTTONS],
        len: u8,
    },
}

impl SeatPressedButtons {
    fn press(&mut self, key: WirePopupKey, button: u32, x: f32, y: f32) {
        match self {
            Self::Held {
                key: cur,
                last_pos,
                buttons,
                len,
            } if *cur == key => {
                *last_pos = (x, y);
                let count = usize::from(*len);
                if !buttons[..count].contains(&button) && count < MAX_HELD_POINTER_BUTTONS {
                    buttons[count] = button;
                    *len += 1;
                }
            }
            _ => {
                let mut buttons = [0u32; MAX_HELD_POINTER_BUTTONS];
                buttons[0] = button;
                *self = Self::Held {
                    key,
                    last_pos: (x, y),
                    buttons,
                    len: 1,
                };
            }
        }
    }

    fn update_pos(&mut self, key: WirePopupKey, x: f32, y: f32) {
        if let Self::Held {
            key: cur, last_pos, ..
        } = self
            && *cur == key
        {
            *last_pos = (x, y);
        }
    }

    fn release(&mut self, button: u32) -> Option<(WirePopupKey, (f32, f32))> {
        let Self::Held {
            key,
            last_pos,
            buttons,
            len,
        } = self
        else {
            return None;
        };
        let count = usize::from(*len);
        let pos = buttons[..count].iter().position(|&b| b == button)?;
        let target = (*key, *last_pos);
        let next_len = count - 1;
        buttons.swap(pos, next_len);
        buttons[next_len] = 0;
        if next_len == 0 {
            *self = Self::None;
        } else {
            *len = next_len as u8;
        }
        Some(target)
    }

    fn clear_popup(&mut self, dead: WirePopupKey) {
        if let Self::Held { key, .. } = *self
            && key == dead
        {
            *self = Self::None;
        }
    }

    fn clear_all(&mut self) {
        *self = Self::None;
    }
}

/// Per-seat pointer/keyboard focus, held-button capture, wheel axis accumulator, and lazy XKB
/// translation state.
#[derive(Default)]
pub(super) struct SeatInputState {
    pub(super) pointer_focus: SeatPointerFocus,
    pub(super) pressed_buttons: SeatPressedButtons,
    pub(super) pointer_axis: PointerAxisState,
    pub(super) keyboard_focus: SeatKeyboardFocus,
    pub(super) keymap: SeatKeymap,
}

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

pub(super) fn apply_pointer_focus_event(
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

pub(super) fn apply_keyboard_focus_event(
    state: &mut QueueState,
    seat: u32,
    event: KeyboardFocusEvent,
) {
    let Some(entry) = state.seats.get_mut(&seat) else {
        return;
    };
    let effects = step_keyboard_focus(&mut entry.input.keyboard_focus, event);
    let sync_mods = entry
        .input
        .keymap
        .has_mod_state()
        .then(|| entry.input.keymap.current_mods());
    for effect in effects {
        let KeyboardFocusEffect::Focus { key, focused } = effect;
        state.push_event(
            key.host_id,
            WirePopupEvent::KeyboardFocus {
                id: key.popup_id,
                focused,
            },
        );
        if focused && let Some((mods, modifier_state)) = sync_mods {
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
}

pub(super) fn handle_pointer_event(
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

pub(super) fn handle_keyboard_event(
    state: &mut QueueState,
    _: &WlKeyboard,
    seat: u32,
    event: wl_keyboard::Event,
) {
    match event {
        wl_keyboard::Event::Keymap {
            format: WEnum::Value(wl_keyboard::KeymapFormat::XkbV1),
            fd,
            size,
        } => {
            if let Some(entry) = state.seats.get_mut(&seat) {
                entry.input.keymap.apply_keymap_fd(fd, size);
            }
        }
        wl_keyboard::Event::Keymap { fd, .. } => {
            drop(fd);
            if let Some(entry) = state.seats.get_mut(&seat) {
                entry.input.keymap.clear_xkb();
            }
        }
        wl_keyboard::Event::Enter { surface, .. } => {
            let sid = surface.id().protocol_id();
            let next = state.surface_to_popup.get(&sid).copied();
            apply_keyboard_focus_event(state, seat, KeyboardFocusEvent::Enter(next));
        }
        wl_keyboard::Event::Leave { surface, .. } => {
            let sid = surface.id().protocol_id();
            if let Some(&key) = state.surface_to_popup.get(&sid) {
                apply_keyboard_focus_event(state, seat, KeyboardFocusEvent::Leave(key));
            }
        }
        wl_keyboard::Event::Modifiers {
            mods_depressed,
            mods_latched,
            mods_locked,
            group,
            ..
        } => {
            let note = state.seats.get_mut(&seat).and_then(|entry| {
                entry.input.keymap.apply_modifiers(
                    mods_depressed,
                    mods_latched,
                    mods_locked,
                    group,
                );
                match entry.input.keyboard_focus {
                    SeatKeyboardFocus::OnPopup { key } => {
                        let (mods, modifier_state) = entry.input.keymap.current_mods();
                        Some((key, mods, modifier_state))
                    }
                    SeatKeyboardFocus::Outside => None,
                }
            });
            if let Some((key, mods, modifier_state)) = note {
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
        wl_keyboard::Event::Key {
            serial,
            key: raw_key,
            state: WEnum::Value(key_state),
            ..
        } => {
            let (pressed, repeat) = match key_state {
                wl_keyboard::KeyState::Pressed => (true, false),
                wl_keyboard::KeyState::Released => (false, false),
                wl_keyboard::KeyState::Repeated => (true, true),
                _ => return,
            };
            let payload = state.seats.get(&seat).and_then(|entry| {
                let SeatKeyboardFocus::OnPopup { key: focused } = entry.input.keyboard_focus else {
                    return None;
                };
                Some((focused, entry.input.keymap.translate_key(raw_key, pressed)))
            });
            if let Some((focused, t)) = payload {
                state.push_event(
                    focused.host_id,
                    WirePopupEvent::KeyboardKey(Box::new(WireKeyEvent {
                        id: focused.popup_id,
                        seat,
                        serial,
                        physical: t.physical,
                        logical: t.logical,
                        text: t.text,
                        consumed_mods: t.consumed_mods,
                        logical_modifier: t.logical_modifier,
                        mods: t.mods,
                        modifier_state: t.modifier_state,
                        pressed,
                        repeat,
                    })),
                );
            }
        }
        _ => {}
    }
}
