//! Modifier double-press global shortcuts (e.g. double-tap Option / Right Control / Shift / Super).
//!
//! Modeled as an explicit `DoubleTap` state machine (`Idle -> FirstDown -> FirstUp { at_ms } ->
//! SecondDown -> Idle`, plus `CancelledDown` when another key is pressed while the first tap
//! is still held so releasing that chord never looks like a clean first tap).

use super::ShortcutError;
#[cfg(any(any(test, feature = "test-helpers"), target_os = "macos", target_os = "windows", target_os = "linux"))]
use super::{ShortcutId, ShortcutPhase};
#[cfg(any(any(test, feature = "test-helpers"), target_os = "macos", target_os = "windows", target_os = "linux"))]
use crate::machine::Effects;
use std::{fmt, str::FromStr, time::Duration};

/// Default maximum interval between releasing the first modifier tap and starting the second
/// tap (350 ms).
pub const DEFAULT_DOUBLE_PRESS_INTERVAL: Duration = Duration::from_millis(350);

/// A modifier key that can be registered as a global double-press shortcut.
///
/// Side-agnostic variants (`Ctrl`, `Alt`, `Shift`, `Super`) match either physical side of that
/// modifier. Side-specific variants (`LeftAlt`, `RightAlt`, …) match only that physical key.
/// `Alt` is Option on macOS; `Super` is Command on macOS and the Windows/Super key elsewhere.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ShortcutModifier {
    Ctrl,
    LeftCtrl,
    RightCtrl,
    Alt,
    LeftAlt,
    RightAlt,
    Shift,
    LeftShift,
    RightShift,
    Super,
    LeftSuper,
    RightSuper,
}

impl ShortcutModifier {
    /// Converts a side-agnostic [`ChordMod`](crate::ChordMod), resolving `Primary` for the
    /// current platform (`Super` on macOS, `Ctrl` elsewhere). Returns `None` for `Hyper`.
    pub fn from_chord_mod(modifier: crate::ChordMod) -> Option<Self> {
        Self::from_chord_mod_on(modifier, crate::KeyPlatform::current())
    }

    /// Like [`Self::from_chord_mod`], resolving `Primary` for `platform`.
    pub const fn from_chord_mod_on(modifier: crate::ChordMod, platform: crate::KeyPlatform) -> Option<Self> {
        Some(match modifier {
            crate::ChordMod::Primary => match platform {
                crate::KeyPlatform::Mac => Self::Super,
                crate::KeyPlatform::Windows | crate::KeyPlatform::Linux => Self::Ctrl,
            },
            crate::ChordMod::Ctrl => Self::Ctrl,
            crate::ChordMod::Alt => Self::Alt,
            crate::ChordMod::Shift => Self::Shift,
            crate::ChordMod::Super => Self::Super,
            crate::ChordMod::Hyper => return None,
        })
    }

    /// Converts a per-side [`Modifier`](crate::Modifier). Returns `None` for modifiers that
    /// global double-press backends do not track (`Fn`, `AltGraph`, `Hyper*`, `Meta*`).
    pub const fn from_modifier(modifier: crate::Modifier) -> Option<Self> {
        Some(match modifier {
            crate::Modifier::ShiftLeft => Self::LeftShift,
            crate::Modifier::ShiftRight => Self::RightShift,
            crate::Modifier::ControlLeft => Self::LeftCtrl,
            crate::Modifier::ControlRight => Self::RightCtrl,
            crate::Modifier::AltLeft => Self::LeftAlt,
            crate::Modifier::AltRight => Self::RightAlt,
            crate::Modifier::SuperLeft => Self::LeftSuper,
            crate::Modifier::SuperRight => Self::RightSuper,
            _ => return None,
        })
    }

    /// Which side of the keyboard this target specifies, or `None` for side-agnostic variants.
    pub const fn side(self) -> Option<crate::KeySide> {
        match self {
            Self::LeftCtrl | Self::LeftAlt | Self::LeftShift | Self::LeftSuper => Some(crate::KeySide::Left),
            Self::RightCtrl | Self::RightAlt | Self::RightShift | Self::RightSuper => Some(crate::KeySide::Right),
            Self::Ctrl | Self::Alt | Self::Shift | Self::Super => None,
        }
    }

