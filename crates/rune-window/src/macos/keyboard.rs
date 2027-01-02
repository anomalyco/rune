//! macOS `NSEvent` keyboard, modifier, `UCKeyTranslate`, and `OptionAsAlt` translation.

#![allow(unsafe_code)]

use std::cell::Cell;
use std::ptr::{self, NonNull};

use rune_alloc::SmallBuf;
use rune_objc::app_kit::{NSEvent, NSEventModifierFlags, NSEventSubtype, NSEventType};
use rune_objc::cf::{CFData, CFDataGetBytePtr, CFType};
use rune_objc::{AnyObject, CfRef, NSPoint, Retained, class, msg_send, objc_bool};

use super::{ffi, objc::retain_obj, run_on_main};
use crate::event::{ElementState, KeyEvent, Modifiers, WindowEvent};
use crate::keyboard::{
    Key, KeyCode, KeyLocation, ModifiersKeys, ModifiersState, NamedKey, NativeKey, NativeKeyCode,
    PhysicalKey, SmolStr, scancode::from_macos_scancode,
};
use crate::platform::macos::OptionAsAlt;

// Device-dependent left/right modifier flags from IOKit `IOLLEvent.h`.
const NX_DEVICELCTLKEYMASK: NSEventModifierFlags = NSEventModifierFlags(0x0000_0001);
const NX_DEVICELSHIFTKEYMASK: NSEventModifierFlags = NSEventModifierFlags(0x0000_0002);
const NX_DEVICERSHIFTKEYMASK: NSEventModifierFlags = NSEventModifierFlags(0x0000_0004);
const NX_DEVICELCMDKEYMASK: NSEventModifierFlags = NSEventModifierFlags(0x0000_0008);
const NX_DEVICERCMDKEYMASK: NSEventModifierFlags = NSEventModifierFlags(0x0000_0010);
const NX_DEVICELALTKEYMASK: NSEventModifierFlags = NSEventModifierFlags(0x0000_0020);
const NX_DEVICERALTKEYMASK: NSEventModifierFlags = NSEventModifierFlags(0x0000_0040);
const NX_DEVICERCTLKEYMASK: NSEventModifierFlags = NSEventModifierFlags(0x0000_2000);

/// Packed left/right physical key state for the four tracked macOS modifiers
/// (`Control`, `Shift`, `Alt`, `Super`), two bits (`LEFT`, `RIGHT`) per modifier.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PhysicalModifiers(u8);

impl PhysicalModifiers {
    pub(crate) const LEFT: u8 = 0b01;
    pub(crate) const RIGHT: u8 = 0b10;
    const PAIR_MASK: u8 = Self::LEFT | Self::RIGHT;

    #[inline]
    fn shift(key: &Key) -> Option<u32> {
        match key {
            Key::Named(NamedKey::Control) => Some(0),
            Key::Named(NamedKey::Shift) => Some(2),
            Key::Named(NamedKey::Alt) => Some(4),
            Key::Named(NamedKey::Super) => Some(6),
            _ => None,
        }
    }

    #[inline]
    pub(crate) const fn location_bit(loc: KeyLocation) -> u8 {
        match loc {
            KeyLocation::Left => Self::LEFT,
            KeyLocation::Right => Self::RIGHT,
            _ => 0,
        }
    }

    #[inline]
    pub(crate) fn get(self, key: &Key) -> u8 {
        let Some(shift) = Self::shift(key) else {
            return 0;
        };
        (self.0 >> shift) & Self::PAIR_MASK
    }

    #[inline]
    pub(crate) fn set(&mut self, key: &Key, mask: u8) {
        if let Some(shift) = Self::shift(key) {
            self.0 = (self.0 & !(Self::PAIR_MASK << shift)) | ((mask & Self::PAIR_MASK) << shift);
        }
    }
}

pub(crate) fn lalt_pressed(event: &NSEvent) -> bool {
    event.modifier_flags().contains(NX_DEVICELALTKEYMASK)
}

pub(crate) fn ralt_pressed(event: &NSEvent) -> bool {
    event.modifier_flags().contains(NX_DEVICERALTKEYMASK)
}

