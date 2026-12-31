//! Explicit per-seat Wayland `wl_pointer`, `wl_keyboard`, and `wl_touch` focus machines and wire
//! event routing for `xdg_popup` surfaces.
//!
//! Reuses `layer_shell_machine::pointer` for button mapping, coordinate sanitization, and
//! per-frame scroll-axis accumulation (`value120`, `discrete`, continuous/finger, `axis_stop`),
//! and delegates keymap/modifier/key translation to [`super::keymap::SeatKeymap`].

#[doc(hidden)] pub mod keyboard;
#[doc(hidden)] pub mod pointer;
#[doc(hidden)] pub mod touch;

#[doc(hidden)] pub use keyboard::{apply_keyboard_focus_event, handle_keyboard_event};
#[doc(hidden)] pub use pointer::{apply_pointer_focus_event, handle_pointer_event};
#[doc(hidden)] pub use touch::{
    ActiveTouchPoint, MAX_ACTIVE_TOUCH_POINTS, SeatTouchPoints, apply_touch_reset,
    clear_touch_for_popup, handle_touch_event, seat_touch_id,
};

use rune_core::fx::FxHashMap;

use super::keymap::SeatKeymap;
use super::types::WirePopupKey;
use crate::machine::Effects;
use crate::platform::layer_shell_machine::pointer::State as PointerAxisState;
use crate::{KeyModifierState, Mods};

#[doc(hidden)] pub type ModSnapshot = (Mods, KeyModifierState);

/// Explicit per-seat pointer focus state across popup and non-popup surfaces.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[doc(hidden)] pub enum SeatPointerFocus {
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
#[doc(hidden)] pub enum PointerFocusEvent {
    EnterPopup { key: WirePopupKey, x: f32, y: f32 },
    EnterOther,
    Motion { x: f32, y: f32 },
    LeavePopup { key: WirePopupKey },
    LeaveOther,
    Reset { emit_leave: bool },
    PopupDestroyed { key: WirePopupKey },
}

#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum PointerFocusEffect {
    Leave(WirePopupKey),
    Enter { key: WirePopupKey, x: f32, y: f32 },
    Motion { key: WirePopupKey, x: f32, y: f32 },
    ResetAxis,
}

#[doc(hidden)] pub fn step_pointer_focus(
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

/// Explicit per-seat keyboard focus state across popup and parent non-popup surfaces.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum SeatKeyboardFocus {
    /// Keyboard is not entered on any popup surface or tracked non-popup surface.
    #[default]
    Outside,
    /// Compositor explicitly entered a popup `wl_surface`.
    OnPopup { key: WirePopupKey },
    /// Compositor entered a non-popup surface (such as the parent toplevel). When `routed` is
    /// `Some(key)`, Hyprland-style grabbing fallback routes keys and modifiers to `key`.
    OnNonPopup {
        surface: u32,
        routed: Option<WirePopupKey>,
    },
    /// Non-popup surface received `wl_keyboard.leave` while `routed` was active; held briefly
    /// within the dispatch batch so a same-batch KWin `leave(parent) -> enter(popup)` avoids a
    /// spurious blur, then flushed to `Outside` + `Focus(routed, false)` if no popup enter follows.
    PendingNonPopupLeave { surface: u32, routed: WirePopupKey },
}