    /// Bitmask of the 8 physical modifier keys covered by `self`.
    #[doc(hidden)] pub const fn mask(self) -> u8 {
        match self {
            Self::LeftCtrl => 1 << 0,
            Self::RightCtrl => 1 << 1,
            Self::Ctrl => (1 << 0) | (1 << 1),
            Self::LeftAlt => 1 << 2,
            Self::RightAlt => 1 << 3,
            Self::Alt => (1 << 2) | (1 << 3),
            Self::LeftShift => 1 << 4,
            Self::RightShift => 1 << 5,
            Self::Shift => (1 << 4) | (1 << 5),
            Self::LeftSuper => 1 << 6,
            Self::RightSuper => 1 << 7,
            Self::Super => (1 << 6) | (1 << 7),
        }
    }

    /// True if physical modifier key `pressed` satisfies `self`.
    pub const fn matches_key(self, pressed: Self) -> bool {
        (self.mask() & pressed.mask()) != 0
    }

    /// True if registering both `self` and `other` would overlap on at least one physical key.
    pub const fn conflicts_with(self, other: Self) -> bool {
        (self.mask() & other.mask()) != 0
    }
}

impl fmt::Display for ShortcutModifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Ctrl => "ctrl",
            Self::LeftCtrl => "left_ctrl",
            Self::RightCtrl => "right_ctrl",
            Self::Alt => "alt",
            Self::LeftAlt => "left_alt",
            Self::RightAlt => "right_alt",
            Self::Shift => "shift",
            Self::LeftShift => "left_shift",
            Self::RightShift => "right_shift",
            Self::Super => "super",
            Self::LeftSuper => "left_super",
            Self::RightSuper => "right_super",
        })
    }
}

impl FromStr for ShortcutModifier {
    type Err = ShortcutError;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        let normalized: String = input
            .trim()
            .chars()
            .filter(|c| !matches!(c, '_' | '-' | ' '))
            .map(|c| c.to_ascii_lowercase())
            .collect();
        match normalized.as_str() {
            "ctrl" | "control" => Ok(Self::Ctrl),
            "leftctrl" | "lctrl" | "leftcontrol" | "controlleft" => Ok(Self::LeftCtrl),
            "rightctrl" | "rctrl" | "rightcontrol" | "controlright" => Ok(Self::RightCtrl),
            "alt" | "option" | "opt" => Ok(Self::Alt),
            "leftalt" | "lalt" | "leftoption" | "loption" | "altleft" => Ok(Self::LeftAlt),
            "rightalt" | "ralt" | "rightoption" | "roption" | "altright" => Ok(Self::RightAlt),
            "shift" => Ok(Self::Shift),
            "leftshift" | "lshift" | "shiftleft" => Ok(Self::LeftShift),
            "rightshift" | "rshift" | "shiftright" => Ok(Self::RightShift),
            "super" | "cmd" | "command" | "meta" | "win" | "logo" => Ok(Self::Super),
            "leftsuper" | "lsuper" | "leftcmd" | "lcmd" | "leftcommand" | "leftwin" | "superleft" => Ok(Self::LeftSuper),
            "rightsuper" | "rsuper" | "rightcmd" | "rcmd" | "rightcommand" | "rightwin" | "superright" => Ok(Self::RightSuper),
            _ => Err(ShortcutError::InvalidAccelerator(input.into())),
        }
    }
}

/// A modifier double-press global shortcut specification.
///
/// Fires when `modifier` is pressed and released without any other key in between, then pressed
/// again within `max_interval` (default [`DEFAULT_DOUBLE_PRESS_INTERVAL`], 350 ms). When
/// registered with a phase-aware handler, the second press delivers [`ShortcutPhase::Pressed`]
/// and releasing the modifier delivers [`ShortcutPhase::Released`] (hold-to-talk after double-tap).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DoublePress {
    modifier: ShortcutModifier,
    max_interval: Duration,
}

impl DoublePress {
    /// Creates a double-press specification with [`DEFAULT_DOUBLE_PRESS_INTERVAL`] (350 ms).
    pub const fn new(modifier: ShortcutModifier) -> Self {
        Self { modifier, max_interval: DEFAULT_DOUBLE_PRESS_INTERVAL }
    }

    /// Sets the maximum interval between the release of the first tap and the start of the second.
    pub const fn within(mut self, max_interval: Duration) -> Self {
        self.max_interval = max_interval;
        self
    }

    pub const fn modifier(self) -> ShortcutModifier { self.modifier }
    pub const fn max_interval(self) -> Duration { self.max_interval }

