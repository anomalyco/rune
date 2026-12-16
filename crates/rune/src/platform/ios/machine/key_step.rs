//! Hardware-key arms of the iOS host state machine.
use crate::machine::Effects;

use super::super::keys::{self, RepeatEffect, RepeatEvent};
use super::detach::ensure_link_running;
use super::{Effect, Event, State, Surface};

pub(super) fn step_key(state: &mut State, event: Event, effects: &mut Effects<Effect>) {
    match event {
        Event::KeyDown(raw) => {
            if !state.can_draw() {
                return;
            }
            let mods = keys::map_mods(raw.modifier_flags);
            let ignore_alt = keys::option_as_alt_applies(
                state.option_as_alt,
                mods,
                raw.modifier_flags,
                state.held_keys.held_alt(),
            );
            let Some(mapped) = keys::map_ui_key_with_option_as_alt(&raw, true, ignore_alt) else {
                return;
            };
            state.held_keys.press(raw.hid_usage, mapped.mods);
            state.last_mods = mapped.mods;
            state.last_mod_state = mapped.modifier_state;
            state.last_modifier_flags = if mods.alt { raw.modifier_flags } else { 0 };
            let repeat_fx = keys::step_repeat(
                &mut state.repeat_seq,
                &mut state.key_repeat,
                RepeatEvent::Press(mapped.clone()),
            );
            effects.push(Effect::Key {
                key: mapped,
                pressed: true,
                repeat: false,
            });
            for rfx in repeat_fx {
                if let RepeatEffect::Schedule { attempt, secs } = rfx {
                    effects.push(Effect::ScheduleKeyRepeat { attempt, secs });
                }
            }
            ensure_link_running(state, effects);
        }
        Event::KeyChanged(raw) => {
            if !state.can_draw() {
                return;
            }
            let mods = keys::map_mods(raw.modifier_flags);
            let modifier_state = keys::map_key_modifier_state(raw.modifier_flags);
            state.last_modifier_flags = if mods.alt { raw.modifier_flags } else { 0 };
            if mods != state.last_mods || modifier_state != state.last_mod_state {
                state.last_mods = mods;
                state.last_mod_state = modifier_state;
                state.held_keys.note_mods(mods);
                let _ = keys::step_repeat(
                    &mut state.repeat_seq,
                    &mut state.key_repeat,
                    RepeatEvent::ModifiersChanged(mods),
                );
                effects.push(Effect::ModifiersChanged {
                    mods,
                    modifier_state,
                });
                ensure_link_running(state, effects);
            }
        }
        Event::KeyUp(raw) => {
            let mods = keys::map_mods(raw.modifier_flags);
            let ignore_alt = keys::option_as_alt_applies(
                state.option_as_alt,
                mods,
                raw.modifier_flags,
                state.held_keys.held_alt(),
            );
            let Some(mapped) = keys::map_ui_key_with_option_as_alt(&raw, false, ignore_alt) else {
                return;
            };
            state.held_keys.release(raw.hid_usage, mapped.mods);
            state.last_mods = mapped.mods;
            state.last_mod_state = mapped.modifier_state;
            state.last_modifier_flags = if mods.alt { raw.modifier_flags } else { 0 };
            let _ = keys::step_repeat(
                &mut state.repeat_seq,
                &mut state.key_repeat,
                RepeatEvent::Release(mapped.clone()),
            );
            if matches!(state.surface, Surface::Attached { .. }) {
                effects.push(Effect::Key {
                    key: mapped,
                    pressed: false,
                    repeat: false,
                });
                ensure_link_running(state, effects);
            }
        }
        Event::KeyRepeatTimer(attempt) => {
            if !state.can_draw() {
                let _ = keys::step_repeat(
                    &mut state.repeat_seq,
                    &mut state.key_repeat,
                    RepeatEvent::Cancel,
                );
                return;
            }
            let repeat_fx = keys::step_repeat(
                &mut state.repeat_seq,
                &mut state.key_repeat,
                RepeatEvent::Timer(attempt),
            );
            let mut emitted = false;
            for rfx in repeat_fx {
                match rfx {
                    RepeatEffect::EmitRepeat(key) => {
                        effects.push(Effect::Key {
                            key,
                            pressed: true,
                            repeat: true,
                        });
                        emitted = true;
                    }
                    RepeatEffect::Schedule { attempt, secs } => {
                        effects.push(Effect::ScheduleKeyRepeat { attempt, secs });
                    }
                }
            }
            if emitted {
                ensure_link_running(state, effects);
            }
        }
        _ => {}
    }
}