impl SeatKeyboardFocus {
    /// Popup currently receiving keyboard keys/modifiers on this seat, if any.
    #[doc(hidden)] pub const fn active_popup(self) -> Option<WirePopupKey> {
        match self {
            Self::OnPopup { key }
            | Self::OnNonPopup {
                routed: Some(key), ..
            } => Some(key),
            Self::Outside
            | Self::OnNonPopup { routed: None, .. }
            | Self::PendingNonPopupLeave { .. } => None,
        }
    }

    /// Parent non-popup surface ID and routed popup when using Hyprland-style grab routing.
    #[doc(hidden)] pub const fn routed_non_popup(self) -> Option<(u32, WirePopupKey)> {
        match self {
            Self::OnNonPopup {
                surface,
                routed: Some(key),
            } => Some((surface, key)),
            _ => None,
        }
    }

    /// Popup that currently believes it holds keyboard focus (including held `PendingNonPopupLeave`).
    #[doc(hidden)] pub const fn focused_popup(self) -> Option<WirePopupKey> {
        match self {
            Self::OnPopup { key }
            | Self::OnNonPopup {
                routed: Some(key), ..
            }
            | Self::PendingNonPopupLeave { routed: key, .. } => Some(key),
            Self::Outside | Self::OnNonPopup { routed: None, .. } => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum KeyboardFocusEvent {
    EnterPopup {
        key: WirePopupKey,
    },
    EnterNonPopup {
        surface: u32,
        routed: Option<WirePopupKey>,
    },
    LeavePopup {
        key: WirePopupKey,
    },
    LeaveNonPopup {
        surface: u32,
    },
    ReconcileGrab {
        routed: Option<WirePopupKey>,
    },
    FlushPendingLeave,
    Reset {
        emit_leave: bool,
    },
    PopupDestroyed(WirePopupKey),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum KeyboardFocusEffect {
    Focus { key: WirePopupKey, focused: bool },
}

#[doc(hidden)] pub fn focus_transition(
    prev: Option<WirePopupKey>,
    next: Option<WirePopupKey>,
) -> Effects<KeyboardFocusEffect> {
    match (prev, next) {
        (Some(old), Some(new)) if old == new => Effects::none(),
        (Some(old), Some(new)) => Effects::two(
            KeyboardFocusEffect::Focus {
                key: old,
                focused: false,
            },
            KeyboardFocusEffect::Focus {
                key: new,
                focused: true,
            },
        ),
        (None, Some(new)) => Effects::one(KeyboardFocusEffect::Focus {
            key: new,
            focused: true,
        }),
        (Some(old), None) => Effects::one(KeyboardFocusEffect::Focus {
            key: old,
            focused: false,
        }),
        (None, None) => Effects::none(),
    }
}

#[doc(hidden)] pub fn step_keyboard_focus(
    state: &mut SeatKeyboardFocus,
    event: KeyboardFocusEvent,
) -> Effects<KeyboardFocusEffect> {
    match event {
        KeyboardFocusEvent::EnterPopup { key: new_key } => {
            let prev = state.focused_popup();
            *state = SeatKeyboardFocus::OnPopup { key: new_key };
            focus_transition(prev, Some(new_key))
        }
        KeyboardFocusEvent::EnterNonPopup { surface, routed } => {
            let prev = state.focused_popup();
            *state = SeatKeyboardFocus::OnNonPopup { surface, routed };
            focus_transition(prev, routed)
        }
        KeyboardFocusEvent::LeavePopup { key } => {
            if matches!(*state, SeatKeyboardFocus::OnPopup { key: cur } if cur == key) {
                *state = SeatKeyboardFocus::Outside;
                Effects::one(KeyboardFocusEffect::Focus {
                    key,
                    focused: false,
                })
            } else {
                Effects::none()
            }
        }
        KeyboardFocusEvent::LeaveNonPopup { surface } => match *state {
            SeatKeyboardFocus::OnNonPopup {
                surface: cur,
                routed: Some(key),
            } if cur == surface => {
                *state = SeatKeyboardFocus::PendingNonPopupLeave {
                    surface: cur,
                    routed: key,
                };
                Effects::none()
            }
            SeatKeyboardFocus::OnNonPopup {
                surface: cur,
                routed: None,
            } if cur == surface => {
                *state = SeatKeyboardFocus::Outside;
                Effects::none()
            }
            _ => Effects::none(),
        },
        KeyboardFocusEvent::ReconcileGrab { routed } => match *state {
            SeatKeyboardFocus::OnNonPopup {
                surface,
                routed: prev,
            } => {
                *state = SeatKeyboardFocus::OnNonPopup { surface, routed };
                focus_transition(prev, routed)
            }
            SeatKeyboardFocus::PendingNonPopupLeave { routed: prev, .. }
                if routed != Some(prev) =>
            {
                *state = SeatKeyboardFocus::Outside;
                Effects::one(KeyboardFocusEffect::Focus {
                    key: prev,
                    focused: false,
                })
            }
            _ => Effects::none(),
        },
        KeyboardFocusEvent::FlushPendingLeave => match *state {
            SeatKeyboardFocus::PendingNonPopupLeave { routed, .. } => {
                *state = SeatKeyboardFocus::Outside;
                Effects::one(KeyboardFocusEffect::Focus {
                    key: routed,
                    focused: false,
                })
            }
            _ => Effects::none(),
        },
        KeyboardFocusEvent::Reset { emit_leave } => {
            let prev = state.focused_popup();
            *state = SeatKeyboardFocus::Outside;
            if emit_leave {
                focus_transition(prev, None)
            } else {
                Effects::none()
            }
        }
        KeyboardFocusEvent::PopupDestroyed(dead) => match *state {
            SeatKeyboardFocus::OnPopup { key } if key == dead => {
                *state = SeatKeyboardFocus::Outside;
                Effects::none()
            }
            SeatKeyboardFocus::OnNonPopup {
                surface,
                routed: Some(key),
            } if key == dead => {
                *state = SeatKeyboardFocus::OnNonPopup {
                    surface,
                    routed: None,
                };
                Effects::none()
            }
            SeatKeyboardFocus::PendingNonPopupLeave { routed, .. } if routed == dead => {
                *state = SeatKeyboardFocus::Outside;
                Effects::none()
            }
            _ => Effects::none(),
        },
    }
}