    #[doc(hidden)] pub fn validate(self) -> Result<(), ShortcutError> {
        if self.max_interval.is_zero() {
            return Err(ShortcutError::InvalidAccelerator("double-press interval must be greater than zero".into()));
        }
        Ok(())
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_os = "macos", target_os = "windows", target_os = "linux"))]
    #[doc(hidden)] pub fn max_interval_ms(self) -> u64 {
        u64::try_from(self.max_interval.as_millis()).unwrap_or(u64::MAX)
    }
}

impl From<ShortcutModifier> for DoublePress {
    fn from(modifier: ShortcutModifier) -> Self { Self::new(modifier) }
}

impl fmt::Display for DoublePress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "double-{}", self.modifier)
    }
}

/// Explicit state of one modifier double-press detector.
#[cfg(any(any(test, feature = "test-helpers"), target_os = "macos", target_os = "windows", target_os = "linux"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum State {
    /// Waiting for the first press of the target modifier.
    #[default]
    Idle,
    /// First press of `key` is currently held down with no intervening key yet.
    FirstDown { key: ShortcutModifier },
    /// First press of `key` was cleanly released at `at_ms`; waiting for the second press.
    FirstUp { key: ShortcutModifier, at_ms: u64 },
    /// Second press of `key` fired `Pressed` and is currently held down.
    SecondDown { key: ShortcutModifier },
    /// Another key or modifier was pressed while `key` was held; wait for `key` to come up
    /// so releasing a chord (such as Alt+Tab) never transitions into `FirstUp`.
    CancelledDown { key: ShortcutModifier },
}

/// Input event fed to one modifier double-press state machine.
#[cfg(any(any(test, feature = "test-helpers"), target_os = "macos", target_os = "windows", target_os = "linux"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Event {
    ModifierDown { key: ShortcutModifier, at_ms: u64, other_modifiers_held: bool },
    ModifierUp { key: ShortcutModifier, at_ms: u64 },
    OtherKeyDown,
    /// Unregistered, session closed, or hook torn down.
    Cancel,
}

/// Side effect produced by [`step`].
#[cfg(any(any(test, feature = "test-helpers"), target_os = "macos", target_os = "windows", target_os = "linux"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Effect {
    Emit(ShortcutPhase),
}

/// Transitions one modifier double-press detector cleanly.
#[cfg(any(any(test, feature = "test-helpers"), target_os = "macos", target_os = "windows", target_os = "linux"))]
#[doc(hidden)] pub fn step(
    state: &mut State,
    target: ShortcutModifier,
    max_interval_ms: u64,
    event: Event,
) -> Effects<Effect> {
    match (*state, event) {
        (State::Idle, Event::ModifierDown { key, other_modifiers_held: false, .. })
            if target.matches_key(key) =>
        {
            *state = State::FirstDown { key };
            Effects::none()
        }
        (State::Idle, _) => Effects::none(),

        (State::FirstDown { key: held }, Event::ModifierDown { key, .. }) if key == held => {
            // Auto-repeat of the held modifier key.
            Effects::none()
        }
        (State::FirstDown { key: held }, Event::ModifierDown { .. } | Event::OtherKeyDown) => {
            *state = State::CancelledDown { key: held };
            Effects::none()
        }
        (State::FirstDown { key: held }, Event::ModifierUp { key, at_ms }) if key == held => {
            *state = State::FirstUp { key: held, at_ms };
            Effects::none()
        }
        (State::FirstDown { .. }, Event::ModifierUp { .. }) => Effects::none(),
        (State::FirstDown { .. }, Event::Cancel) => {
            *state = State::Idle;
            Effects::none()
        }

        (State::CancelledDown { key: held }, Event::ModifierUp { key, .. }) if key == held => {
            *state = State::Idle;
            Effects::none()
        }
        (State::CancelledDown { .. }, Event::Cancel) => {
            *state = State::Idle;
            Effects::none()
        }
        (State::CancelledDown { .. }, _) => Effects::none(),

        (State::FirstUp { at_ms, .. }, Event::ModifierDown { key, at_ms: now, other_modifiers_held: false })
            if target.matches_key(key) =>
        {
            if now.saturating_sub(at_ms) <= max_interval_ms {
                *state = State::SecondDown { key };
                Effects::one(Effect::Emit(ShortcutPhase::Pressed))
            } else {
                // Window expired: treat this press as a fresh first tap.
                *state = State::FirstDown { key };
                Effects::none()
            }
        }
        (State::FirstUp { .. }, Event::ModifierDown { .. } | Event::OtherKeyDown | Event::Cancel) => {
            *state = State::Idle;
            Effects::none()
        }
        (State::FirstUp { .. }, Event::ModifierUp { .. }) => {
            // Trailing release of a modifier that was already up or unrelated.
            Effects::none()
        }

        (State::SecondDown { key: held }, Event::ModifierUp { key, .. }) if key == held => {
            *state = State::Idle;
            Effects::one(Effect::Emit(ShortcutPhase::Released))
        }
        (State::SecondDown { .. }, Event::Cancel) => {
            *state = State::Idle;
            Effects::one(Effect::Emit(ShortcutPhase::Released))
        }
        (State::SecondDown { .. }, _) => {
            // Auto-repeat or unrelated key while holding the second press.
            Effects::none()
        }
    }
}