pub(crate) fn modifiers_from_flags(flags: NSEventModifierFlags) -> Modifiers {
    let mut state = ModifiersState::empty();
    let mut pressed = ModifiersKeys::empty();

    state.set(ModifiersState::SHIFT, flags.contains(NSEventModifierFlags::Shift));
    pressed.set(ModifiersKeys::LSHIFT, flags.contains(NX_DEVICELSHIFTKEYMASK));
    pressed.set(ModifiersKeys::RSHIFT, flags.contains(NX_DEVICERSHIFTKEYMASK));

    state.set(ModifiersState::CONTROL, flags.contains(NSEventModifierFlags::Control));
    pressed.set(ModifiersKeys::LCONTROL, flags.contains(NX_DEVICELCTLKEYMASK));
    pressed.set(ModifiersKeys::RCONTROL, flags.contains(NX_DEVICERCTLKEYMASK));

    state.set(ModifiersState::ALT, flags.contains(NSEventModifierFlags::Option));
    pressed.set(ModifiersKeys::LALT, flags.contains(NX_DEVICELALTKEYMASK));
    pressed.set(ModifiersKeys::RALT, flags.contains(NX_DEVICERALTKEYMASK));

    state.set(ModifiersState::SUPER, flags.contains(NSEventModifierFlags::Command));
    pressed.set(ModifiersKeys::LSUPER, flags.contains(NX_DEVICELCMDKEYMASK));
    pressed.set(ModifiersKeys::RSUPER, flags.contains(NX_DEVICERCMDKEYMASK));

    state.set(ModifiersState::CAPS_LOCK, flags.contains(NSEventModifierFlags::CapsLock));

    Modifiers::new(state, pressed)
}

pub(crate) fn event_mods(event: &NSEvent) -> Modifiers {
    modifiers_from_flags(event.modifier_flags())
}

/// Carbon `cmdKey >> 8` modifier state for `UCKeyTranslate`.
const UC_CMD_KEY_STATE: u32 = 1 << 0;
/// Carbon `shiftKey >> 8` modifier state for `UCKeyTranslate`.
const UC_SHIFT_KEY_STATE: u32 = 1 << 1;

#[inline]
fn is_printable_layout_text(s: &str) -> bool {
    !s.is_empty() && !s.chars().any(char::is_control)
}

/// Borrows the active Carbon `UCKeyboardLayout` and hardware keyboard type for one call.
fn with_current_keyboard_layout<R>(f: impl FnOnce(*const ffi::UCKeyboardLayout, u8) -> R) -> Option<R> {
    // SAFETY: `TISCopyCurrentKeyboardLayoutInputSource` returns a `+1` CoreFoundation object or null.
    let raw_source = unsafe { ffi::TISCopyCurrentKeyboardLayoutInputSource() };
    let input_source = NonNull::new(raw_source)?;
    // SAFETY: Taking ownership of the `+1` CoreFoundation object returned above.
    let _input_source_guard: Option<CfRef<CFType>> =
        unsafe { CfRef::from_create_rule(input_source.as_ptr().cast_const().cast::<CFType>()) };
    // SAFETY: `input_source` is live and kept alive by `_input_source_guard`.
    let layout_data = unsafe {
        ffi::TISGetInputSourceProperty(input_source.as_ptr(), ffi::kTISPropertyUnicodeKeyLayoutData)
    };
    if layout_data.is_null() {
        return None;
    }
    // SAFETY: `layout_data` is a `CFData` owned by `input_source`, kept alive by `_input_source_guard`.
    let layout = unsafe { CFDataGetBytePtr(layout_data.cast::<CFData>().cast_const()) }
        .cast::<ffi::UCKeyboardLayout>();
    if layout.is_null() {
        return None;
    }
    let keyboard_type = run_on_main(|_mtm| {
        // SAFETY: `LMGetKbdType` is safe on the main thread.
        unsafe { ffi::LMGetKbdType() }
    });
    Some(f(layout, keyboard_type))
}

