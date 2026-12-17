use rune_core::linux_wayland::protocol::wl_keyboard::{self, WlKeyboard};
use rune_core::linux_wayland::{Proxy, WEnum};

use super::super::dispatch::QueueState;
use super::super::types::{WireKeyEvent, WirePopupEvent};
use super::{KeyboardFocusEffect, KeyboardFocusEvent, SeatKeyboardFocus, step_keyboard_focus};

fn sync_active_keyboard_mods(state: &mut QueueState, seat: u32) {
    let note = state.seats.get_mut(&seat).and_then(|entry| {
        if !entry.input.keymap.has_mod_state() {
            return None;
        }
        let key = entry.input.keyboard_focus.active_popup()?;
        let snap = entry.input.keymap.current_mods();
        entry
            .input
            .note_keyboard_mods(key, snap)
            .then_some((key, snap))
    });
    if let Some((key, (mods, modifier_state))) = note {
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

pub(in super::super) fn apply_keyboard_focus_event(
    state: &mut QueueState,
    seat: u32,
    event: KeyboardFocusEvent,
) {
    let Some(entry) = state.seats.get_mut(&seat) else {
        return;
    };
    let prev_focus = entry.input.keyboard_focus;
    let prev_active = prev_focus.active_popup();
    let effects = step_keyboard_focus(&mut entry.input.keyboard_focus, event);
    let next_focus = entry.input.keyboard_focus;
    if prev_active != next_focus.active_popup()
        || matches!(
            event,
            KeyboardFocusEvent::EnterPopup { .. }
                | KeyboardFocusEvent::EnterNonPopup { .. }
                | KeyboardFocusEvent::LeavePopup { .. }
                | KeyboardFocusEvent::LeaveNonPopup { .. }
                | KeyboardFocusEvent::Reset { .. }
        )
        || (matches!(event, KeyboardFocusEvent::PopupDestroyed(_)) && prev_focus != next_focus)
    {
        entry.input.keymap.reset_compose();
    }
    if matches!(next_focus, SeatKeyboardFocus::Outside) {
        entry.input.keymap.clear_pending_modifiers();
    }
    if let KeyboardFocusEvent::PopupDestroyed(dead) = event {
        entry.input.clear_mods_for_popup(dead);
    }
    if matches!(event, KeyboardFocusEvent::Reset { .. }) {
        entry.input.clear_keyboard_mods();
    }
    let sync_mods = entry
        .input
        .keymap
        .has_mod_state()
        .then(|| entry.input.keymap.current_mods());
    for effect in effects {
        let KeyboardFocusEffect::Focus { key, focused } = effect;
        if let Some(entry) = state.seats.get_mut(&seat) {
            if focused {
                if let Some(snap) = sync_mods {
                    entry.input.set_keyboard_mods(key, snap);
                } else {
                    entry.input.clear_keyboard_mods();
                }
            } else {
                entry.input.clear_keyboard_mods_for(key);
            }
        }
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
            sync_active_keyboard_mods(state, seat);
        }
        wl_keyboard::Event::Keymap { fd, .. } => {
            drop(fd);
            if let Some(entry) = state.seats.get_mut(&seat) {
                entry.input.keymap.clear_xkb();
            }
            sync_active_keyboard_mods(state, seat);
        }
        wl_keyboard::Event::Enter { surface, keys, .. } => {
            if let Some(entry) = state.seats.get_mut(&seat) {
                entry.input.keymap.note_entered_keys(&keys);
            }
            let sid = surface.id().protocol_id();
            if let Some(&key) = state.surface_to_popup.get(&sid) {
                apply_keyboard_focus_event(state, seat, KeyboardFocusEvent::EnterPopup { key });
            } else {
                let routed = state.routed_grab_for(seat, sid);
                apply_keyboard_focus_event(
                    state,
                    seat,
                    KeyboardFocusEvent::EnterNonPopup {
                        surface: sid,
                        routed,
                    },
                );
            }
            sync_active_keyboard_mods(state, seat);
        }
        wl_keyboard::Event::Leave { surface, .. } => {
            let sid = surface.id().protocol_id();
            if let Some(&key) = state.surface_to_popup.get(&sid) {
                apply_keyboard_focus_event(state, seat, KeyboardFocusEvent::LeavePopup { key });
            } else {
                apply_keyboard_focus_event(
                    state,
                    seat,
                    KeyboardFocusEvent::LeaveNonPopup { surface: sid },
                );
            }
        }
        wl_keyboard::Event::Modifiers {
            mods_depressed,
            mods_latched,
            mods_locked,
            group,
            ..
        } => {
            if state.seats.get(&seat).is_some_and(|e| {
                matches!(
                    e.input.keyboard_focus,
                    SeatKeyboardFocus::PendingNonPopupLeave { .. }
                )
            }) {
                apply_keyboard_focus_event(state, seat, KeyboardFocusEvent::FlushPendingLeave);
            }
            if let Some(entry) = state.seats.get_mut(&seat) {
                entry.input.keymap.apply_modifiers(
                    mods_depressed,
                    mods_latched,
                    mods_locked,
                    group,
                );
            }
            sync_active_keyboard_mods(state, seat);
        }
        wl_keyboard::Event::Key {
            serial,
            key: raw_key,
            state: WEnum::Value(key_state),
            ..
        } => {
            if state.seats.get(&seat).is_some_and(|e| {
                matches!(
                    e.input.keyboard_focus,
                    SeatKeyboardFocus::PendingNonPopupLeave { .. }
                )
            }) {
                apply_keyboard_focus_event(state, seat, KeyboardFocusEvent::FlushPendingLeave);
            }
            let (pressed, repeat) = match key_state {
                wl_keyboard::KeyState::Pressed => (true, false),
                wl_keyboard::KeyState::Released => (false, false),
                wl_keyboard::KeyState::Repeated => (true, true),
                _ => return,
            };
            let payload = state.seats.get_mut(&seat).and_then(|entry| {
                let focused = entry.input.keyboard_focus.active_popup()?;
                let routed_surface = entry
                    .input
                    .keyboard_focus
                    .routed_non_popup()
                    .map(|(s, _)| s);
                let translated = entry.input.keymap.translate_key(raw_key, pressed, repeat);
                let snap = (translated.mods, translated.modifier_state);
                let mod_sync = (entry.input.keymap.has_mod_state()
                    && entry.input.note_keyboard_mods(focused, snap))
                .then_some(snap);
                Some((focused, routed_surface, mod_sync, translated))
            });
            if let Some((focused, routed_surface, mod_sync, t)) = payload {
                if let Some((mods, modifier_state)) = mod_sync {
                    state.push_event(
                        focused.host_id,
                        WirePopupEvent::KeyboardModifiers {
                            id: focused.popup_id,
                            mods,
                            modifier_state,
                        },
                    );
                }
                if pressed && let Some(parent_surface) = routed_surface {
                    state
                        .key_suppressor
                        .note_routed_press(parent_surface, raw_key);
                }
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