#[doc(hidden)] pub const MAX_SUPPRESSED_KEYS: usize = 64;

/// Explicit two-stage lifecycle for one `(parent_surface_id, raw_key)` key press consumed by a
/// Hyprland-style grabbing popup so parent windows drop routed presses, client-side repeats, and
/// post-dismiss releases without leaking or swallowing pre-existing held keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum SuppressedKeyStage {
    /// Wire `wl_keyboard.key(Pressed)` was routed to a popup; awaiting the matching parent
    /// `WindowEvent::KeyboardInput` (even if the popup already dismissed on press).
    WireRouted,
    /// Parent `WindowEvent::KeyboardInput(Pressed)` was suppressed; now suppressing client-side
    /// repeats and awaiting the matching parent `Released`.
    ParentHeld { wire_seen: bool },
}

/// Tracks `(parent_surface_id, raw_key)` keys consumed by grabbing popups while the compositor
/// leaves `wl_keyboard` entered on the parent toplevel.
#[derive(Default)]
#[doc(hidden)] pub struct ParentKeySuppressor {
    #[doc(hidden)] pub entries: FxHashMap<(u32, u32), SuppressedKeyStage>,
}

impl ParentKeySuppressor {
    #[doc(hidden)] pub fn has_active(&self) -> bool {
        !self.entries.is_empty()
    }

    /// Stage 1: records a wire `wl_keyboard.key(Pressed)` routed to a popup on `surface_id`.
    #[doc(hidden)] pub fn note_routed_press(&mut self, surface_id: u32, raw_key: u32) {
        let key = (surface_id, raw_key);
        if let Some(stage) = self.entries.get_mut(&key) {
            if let SuppressedKeyStage::ParentHeld { wire_seen } = stage
                && !*wire_seen
            {
                *wire_seen = true;
            }
            return;
        }
        if self.entries.len() < MAX_SUPPRESSED_KEYS {
            self.entries.insert(key, SuppressedKeyStage::WireRouted);
        }
    }

    /// Stage 2: decides whether a parent window `KeyboardInput` must be suppressed, advancing
    /// `WireRouted -> ParentHeld` on press, suppressing client-side repeats, and releasing cleanly
    /// on `Released` (even after the popup closed).
    #[doc(hidden)] pub fn consume_parent_key(
        &mut self,
        surface_id: u32,
        raw_key: Option<u32>,
        pressed: bool,
        repeat: bool,
        all_focused_routed: bool,
    ) -> bool {
        let Some(code) = raw_key else {
            return pressed && !repeat && all_focused_routed;
        };
        let key = (surface_id, code);
        match (pressed, repeat) {
            (true, false) => {
                if let Some(stage) = self.entries.get_mut(&key) {
                    *stage = SuppressedKeyStage::ParentHeld { wire_seen: true };
                    true
                } else if all_focused_routed {
                    if self.entries.len() < MAX_SUPPRESSED_KEYS {
                        self.entries
                            .insert(key, SuppressedKeyStage::ParentHeld { wire_seen: false });
                    }
                    true
                } else {
                    false
                }
            }
            // Never insert a suppression entry on client-side repeat: a key pressed BEFORE the
            // grab opened must keep receiving its repeats and final release on the parent.
            (true, true) => self.entries.contains_key(&key),
            (false, _) => self.entries.remove(&key).is_some(),
        }
    }

    #[doc(hidden)] pub fn clear_surface(&mut self, surface_id: u32) {
        self.entries.retain(|&(sid, _), _| sid != surface_id);
    }

    #[doc(hidden)] pub fn clear_all(&mut self) {
        self.entries.clear();
    }
}