/// Translates `scancode` against `layout` with Carbon `modifier_key_state` (`modifiers >> 8`).
///
/// # Safety
/// `layout` must point to valid, live `UCKeyboardLayout` bytes for the duration of the call.
unsafe fn translate_with_layout(
    layout: *const ffi::UCKeyboardLayout,
    scancode: u16,
    modifier_key_state: u32,
    keyboard_type: u8,
) -> Option<SmolStr> {
    let mut string = [0u16; 16];
    let mut result_len: ffi::UniCharCount = 0;
    let mut dead_keys: u32 = 0;
    // SAFETY: `layout` points to valid `UCKeyboardLayout` bytes; output slice has length `string.len()`.
    let status = unsafe {
        ffi::UCKeyTranslate(
            layout,
            scancode,
            ffi::K_UC_KEY_ACTION_DISPLAY,
            modifier_key_state,
            u32::from(keyboard_type),
            ffi::K_UC_KEY_TRANSLATE_NO_DEAD_KEYS_MASK,
            &raw mut dead_keys,
            string.len() as ffi::UniCharCount,
            &raw mut result_len,
            string.as_mut_ptr(),
        )
    };
    if status != 0 || result_len == 0 {
        return None;
    }
    let len = (result_len as usize).min(string.len());
    Some(SmolStr::new(String::from_utf16_lossy(&string[..len])))
}

/// Resolves `(logical, base)` when a layout switches a key's character under `⌘` (such as
/// "Dvorak - QWERTY ⌘", Cyrillic, Hebrew, Arabic, Greek, Thai, or Pinyin punctuation).
///
/// Returns `None` when the `⌘` table matches the unmodified table (US, ABC, plain Dvorak,
/// Colemak, German, French, etc.) or produces no printable text. Keeping those layouts on
/// `charactersIgnoringModifiers` preserves shifted punctuation (such as `⌘⇧=` -> `"+"` on US
/// and `⌘⇧7` -> `"/"` on German, where `UCKeyTranslate`'s `cmdKey | shiftKey` table omits Shift)
/// as well as synthesized `NSEvent` characters.
pub(super) fn resolve_command_layer(
    base: Option<&str>,
    cmd: Option<&str>,
    cmd_shift: Option<&str>,
    has_shift: bool,
) -> Option<(SmolStr, SmolStr)> {
    let cmd = cmd.filter(|s| is_printable_layout_text(s))?;
    if base == Some(cmd) {
        return None;
    }
    let logical = if has_shift {
        if let Some(shifted) = cmd_shift.filter(|s| is_printable_layout_text(s) && *s != cmd) {
            SmolStr::new(shifted)
        } else if cmd.len() == 1 && cmd.as_bytes()[0].is_ascii_lowercase() {
            // "Dvorak - QWERTY ⌘" keeps letters lowercase in its `cmdKey | shiftKey` table;
            // uppercase single ASCII letters to match `charactersIgnoringModifiers` on US.
            SmolStr::new(cmd.to_ascii_uppercase())
        } else {
            SmolStr::new(cmd)
        }
    } else {
        SmolStr::new(cmd)
    };
    Some((logical, SmolStr::new(cmd)))
}

/// Translates `scancode`'s unmodified key and optional `⌘`-layer `(logical, base)` override.
///
/// # Safety
/// `layout` must point to valid, live `UCKeyboardLayout` bytes for the duration of the call.
pub(super) unsafe fn translate_command_layer(
    layout: *const ffi::UCKeyboardLayout,
    scancode: u16,
    keyboard_type: u8,
    has_shift: bool,
) -> (Key, Option<(SmolStr, SmolStr)>) {
    // SAFETY: caller guarantees `layout` is valid, live `UCKeyboardLayout` data.
    let base = unsafe { translate_with_layout(layout, scancode, 0, keyboard_type) };
    // SAFETY: caller guarantees `layout` is valid, live `UCKeyboardLayout` data.
    let cmd = unsafe { translate_with_layout(layout, scancode, UC_CMD_KEY_STATE, keyboard_type) };
    let cmd_shift = if has_shift
        && cmd.as_deref().is_some_and(|c| is_printable_layout_text(c) && base.as_deref() != Some(c))
    {
        // SAFETY: caller guarantees `layout` is valid, live `UCKeyboardLayout` data.
        unsafe {
            translate_with_layout(
                layout,
                scancode,
                UC_CMD_KEY_STATE | UC_SHIFT_KEY_STATE,
                keyboard_type,
            )
        }
    } else {
        None
    };
    let override_pair =
        resolve_command_layer(base.as_deref(), cmd.as_deref(), cmd_shift.as_deref(), has_shift);
    let base_key =
        base.map_or_else(|| Key::Unidentified(NativeKey::MacOS(scancode)), Key::Character);
    (base_key, override_pair)
}

