use wayland_client::protocol::wl_keyboard::{self, WlKeyboard};
use wayland_client::{Proxy, WEnum};

use super::super::dispatch::QueueState;
use super::super::types::{WireKeyEvent, WirePopupEvent};
use super::{KeyboardFocusEffect, KeyboardFocusEvent, SeatKeyboardFocus, step_keyboard_focus};

pub(in super::super) fn apply_keyboard_focus_event(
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

pub(in super::super) fn handle_keyboard_event(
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