/// Widens wrapping 32-bit OS millisecond timestamps (Win32 `KBDLLHOOKSTRUCT.time`, X11 `Time`)
/// into monotonic `u64` milliseconds without drifting or underflowing at 49.7-day wraparound.
#[cfg(any(any(test, feature = "test-helpers"), target_os = "macos", target_os = "windows", target_os = "linux"))]
#[derive(Clone, Copy, Debug, Default)]
#[cfg_attr(not(any(test, target_os = "windows", target_os = "linux")), allow(dead_code))]
#[doc(hidden)] pub struct MonotonicMs {
    state: Option<(u32, u64)>,
}

#[cfg(any(any(test, feature = "test-helpers"), target_os = "macos", target_os = "windows", target_os = "linux"))]
#[cfg_attr(not(any(test, target_os = "windows", target_os = "linux")), allow(dead_code))]
impl MonotonicMs {
    #[doc(hidden)] pub fn advance(&mut self, raw_ms: u32) -> u64 {
        match self.state {
            None => {
                self.state = Some((raw_ms, 0));
                0
            }
            Some((last_raw, total)) => {
                let delta = raw_ms.wrapping_sub(last_raw);
                // Guard against tiny out-of-order timestamps (treat huge backward jump > 2^31 as 0).
                let next = if delta < 0x8000_0000 { total.saturating_add(u64::from(delta)) } else { total };
                if delta < 0x8000_0000 {
                    self.state = Some((raw_ms, next));
                }
                next
            }
        }
    }
}

#[cfg(any(any(test, feature = "test-helpers"), target_os = "macos", target_os = "windows", target_os = "linux"))]
#[doc(hidden)] pub struct Entry {
    id: ShortcutId,
    trigger: DoublePress,
    state: State,
}

/// Manages all active modifier double-press detectors on a native backend.
#[cfg(any(any(test, feature = "test-helpers"), target_os = "macos", target_os = "windows", target_os = "linux"))]
#[derive(Default)]
#[doc(hidden)] pub struct DoubleTapBank {
    entries: Vec<Entry>,
    held_mods: u8,
    #[cfg_attr(not(any(test, target_os = "windows", target_os = "linux")), allow(dead_code))]
    clock: MonotonicMs,
}

#[cfg(any(any(test, feature = "test-helpers"), target_os = "macos", target_os = "windows", target_os = "linux"))]
impl DoubleTapBank {
    #[doc(hidden)] pub fn is_empty(&self) -> bool { self.entries.is_empty() }