/// Translates `scancode` with zero modifiers using Carbon's active `UCKeyboardLayout`.
pub(crate) fn get_modifierless_char(scancode: u16) -> Key {
    with_current_keyboard_layout(|layout, keyboard_type| {
        // SAFETY: `layout` is live `UCKeyboardLayout` data for the duration of this closure.
        unsafe { translate_with_layout(layout, scancode, 0, keyboard_type) }
    })
    .flatten()
    .map_or_else(|| Key::Unidentified(NativeKey::MacOS(scancode)), Key::Character)
}

/// Returns `scancode`'s `⌘`-layer character when the active layout switches it under `⌘`.
pub(super) fn command_layer_char(scancode: u16) -> Option<SmolStr> {
    with_current_keyboard_layout(|layout, keyboard_type| {
        // SAFETY: `layout` is live `UCKeyboardLayout` data for the duration of this closure.
        unsafe { translate_command_layer(layout, scancode, keyboard_type, false) }
            .1
            .map(|(_, base)| base)
    })
    .flatten()
}

fn get_logical_key_char(ns_event: &NSEvent, modifierless_chars: &str) -> Key {
    let string = ns_event
        .characters_ignoring_modifiers()
        .map(|s| s.to_string_utf8())
        .unwrap_or_default();
    if string.is_empty() {
        return Key::Dead(modifierless_chars.chars().next());
    }
    Key::Character(SmolStr::new(string))
}

/// Converts an AppKit key `NSEvent` into a [`KeyEvent`].
pub(crate) fn create_key_event(ns_event: &NSEvent, is_press: bool, is_repeat: bool) -> KeyEvent {
    let state = if is_press { ElementState::Pressed } else { ElementState::Released };
    let scancode = ns_event.key_code().unwrap_or(u16::MAX);
    let mut physical_key = from_macos_scancode(u32::from(scancode));

    let characters = ns_event.characters().map(|s| s.to_string_utf8()).unwrap_or_default();
    let text_with_all_modifiers = if characters.is_empty() {
        None
    } else {
        if matches!(physical_key, PhysicalKey::Unidentified(_)) {
            physical_key = extra_function_key_to_code(scancode, &characters);
        }
        Some(SmolStr::new(characters))
    };

    let key_from_code = code_to_key(physical_key, scancode);
    let (logical_key, key_without_modifiers) = if matches!(key_from_code, Key::Unidentified(_)) {
        let modifiers = ns_event.modifier_flags();
        let has_ctrl = modifiers.contains(NSEventModifierFlags::Control);
        let has_cmd = modifiers.contains(NSEventModifierFlags::Command);
        let has_shift = modifiers.contains(NSEventModifierFlags::Shift);
        let (base_key, cmd_layer) = if has_cmd {
            with_current_keyboard_layout(|layout, keyboard_type| {
                // SAFETY: `layout` is live `UCKeyboardLayout` data for the duration of this closure.
                unsafe { translate_command_layer(layout, scancode, keyboard_type, has_shift) }
            })
            .unwrap_or((Key::Unidentified(NativeKey::MacOS(scancode)), None))
        } else {
            (get_modifierless_char(scancode), None)
        };

        if let Some((logical, cmd_base)) = cmd_layer {
            // Report the ⌘-layer character for both `logical_key` and `key_without_modifiers` so
            // shortcut matching neither follows nor double-matches the unmodified layer (for
            // example, ⌘W also matching ⌘, on "Dvorak - QWERTY ⌘").
            (Key::Character(logical), Key::Character(cmd_base))
        } else {
            let logical_key = match text_with_all_modifiers.as_ref() {
                Some(text) if !has_ctrl && !has_cmd => Key::Character(text.clone()),
                _ => match base_key.as_ref() {
                    Key::Character(ch) => get_logical_key_char(ns_event, ch),
                    _ => base_key.clone(),
                },
            };
            (logical_key, base_key)
        }
    } else {
        (key_from_code.clone(), key_from_code)
    };

    let text = if is_press { logical_key.to_text().map(SmolStr::new) } else { None };
    let location = code_to_location(physical_key);

    KeyEvent {
        physical_key,
        logical_key,
        text,
        location,
        state,
        repeat: is_repeat,
        text_with_all_modifiers,
        key_without_modifiers,
    }
}

