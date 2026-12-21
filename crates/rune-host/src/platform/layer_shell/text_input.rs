//! Wayland `zwp_text_input_v3` wire request execution for layer-shell overlays on the shared
//! seat router. The protocol state machine lives in `layer_shell_machine::text_input`.

use rune_wayland::wp::text_input::zv3::client::zwp_text_input_v3::{
    ContentHint, ContentPurpose, ZwpTextInputV3,
};

use super::super::layer_shell_machine::text_input::{self, Effect, Event};
use super::seat::SurfaceToken;
use super::{Input, SharedGlobals, State};
use crate::input::host_events::ImeStep;

pub(super) fn apply_wire(ti: &ZwpTextInputV3, effect: &Effect) -> bool {
    match effect {
        Effect::Enable => ti.enable(),
        Effect::Disable => ti.disable(),
        Effect::SetContentType(purpose) => {
            let (hint, purpose) = match purpose {
                crate::ImePurpose::Normal => (ContentHint::None, ContentPurpose::Normal),
                crate::ImePurpose::Password => (ContentHint::SensitiveData, ContentPurpose::Password),
                crate::ImePurpose::Terminal => (ContentHint::None, ContentPurpose::Terminal),
                _ => (ContentHint::None, ContentPurpose::Normal),
            };
            ti.set_content_type(hint, purpose);
        }
        Effect::SetCursorRectangle(rect) => {
            ti.set_cursor_rectangle(rect.x, rect.y, rect.width, rect.height);
        }
        Effect::Commit => ti.commit(),
        Effect::Ime(_) | Effect::ResetCompose => return false,
    }
    true
}

fn is_wire_effect(effect: &Effect) -> bool {
    matches!(
        effect,
        Effect::Enable
            | Effect::Disable
            | Effect::SetContentType(_)
            | Effect::SetCursorRectangle(_)
            | Effect::Commit
    )
}

impl State {
    /// Steps `text_input_state` and applies wire requests on the shared `zwp_text_input_v3` iff
    /// this surface still owns text-input focus on its seat.
    #[doc(hidden)] pub fn step_text_input(
        &mut self,
        globals: &SharedGlobals,
        token: SurfaceToken,
        event: Event,
    ) {
        let mut wire = Vec::new();
        for effect in text_input::step(&mut self.text_input_state, event) {
            if is_wire_effect(&effect) {
                wire.push(effect);
            } else {
                match effect {
                    Effect::Ime(ime) => self.input.push(Input::Ime(ime)),
                    Effect::ResetCompose => self.reset_compose(),
                    _ => {}
                }
            }
        }
        if !wire.is_empty() && let Some(seat) = self.text_input_seat {
            globals.apply_text_input_effects(token, seat, &wire);
        }
    }

    /// Steps `text_input_state` locally without emitting wire requests (used on routed leaves,
    /// where `SeatRouter` already dispatched `disable` + `commit` in protocol order when leaving
    /// to outside/foreign and intentionally suppressed them when another owned surface entered).
    #[doc(hidden)] pub fn step_text_input_local(&mut self, event: Event) {
        for effect in text_input::step(&mut self.text_input_state, event) {
            match effect {
                Effect::Ime(ime) => self.input.push(Input::Ime(ime)),
                Effect::ResetCompose => self.reset_compose(),
                _ => {}
            }
        }
    }

    /// Applies one host `ImeStep` on the shared `zwp_text_input_v3`, returning
    /// `(sent_wire, ime_event)` so the caller flushes only when wire requests were queued and
    /// routes any immediate `Ime::Enabled`/`Disabled` transition to the runtime.
    #[doc(hidden)] pub fn sync_text_input(
        &mut self,
        globals: &SharedGlobals,
        token: SurfaceToken,
        step: ImeStep,
    ) -> (bool, Option<crate::Ime>) {
        if !globals.has_text_input() {
            if step.cancel {
                self.reset_compose();
            }
            return (false, None);
        }
        let mut wire = Vec::new();
        let mut out_ime = None;
        for effect in text_input::step(&mut self.text_input_state, Event::Sync(step)) {
            if is_wire_effect(&effect) {
                wire.push(effect);
            } else {
                match effect {
                    Effect::Ime(ime) => out_ime = Some(ime),
                    Effect::ResetCompose => self.reset_compose(),
                    _ => {}
                }
            }
        }
        let sent = if !wire.is_empty() && let Some(seat) = self.text_input_seat {
            globals.apply_text_input_effects(token, seat, &wire)
        } else {
            false
        };
        (sent, out_ime)
    }

    /// Disables an active text input while the surface is hidden and draining its queue.
    /// Returns true when wire requests were queued and need a flush.
    #[doc(hidden)] pub fn drain_text_input(
        &mut self,
        globals: &SharedGlobals,
        token: SurfaceToken,
    ) -> bool {
        let mut wire = Vec::new();
        for effect in text_input::step(&mut self.text_input_state, Event::Drain) {
            if is_wire_effect(&effect) {
                wire.push(effect);
            }
        }
        if !wire.is_empty() && let Some(seat) = self.text_input_seat {
            globals.apply_text_input_effects(token, seat, &wire)
        } else {
            false
        }
    }

    /// Drops text-input protocol state when the connection died or proxies are tearing down.
    #[doc(hidden)] pub fn reset_text_input_gone(&mut self) {
        let effects = text_input::step(&mut self.text_input_state, Event::Gone);
        debug_assert!(effects.is_empty());
    }
}