    #[cfg_attr(not(any(target_os = "macos", target_os = "windows", target_os = "linux")), allow(dead_code))]
    #[doc(hidden)] pub fn contains(&self, id: ShortcutId) -> bool {
        self.entries.iter().any(|entry| entry.id == id)
    }

    #[doc(hidden)] pub fn register(&mut self, id: ShortcutId, trigger: DoublePress) -> Result<(), ShortcutError> {
        trigger.validate()?;
        if self.entries.iter().any(|entry| entry.trigger.modifier().conflicts_with(trigger.modifier())) {
            return Err(ShortcutError::Conflict);
        }
        self.entries.push(Entry { id, trigger, state: State::Idle });
        Ok(())
    }

    /// Removes `id`. Returns `Ok(true)` if the registration was in `SecondDown` and emitted a
    /// synthetic `Released`.
    #[doc(hidden)] pub fn unregister(&mut self, id: ShortcutId) -> Result<bool, ShortcutError> {
        let Some(pos) = self.entries.iter().position(|entry| entry.id == id) else {
            return Err(ShortcutError::UnknownId);
        };
        let mut entry = self.entries.remove(pos);
        let emitted = step(&mut entry.state, entry.trigger.modifier(), entry.trigger.max_interval_ms(), Event::Cancel);
        if self.entries.is_empty() {
            self.held_mods = 0;
        }
        Ok(emitted.into_iter().any(|Effect::Emit(phase)| phase == ShortcutPhase::Released))
    }

    /// Converts a wrapping 32-bit millisecond timestamp into monotonic `u64` ms.
    #[cfg_attr(not(any(test, target_os = "windows", target_os = "linux")), allow(dead_code))]
    #[doc(hidden)] pub fn widen_ms(&mut self, raw_ms: u32) -> u64 { self.clock.advance(raw_ms) }

    /// Feeds a physical modifier key down/up using internal `held_mods` tracking (Windows, X11).
    #[cfg_attr(not(any(test, target_os = "windows", target_os = "linux")), allow(dead_code))]
    #[doc(hidden)] pub fn on_modifier_key(
        &mut self,
        key: ShortcutModifier,
        down: bool,
        at_ms: u64,
        emit: &mut impl FnMut(ShortcutId, ShortcutPhase),
    ) {
        let bit = key.mask();
        let other_modifiers_held = (self.held_mods & !bit) != 0;
        if down { self.held_mods |= bit; } else { self.held_mods &= !bit; }
        self.on_modifier_flags(key, down, other_modifiers_held, at_ms, emit);
    }

    /// Feeds a physical modifier key down/up when the platform supplies authoritative
    /// `other_modifiers_held` directly (macOS `NSEventTypeFlagsChanged`).
    #[doc(hidden)] pub fn on_modifier_flags(
        &mut self,
        key: ShortcutModifier,
        down: bool,
        other_modifiers_held: bool,
        at_ms: u64,
        emit: &mut impl FnMut(ShortcutId, ShortcutPhase),
    ) {
        let event = if down {
            Event::ModifierDown { key, at_ms, other_modifiers_held }
        } else {
            Event::ModifierUp { key, at_ms }
        };
        self.dispatch(event, emit);
    }

    /// Feeds any non-modifier key-down so pending double-presses cancel cleanly.
    #[cfg_attr(not(any(target_os = "macos", target_os = "windows", target_os = "linux")), allow(dead_code))]
    #[doc(hidden)] pub fn on_other_key_down(&mut self, emit: &mut impl FnMut(ShortcutId, ShortcutPhase)) {
        self.dispatch(Event::OtherKeyDown, emit);
    }

    fn dispatch(&mut self, event: Event, emit: &mut impl FnMut(ShortcutId, ShortcutPhase)) {
        for entry in &mut self.entries {
            let effects = step(&mut entry.state, entry.trigger.modifier(), entry.trigger.max_interval_ms(), event);
            for Effect::Emit(phase) in effects {
                emit(entry.id, phase);
            }
        }
    }
}

/// Maps Carbon `GetEventKind` values (`kEventHotKeyPressed = 5`, `kEventHotKeyReleased = 6`)
/// to a [`ShortcutPhase`].
#[cfg(any(any(test, feature = "test-helpers"), target_os = "macos"))]
#[doc(hidden)] pub const fn carbon_event_phase(kind: u32) -> Option<ShortcutPhase> {
    match kind {
        5 => Some(ShortcutPhase::Pressed),
        6 => Some(ShortcutPhase::Released),
        _ => None,
    }
}