/// Rewrites `NSEvent` characters when `OptionAsAlt` treats Option as Alt instead of composed text.
pub(crate) fn replace_event(event: &NSEvent, option_as_alt: OptionAsAlt) -> Retained<NSEvent> {
    let ev_mods = event_mods(event).state();
    let ignore_alt = match option_as_alt {
        OptionAsAlt::OnlyLeft => lalt_pressed(event),
        OptionAsAlt::OnlyRight => ralt_pressed(event),
        OptionAsAlt::Both => ev_mods.alt_key(),
        OptionAsAlt::None => false,
    } && !ev_mods.control_key()
        && !ev_mods.super_key();

    if ignore_alt
        && let Some(ns_chars) = event.characters_ignoring_modifiers()
        && let Some(key_code) = event.key_code()
    {
        // SAFETY: All 10 arguments match `+[NSEvent keyEventWithType:...]` ABI; returns `+0` or null.
        let raw: *mut NSEvent = unsafe {
            msg_send![
                class!(NSEvent),
                keyEventWithType: event.event_type(),
                location: event.location_in_window(),
                modifierFlags: event.modifier_flags(),
                timestamp: event.timestamp(),
                windowNumber: event.window_number(),
                context: ptr::null::<AnyObject>(),
                characters: ns_chars.as_objc_ptr(),
                charactersIgnoringModifiers: ns_chars.as_objc_ptr(),
                isARepeat: objc_bool(event.is_a_repeat().unwrap_or(false)),
                keyCode: key_code,
            ]
        };
        // SAFETY: Retains the `+0` `NSEvent *` if non-null.
        let rewritten = unsafe { Retained::retain_raw(raw) };
        if let Some(rewritten) = rewritten {
            return rewritten;
        }
    }
    retain_obj(event)
}

/// Synthesizes a benign `ApplicationDefined` event used to unblock `-[NSApplication run]` on stop.
pub(crate) fn dummy_event() -> Option<Retained<NSEvent>> {
    NSEvent::other_event(
        NSEventType::ApplicationDefined,
        NSPoint::new(0.0, 0.0),
        NSEventModifierFlags::empty(),
        0.0,
        0,
        None,
        NSEventSubtype::WindowExposed.0,
        0,
        0,
    )
}