#[doc(hidden)] pub const MAX_HELD_POINTER_BUTTONS: usize = 8;

/// Explicit stack-allocated press-capture state per seat (zero heap allocations) so a
/// `wl_pointer.button(Released)` delivered after `wl_pointer.leave` still releases the popup
/// whose `RuntimeCore` received the press instead of leaving pointer capture stuck.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[doc(hidden)] pub enum SeatPressedButtons {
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
    #[doc(hidden)] pub fn press(&mut self, key: WirePopupKey, button: u32, x: f32, y: f32) {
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

    #[doc(hidden)] pub fn update_pos(&mut self, key: WirePopupKey, x: f32, y: f32) {
        if let Self::Held {
            key: cur, last_pos, ..
        } = self
            && *cur == key
        {
            *last_pos = (x, y);
        }
    }

    #[doc(hidden)] pub fn release(&mut self, button: u32) -> Option<(WirePopupKey, (f32, f32))> {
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

    #[doc(hidden)] pub fn owner(&self) -> Option<(WirePopupKey, (f32, f32))> {
        match *self {
            Self::Held {
                key, last_pos, len, ..
            } if len > 0 => Some((key, last_pos)),
            _ => None,
        }
    }

    #[doc(hidden)] pub fn contains(&self, button: u32) -> bool {
        match self {
            Self::Held { buttons, len, .. } => buttons[..usize::from(*len)].contains(&button),
            Self::None => false,
        }
    }

    #[doc(hidden)] pub fn press_captured(&mut self, button: u32) -> Option<(WirePopupKey, (f32, f32))> {
        let Self::Held {
            key,
            last_pos,
            buttons,
            len,
        } = self
        else {
            return None;
        };
        if *len == 0 {
            return None;
        }
        let count = usize::from(*len);
        if !buttons[..count].contains(&button) && count < MAX_HELD_POINTER_BUTTONS {
            buttons[count] = button;
            *len += 1;
        }
        Some((*key, *last_pos))
    }

    #[doc(hidden)] pub fn clear_popup(&mut self, dead: WirePopupKey) {
        if let Self::Held { key, .. } = *self
            && key == dead
        {
            *self = Self::None;
        }
    }

    #[doc(hidden)] pub fn take_all(
        &mut self,
    ) -> Option<(
        WirePopupKey,
        (f32, f32),
        [u32; MAX_HELD_POINTER_BUTTONS],
        u8,
    )> {
        match std::mem::take(self) {
            Self::Held {
                key,
                last_pos,
                buttons,
                len,
            } if len > 0 => Some((key, last_pos, buttons, len)),
            _ => None,
        }
    }
}

