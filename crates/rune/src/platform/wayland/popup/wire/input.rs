//! Explicit per-seat Wayland `wl_pointer` and `wl_keyboard` focus machines and wire event routing
//! for `xdg_popup` surfaces.
//!
//! Reuses `layer_shell_machine::pointer` for button mapping, coordinate sanitization, and
//! per-frame scroll-axis accumulation (`value120`, `discrete`, continuous/finger, `axis_stop`),
//! and delegates keymap/modifier/key translation to [`super::keymap::SeatKeymap`].

mod keyboard;
mod pointer;

pub(super) use keyboard::{apply_keyboard_focus_event, handle_keyboard_event};
pub(super) use pointer::{apply_pointer_focus_event, handle_pointer_event};

use super::keymap::SeatKeymap;
use super::types::WirePopupKey;
use crate::machine::Effects;
use crate::platform::layer_shell_machine::pointer::State as PointerAxisState;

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