pub(crate) fn code_to_key(key: PhysicalKey, scancode: u16) -> Key {
    let code = match key {
        PhysicalKey::Code(code) => code,
        PhysicalKey::Unidentified(code) => return Key::Unidentified(code.into()),
    };
    Key::Named(match code {
        KeyCode::Enter | KeyCode::NumpadEnter => NamedKey::Enter,
        KeyCode::Tab => NamedKey::Tab,
        KeyCode::Space => NamedKey::Space,
        KeyCode::Backspace => NamedKey::Backspace,
        KeyCode::Escape => NamedKey::Escape,
        KeyCode::SuperLeft | KeyCode::SuperRight => NamedKey::Super,
        KeyCode::ShiftLeft | KeyCode::ShiftRight => NamedKey::Shift,
        KeyCode::AltLeft | KeyCode::AltRight => NamedKey::Alt,
        KeyCode::ControlLeft | KeyCode::ControlRight => NamedKey::Control,
        KeyCode::NumLock => NamedKey::NumLock,
        KeyCode::AudioVolumeUp => NamedKey::AudioVolumeUp,
        KeyCode::AudioVolumeDown => NamedKey::AudioVolumeDown,
        KeyCode::F1 => NamedKey::F1,
        KeyCode::F2 => NamedKey::F2,
        KeyCode::F3 => NamedKey::F3,
        KeyCode::F4 => NamedKey::F4,
        KeyCode::F5 => NamedKey::F5,
        KeyCode::F6 => NamedKey::F6,
        KeyCode::F7 => NamedKey::F7,
        KeyCode::F8 => NamedKey::F8,
        KeyCode::F9 => NamedKey::F9,
        KeyCode::F10 => NamedKey::F10,
        KeyCode::F11 => NamedKey::F11,
        KeyCode::F12 => NamedKey::F12,
        KeyCode::F13 => NamedKey::F13,
        KeyCode::F14 => NamedKey::F14,
        KeyCode::F15 => NamedKey::F15,
        KeyCode::F16 => NamedKey::F16,
        KeyCode::F17 => NamedKey::F17,
        KeyCode::F18 => NamedKey::F18,
        KeyCode::F19 => NamedKey::F19,
        KeyCode::F20 => NamedKey::F20,
        KeyCode::Insert => NamedKey::Insert,
        KeyCode::Home => NamedKey::Home,
        KeyCode::PageUp => NamedKey::PageUp,
        KeyCode::Delete => NamedKey::Delete,
        KeyCode::End => NamedKey::End,
        KeyCode::PageDown => NamedKey::PageDown,
        KeyCode::ArrowLeft => NamedKey::ArrowLeft,
        KeyCode::ArrowRight => NamedKey::ArrowRight,
        KeyCode::ArrowDown => NamedKey::ArrowDown,
        KeyCode::ArrowUp => NamedKey::ArrowUp,
        _ => return Key::Unidentified(NativeKey::MacOS(scancode)),
    })
}

pub(crate) fn code_to_location(key: PhysicalKey) -> KeyLocation {
    let PhysicalKey::Code(code) = key else {
        return KeyLocation::Standard;
    };
    match code {
        KeyCode::SuperLeft | KeyCode::ShiftLeft | KeyCode::AltLeft | KeyCode::ControlLeft => {
            KeyLocation::Left
        }
        KeyCode::SuperRight | KeyCode::ShiftRight | KeyCode::AltRight | KeyCode::ControlRight => {
            KeyLocation::Right
        }
        KeyCode::NumLock
        | KeyCode::NumpadDecimal
        | KeyCode::NumpadMultiply
        | KeyCode::NumpadAdd
        | KeyCode::NumpadDivide
        | KeyCode::NumpadEnter
        | KeyCode::NumpadSubtract
        | KeyCode::NumpadEqual
        | KeyCode::Numpad0
        | KeyCode::Numpad1
        | KeyCode::Numpad2
        | KeyCode::Numpad3
        | KeyCode::Numpad4
        | KeyCode::Numpad5
        | KeyCode::Numpad6
        | KeyCode::Numpad7
        | KeyCode::Numpad8
        | KeyCode::Numpad9 => KeyLocation::Numpad,
        _ => KeyLocation::Standard,
    }
}

pub(crate) fn extra_function_key_to_code(scancode: u16, string: &str) -> PhysicalKey {
    match string.encode_utf16().next() {
        Some(0xf718) => PhysicalKey::Code(KeyCode::F21),
        Some(0xf719) => PhysicalKey::Code(KeyCode::F22),
        Some(0xf71a) => PhysicalKey::Code(KeyCode::F23),
        Some(0xf71b) => PhysicalKey::Code(KeyCode::F24),
        _ => PhysicalKey::Unidentified(NativeKeyCode::MacOS(scancode)),
    }
}

pub(crate) fn key_to_modifier(key: &Key) -> Option<ModifiersState> {
    match key {
        Key::Named(NamedKey::Alt) => Some(ModifiersState::ALT),
        Key::Named(NamedKey::Control) => Some(ModifiersState::CONTROL),
        Key::Named(NamedKey::Super) => Some(ModifiersState::SUPER),
        Key::Named(NamedKey::Shift) => Some(ModifiersState::SHIFT),
        _ => None,
    }
}