/// Decodes a macOS `NSEventTypeFlagsChanged` `(keyCode, modifierFlags)` pair into
/// `(physical_modifier, is_down, other_modifiers_held)`.
///
/// Uses AppKit's device-dependent side flags (`NX_DEVICEL*KEYMASK` / `NX_DEVICER*KEYMASK`)
/// when present so holding both sides of a modifier reports each side accurately, falling back
/// to the generic modifier flag bits for synthetic events without device bits.
#[cfg(any(any(test, feature = "test-helpers"), target_os = "macos"))]
#[doc(hidden)] pub fn macos_flags_changed(key_code: u16, flags: u64) -> Option<(ShortcutModifier, bool, bool)> {
    const SHIFT: u64 = 1 << 17;
    const CONTROL: u64 = 1 << 18;
    const OPTION: u64 = 1 << 19;
    const COMMAND: u64 = 1 << 20;
    const ALL_MODS: u64 = SHIFT | CONTROL | OPTION | COMMAND;

    const DEV_LCTRL: u64 = 0x0001;
    const DEV_LSHIFT: u64 = 0x0002;
    const DEV_RSHIFT: u64 = 0x0004;
    const DEV_LCMD: u64 = 0x0008;
    const DEV_RCMD: u64 = 0x0010;
    const DEV_LOPT: u64 = 0x0020;
    const DEV_ROPT: u64 = 0x0040;
    const DEV_RCTRL: u64 = 0x2000;

    let (modifier, generic, this_dev, other_dev) = match key_code {
        56 => (ShortcutModifier::LeftShift, SHIFT, DEV_LSHIFT, DEV_RSHIFT),
        60 => (ShortcutModifier::RightShift, SHIFT, DEV_RSHIFT, DEV_LSHIFT),
        59 => (ShortcutModifier::LeftCtrl, CONTROL, DEV_LCTRL, DEV_RCTRL),
        62 => (ShortcutModifier::RightCtrl, CONTROL, DEV_RCTRL, DEV_LCTRL),
        58 => (ShortcutModifier::LeftAlt, OPTION, DEV_LOPT, DEV_ROPT),
        61 => (ShortcutModifier::RightAlt, OPTION, DEV_ROPT, DEV_LOPT),
        55 => (ShortcutModifier::LeftSuper, COMMAND, DEV_LCMD, DEV_RCMD),
        54 => (ShortcutModifier::RightSuper, COMMAND, DEV_RCMD, DEV_LCMD),
        _ => return None,
    };

    let pair_dev = this_dev | other_dev;
    let is_down = if flags & pair_dev != 0 {
        flags & this_dev != 0
    } else {
        flags & generic != 0
    };
    let other_mods_held = ((flags & ALL_MODS) & !generic) != 0 || (flags & other_dev) != 0;
    Some((modifier, is_down, other_mods_held))
}

/// Maps a Win32 `KBDLLHOOKSTRUCT.vkCode` to a physical left/right [`ShortcutModifier`].
#[cfg(any(any(test, feature = "test-helpers"), target_os = "windows"))]
#[doc(hidden)] pub const fn win32_vk_to_modifier(vk: u32) -> Option<ShortcutModifier> {
    match vk {
        0xA0 => Some(ShortcutModifier::LeftShift),   // VK_LSHIFT
        0xA1 => Some(ShortcutModifier::RightShift),  // VK_RSHIFT
        0xA2 => Some(ShortcutModifier::LeftCtrl),    // VK_LCONTROL
        0xA3 => Some(ShortcutModifier::RightCtrl),   // VK_RCONTROL
        0xA4 => Some(ShortcutModifier::LeftAlt),     // VK_LMENU
        0xA5 => Some(ShortcutModifier::RightAlt),    // VK_RMENU
        0x5B => Some(ShortcutModifier::LeftSuper),   // VK_LWIN
        0x5C => Some(ShortcutModifier::RightSuper),  // VK_RWIN
        _ => None,
    }
}

/// Maps X11 `GetKeyboardMapping` keysyms to `(keycode, ShortcutModifier)` pairs for the 8
/// physical modifier keys (`XK_Shift_L/R`, `XK_Control_L/R`, `XK_Alt_L/R`, `XK_Super_L/R`).
#[cfg(any(any(test, feature = "test-helpers"), target_os = "linux"))]
#[doc(hidden)] pub fn x11_modifier_keycodes(
    min_keycode: u8,
    keysyms_per_keycode: u8,
    keysyms: &[u32],
) -> Vec<(u8, ShortcutModifier)> {
    let per = usize::from(keysyms_per_keycode);
    if per == 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    for (index, syms) in keysyms.chunks(per).enumerate() {
        let Some(code) = usize::from(min_keycode)
            .checked_add(index)
            .and_then(|c| u8::try_from(c).ok())
        else {
            break;
        };
        let modifier = syms.iter().find_map(|&sym| match sym {
            0xffe1 => Some(ShortcutModifier::LeftShift),
            0xffe2 => Some(ShortcutModifier::RightShift),
            0xffe3 => Some(ShortcutModifier::LeftCtrl),
            0xffe4 => Some(ShortcutModifier::RightCtrl),
            0xffe9 => Some(ShortcutModifier::LeftAlt),
            0xffea => Some(ShortcutModifier::RightAlt),
            0xffeb => Some(ShortcutModifier::LeftSuper),
            0xffec => Some(ShortcutModifier::RightSuper),
            _ => None,
        });
        if let Some(modifier) = modifier {
            out.push((code, modifier));
        }
    }
    out
}