/// Per-seat pointer/keyboard/touch focus, held-button capture, wheel axis accumulator, deduplicated
/// delivered modifier snapshots, and lazy XKB translation state.
#[derive(Default)]
#[doc(hidden)] pub struct SeatInputState {
    #[doc(hidden)] pub pointer_focus: SeatPointerFocus,
    #[doc(hidden)] pub pressed_buttons: SeatPressedButtons,
    #[doc(hidden)] pub pointer_axis: PointerAxisState,
    #[doc(hidden)] pub touch_points: SeatTouchPoints,
    #[doc(hidden)] pub keyboard_focus: SeatKeyboardFocus,
    #[doc(hidden)] pub keymap: SeatKeymap,
    /// Last `(Mods, KeyModifierState)` delivered to the currently focused keyboard popup.
    #[doc(hidden)] pub last_keyboard_mods: Option<(WirePopupKey, ModSnapshot)>,
    /// Last `(Mods, KeyModifierState)` synced to the currently hovered pointer popup when it may
    /// not hold keyboard focus (cleared on leave, blur, destroy, or pointer reset).
    #[doc(hidden)] pub last_pointer_mods: Option<(WirePopupKey, ModSnapshot)>,
}

impl SeatInputState {
    /// Records `snap` for the active keyboard popup `key`, returning `true` when it changed and a
    /// `WirePopupEvent::KeyboardModifiers` should be emitted.
    #[doc(hidden)] pub fn note_keyboard_mods(&mut self, key: WirePopupKey, snap: ModSnapshot) -> bool {
        let changed = self.last_keyboard_mods != Some((key, snap));
        self.last_keyboard_mods = Some((key, snap));
        if matches!(self.pointer_focus, SeatPointerFocus::OnPopup { key: pk, .. } if pk == key) {
            self.last_pointer_mods = Some((key, snap));
        }
        changed
    }

    /// Records `snap` after an unconditional modifier sync on keyboard focus entry.
    #[doc(hidden)] pub fn set_keyboard_mods(&mut self, key: WirePopupKey, snap: ModSnapshot) {
        self.last_keyboard_mods = Some((key, snap));
        if matches!(self.pointer_focus, SeatPointerFocus::OnPopup { key: pk, .. } if pk == key) {
            self.last_pointer_mods = Some((key, snap));
        }
    }

    #[doc(hidden)] pub fn clear_keyboard_mods(&mut self) {
        self.last_keyboard_mods = None;
    }

    #[doc(hidden)] pub fn clear_keyboard_mods_for(&mut self, key: WirePopupKey) {
        if matches!(self.last_keyboard_mods, Some((k, _)) if k == key) {
            self.last_keyboard_mods = None;
        }
        // `KeyboardFocus(false)` clears held modifiers inside the popup's `RuntimeCore`, so drop
        // any cached pointer modifier snapshot for `key` too.
        self.clear_pointer_mods_for(key);
    }

    #[doc(hidden)] pub fn clear_pointer_mods(&mut self) {
        self.last_pointer_mods = None;
    }

    #[doc(hidden)] pub fn clear_pointer_mods_for(&mut self, key: WirePopupKey) {
        if matches!(self.last_pointer_mods, Some((k, _)) if k == key) {
            self.last_pointer_mods = None;
        }
    }

    #[doc(hidden)] pub fn clear_mods_for_popup(&mut self, key: WirePopupKey) {
        self.clear_keyboard_mods_for(key);
    }

    #[doc(hidden)] pub fn pointer_needs_mod_sync(&self, key: WirePopupKey, snap: ModSnapshot) -> bool {
        self.last_keyboard_mods != Some((key, snap)) && self.last_pointer_mods != Some((key, snap))
    }

    #[doc(hidden)] pub fn note_pointer_mods_sent(&mut self, key: WirePopupKey, snap: ModSnapshot) {
        if self.keyboard_focus.active_popup() == Some(key) {
            self.last_keyboard_mods = Some((key, snap));
        }
        if matches!(self.pointer_focus, SeatPointerFocus::OnPopup { key: pk, .. } if pk == key) {
            self.last_pointer_mods = Some((key, snap));
        }
    }
}