pub(crate) fn get_left_modifier_code(key: &Key) -> Option<KeyCode> {
    match key {
        Key::Named(NamedKey::Alt) => Some(KeyCode::AltLeft),
        Key::Named(NamedKey::Control) => Some(KeyCode::ControlLeft),
        Key::Named(NamedKey::Shift) => Some(KeyCode::ShiftLeft),
        Key::Named(NamedKey::Super) => Some(KeyCode::SuperLeft),
        _ => None,
    }
}

pub(crate) fn get_right_modifier_code(key: &Key) -> Option<KeyCode> {
    match key {
        Key::Named(NamedKey::Alt) => Some(KeyCode::AltRight),
        Key::Named(NamedKey::Control) => Some(KeyCode::ControlRight),
        Key::Named(NamedKey::Shift) => Some(KeyCode::ShiftRight),
        Key::Named(NamedKey::Super) => Some(KeyCode::SuperRight),
        _ => None,
    }
}

/// Computes modifier key events (`KeyboardInput`) for a macOS `flagsChanged:` event.
pub(crate) fn flags_changed_key_events(
    ns_event: &NSEvent,
    current: Modifiers,
    phys_mod_state: &Cell<PhysicalModifiers>,
) -> SmallBuf<WindowEvent, 2> {
    let Some(scancode) = ns_event.key_code() else { return SmallBuf::new() };
    let mut phys = phys_mod_state.get();
    let mut events = flags_changed_for_scancode(scancode, current, &mut phys);
    let time = super::gestures::event_time(ns_event);
    for ev in events.iter_mut() {
        if let WindowEvent::KeyboardInput { time: slot, .. } = ev {
            *slot = time;
        }
    }
    phys_mod_state.set(phys);
    events
}

fn flags_changed_for_scancode(
    scancode: u16,
    current: Modifiers,
    phys_mod_state: &mut PhysicalModifiers,
) -> SmallBuf<WindowEvent, 2> {
    if scancode == 0 {
        return SmallBuf::new();
    }
    let physical_key = from_macos_scancode(u32::from(scancode));
    let logical_key = code_to_key(physical_key, scancode);
    let Some(event_modifier) = key_to_modifier(&logical_key) else {
        return SmallBuf::new();
    };
    let location = code_to_location(physical_key);
    let location_mask = PhysicalModifiers::location_bit(location);
    let mut base = KeyEvent {
        physical_key,
        logical_key: logical_key.clone(),
        text: None,
        location,
        state: ElementState::Pressed,
        repeat: false,
        text_with_all_modifiers: None,
        key_without_modifiers: logical_key.clone(),
    };
    let mut phys_mod = phys_mod_state.get(&logical_key);
    let mut events = SmallBuf::new();
    if !current.state().contains(event_modifier) {
        base.state = ElementState::Released;
        if (phys_mod & PhysicalModifiers::LEFT) != 0
            && let Some(code) = get_left_modifier_code(&base.logical_key)
        {
            let mut ev = base.clone();
            ev.location = KeyLocation::Left;
            ev.physical_key = code.into();
            events.push(WindowEvent::KeyboardInput {
                device_id: super::DEVICE_ID,
                event: ev,
                is_synthetic: false,
                time: None,
            });
        }
        if (phys_mod & PhysicalModifiers::RIGHT) != 0
            && let Some(code) = get_right_modifier_code(&base.logical_key)
        {
            base.location = KeyLocation::Right;
            base.physical_key = code.into();
            events.push(WindowEvent::KeyboardInput {
                device_id: super::DEVICE_ID,
                event: base,
                is_synthetic: false,
                time: None,
            });
        }
        phys_mod = 0;
    } else {
        if phys_mod == location_mask {
            base.state = ElementState::Pressed;
        } else {
            phys_mod ^= location_mask;
            base.state = if (phys_mod & location_mask) == location_mask {
                ElementState::Pressed
            } else {
                ElementState::Released
            };
        }
        events.push(WindowEvent::KeyboardInput {
            device_id: super::DEVICE_ID,
            event: base,
            is_synthetic: false,
            time: None,
        });
    }
    phys_mod_state.set(&logical_key, phys_mod);
    events
}

#[cfg(test)]
#[path = "keyboard_tests.rs"]
mod tests;
