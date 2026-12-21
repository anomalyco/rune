//! W3C UI Events DOM `KeyboardEvent.{code, key, location}` mapping into `rune-window` keyboard types.

use web_sys::KeyboardEvent;

use crate::event::ElementState;
use crate::keyboard::{
    Key, KeyCode, KeyEvent, KeyLocation, NamedKey, NativeKey, NativeKeyCode, PhysicalKey, SmolStr,
};

/// Maps a DOM `KeyboardEvent.code` string to a [`PhysicalKey`].
pub(crate) fn physical_key(code: &str) -> PhysicalKey {
    let bytes = code.as_bytes();
    if bytes.len() < MIN_CODE_LEN || bytes.len() > MAX_CODE_LEN {
        return PhysicalKey::Unidentified(NativeKeyCode::Unidentified);
    }
    let (mut lo, mut hi) = (0usize, CODE_COUNT);
    while lo < hi {
        let mid = usize::midpoint(lo, hi);
        let start = usize::from(CODE_OFFSETS[mid]);
        let end = usize::from(CODE_OFFSETS[mid + 1]);
        match CODE_POOL[start..end].cmp(bytes) {
            core::cmp::Ordering::Less => lo = mid + 1,
            core::cmp::Ordering::Greater => hi = mid,
            core::cmp::Ordering::Equal => return PhysicalKey::Code(CODE_KEYS[mid]),
        }
    }
    PhysicalKey::Unidentified(NativeKeyCode::Unidentified)
}

/// Maps a DOM `KeyboardEvent.key` string to a logical [`Key`].
pub(crate) fn logical_key(key: &str) -> Key {
    match key {
        "Unidentified" => Key::Unidentified(NativeKey::Web(SmolStr::new_inline("Unidentified"))),
        "Dead" => Key::Dead(None),
        "Meta" => Key::Named(NamedKey::Super),
        " " => Key::Named(NamedKey::Space),
        // DOM reports the spacebar as `" "`; literal `"Space"` stays a character key.
        "Space" => Key::Character(SmolStr::new(key)),
        _ => match NamedKey::from_name(key) {
            Some(named) => Key::Named(named),
            None => Key::Character(SmolStr::new(key)),
        },
    }
}

/// Maps DOM `KeyboardEvent.location` to [`KeyLocation`].
pub(crate) fn key_location(location: u32) -> KeyLocation {
    match location {
        KeyboardEvent::DOM_KEY_LOCATION_LEFT => KeyLocation::Left,
        KeyboardEvent::DOM_KEY_LOCATION_RIGHT => KeyLocation::Right,
        KeyboardEvent::DOM_KEY_LOCATION_NUMPAD => KeyLocation::Numpad,
        _ => KeyLocation::Standard,
    }
}

/// Computes text produced by a logical DOM key (`Character`, `Tab`, `Enter`, `Space`).
pub(crate) fn key_text(logical: &Key) -> Option<SmolStr> {
    match logical {
        Key::Character(text) => Some(text.clone()),
        Key::Named(NamedKey::Tab) => Some(SmolStr::new_inline("\t")),
        Key::Named(NamedKey::Enter) => Some(SmolStr::new_inline("\r")),
        Key::Named(NamedKey::Space) => Some(SmolStr::new_inline(" ")),
        _ => None,
    }
}

/// Converts a browser [`KeyboardEvent`] into a [`KeyEvent`].
pub(crate) fn build_key_event(event: &KeyboardEvent, state: ElementState) -> KeyEvent {
    let physical = physical_key(&event.code());
    let logical = logical_key(&event.key());
    let text = key_text(&logical);
    KeyEvent {
        physical_key: physical,
        logical_key: logical.clone(),
        text: text.clone(),
        location: key_location(event.location()),
        state,
        repeat: event.repeat(),
        text_with_all_modifiers: text,
        key_without_modifiers: logical,
    }
}

const CODE_COUNT: usize = 201;

/// DOM `KeyboardEvent.code` entries (including legacy aliases) sorted by ascending ASCII bytes.
/// Compile-time source only; packed into `CODE_*` statics with zero runtime relocations.
#[rustfmt::skip]
const RAW_CODES: [(&str, KeyCode); CODE_COUNT] = [
    ("Abort", KeyCode::Abort), ("Again", KeyCode::Again), ("AltLeft", KeyCode::AltLeft),
    ("AltRight", KeyCode::AltRight), ("ArrowDown", KeyCode::ArrowDown),
    ("ArrowLeft", KeyCode::ArrowLeft), ("ArrowRight", KeyCode::ArrowRight),
    ("ArrowUp", KeyCode::ArrowUp), ("AudioVolumeDown", KeyCode::AudioVolumeDown),
    ("AudioVolumeMute", KeyCode::AudioVolumeMute), ("AudioVolumeUp", KeyCode::AudioVolumeUp),
    ("Backquote", KeyCode::Backquote), ("Backslash", KeyCode::Backslash),
    ("Backspace", KeyCode::Backspace), ("BracketLeft", KeyCode::BracketLeft),
    ("BracketRight", KeyCode::BracketRight), ("BrowserBack", KeyCode::BrowserBack),
    ("BrowserFavorites", KeyCode::BrowserFavorites), ("BrowserForward", KeyCode::BrowserForward),
    ("BrowserHome", KeyCode::BrowserHome), ("BrowserRefresh", KeyCode::BrowserRefresh),
    ("BrowserSearch", KeyCode::BrowserSearch), ("BrowserStop", KeyCode::BrowserStop),
    ("CapsLock", KeyCode::CapsLock), ("Comma", KeyCode::Comma),
    ("ContextMenu", KeyCode::ContextMenu), ("ControlLeft", KeyCode::ControlLeft),
    ("ControlRight", KeyCode::ControlRight), ("Convert", KeyCode::Convert), ("Copy", KeyCode::Copy),
    ("Cut", KeyCode::Cut), ("Delete", KeyCode::Delete), ("Digit0", KeyCode::Digit0),
    ("Digit1", KeyCode::Digit1), ("Digit2", KeyCode::Digit2), ("Digit3", KeyCode::Digit3),
    ("Digit4", KeyCode::Digit4), ("Digit5", KeyCode::Digit5), ("Digit6", KeyCode::Digit6),
    ("Digit7", KeyCode::Digit7), ("Digit8", KeyCode::Digit8), ("Digit9", KeyCode::Digit9),
    ("Eject", KeyCode::Eject), ("End", KeyCode::End), ("Enter", KeyCode::Enter),
    ("Equal", KeyCode::Equal), ("Escape", KeyCode::Escape), ("F1", KeyCode::F1),
    ("F10", KeyCode::F10), ("F11", KeyCode::F11), ("F12", KeyCode::F12), ("F13", KeyCode::F13),
    ("F14", KeyCode::F14), ("F15", KeyCode::F15), ("F16", KeyCode::F16), ("F17", KeyCode::F17),
    ("F18", KeyCode::F18), ("F19", KeyCode::F19), ("F2", KeyCode::F2), ("F20", KeyCode::F20),
    ("F21", KeyCode::F21), ("F22", KeyCode::F22), ("F23", KeyCode::F23), ("F24", KeyCode::F24),
    ("F25", KeyCode::F25), ("F26", KeyCode::F26), ("F27", KeyCode::F27), ("F28", KeyCode::F28),
    ("F29", KeyCode::F29), ("F3", KeyCode::F3), ("F30", KeyCode::F30), ("F31", KeyCode::F31),
    ("F32", KeyCode::F32), ("F33", KeyCode::F33), ("F34", KeyCode::F34), ("F35", KeyCode::F35),
    ("F4", KeyCode::F4), ("F5", KeyCode::F5), ("F6", KeyCode::F6), ("F7", KeyCode::F7),
    ("F8", KeyCode::F8), ("F9", KeyCode::F9), ("Find", KeyCode::Find), ("Fn", KeyCode::Fn),
    ("FnLock", KeyCode::FnLock), ("Help", KeyCode::Help), ("Hiragana", KeyCode::Hiragana),
    ("Home", KeyCode::Home), ("Hyper", KeyCode::Hyper), ("Insert", KeyCode::Insert),
    ("IntlBackslash", KeyCode::IntlBackslash), ("IntlRo", KeyCode::IntlRo),
    ("IntlYen", KeyCode::IntlYen), ("KanaMode", KeyCode::KanaMode), ("Katakana", KeyCode::Katakana),
    ("KeyA", KeyCode::KeyA), ("KeyB", KeyCode::KeyB), ("KeyC", KeyCode::KeyC),
    ("KeyD", KeyCode::KeyD), ("KeyE", KeyCode::KeyE), ("KeyF", KeyCode::KeyF),
    ("KeyG", KeyCode::KeyG), ("KeyH", KeyCode::KeyH), ("KeyI", KeyCode::KeyI),
    ("KeyJ", KeyCode::KeyJ), ("KeyK", KeyCode::KeyK), ("KeyL", KeyCode::KeyL),
    ("KeyM", KeyCode::KeyM), ("KeyN", KeyCode::KeyN), ("KeyO", KeyCode::KeyO),
    ("KeyP", KeyCode::KeyP), ("KeyQ", KeyCode::KeyQ), ("KeyR", KeyCode::KeyR),
    ("KeyS", KeyCode::KeyS), ("KeyT", KeyCode::KeyT), ("KeyU", KeyCode::KeyU),
    ("KeyV", KeyCode::KeyV), ("KeyW", KeyCode::KeyW), ("KeyX", KeyCode::KeyX),
    ("KeyY", KeyCode::KeyY), ("KeyZ", KeyCode::KeyZ), ("Lang1", KeyCode::Lang1),
    ("Lang2", KeyCode::Lang2), ("Lang3", KeyCode::Lang3), ("Lang4", KeyCode::Lang4),
    ("Lang5", KeyCode::Lang5), ("LaunchApp1", KeyCode::LaunchApp1),
    ("LaunchApp2", KeyCode::LaunchApp2), ("LaunchMail", KeyCode::LaunchMail),
    ("MediaPlayPause", KeyCode::MediaPlayPause), ("MediaSelect", KeyCode::MediaSelect),
    ("MediaStop", KeyCode::MediaStop), ("MediaTrackNext", KeyCode::MediaTrackNext),
    ("MediaTrackPrevious", KeyCode::MediaTrackPrevious), ("Meta", KeyCode::Meta),
    ("MetaLeft", KeyCode::SuperLeft), ("MetaRight", KeyCode::SuperRight), ("Minus", KeyCode::Minus),
    ("NonConvert", KeyCode::NonConvert), ("NumLock", KeyCode::NumLock),
    ("Numpad0", KeyCode::Numpad0), ("Numpad1", KeyCode::Numpad1), ("Numpad2", KeyCode::Numpad2),
    ("Numpad3", KeyCode::Numpad3), ("Numpad4", KeyCode::Numpad4), ("Numpad5", KeyCode::Numpad5),
    ("Numpad6", KeyCode::Numpad6), ("Numpad7", KeyCode::Numpad7), ("Numpad8", KeyCode::Numpad8),
    ("Numpad9", KeyCode::Numpad9), ("NumpadAdd", KeyCode::NumpadAdd),
    ("NumpadBackspace", KeyCode::NumpadBackspace), ("NumpadClear", KeyCode::NumpadClear),
    ("NumpadClearEntry", KeyCode::NumpadClearEntry), ("NumpadComma", KeyCode::NumpadComma),
    ("NumpadDecimal", KeyCode::NumpadDecimal), ("NumpadDivide", KeyCode::NumpadDivide),
    ("NumpadEnter", KeyCode::NumpadEnter), ("NumpadEqual", KeyCode::NumpadEqual),
    ("NumpadHash", KeyCode::NumpadHash), ("NumpadMemoryAdd", KeyCode::NumpadMemoryAdd),
    ("NumpadMemoryClear", KeyCode::NumpadMemoryClear),
    ("NumpadMemoryRecall", KeyCode::NumpadMemoryRecall),
    ("NumpadMemoryStore", KeyCode::NumpadMemoryStore),
    ("NumpadMemorySubtract", KeyCode::NumpadMemorySubtract),
    ("NumpadMultiply", KeyCode::NumpadMultiply), ("NumpadParenLeft", KeyCode::NumpadParenLeft),
    ("NumpadParenRight", KeyCode::NumpadParenRight), ("NumpadStar", KeyCode::NumpadStar),
    ("NumpadSubtract", KeyCode::NumpadSubtract), ("OSLeft", KeyCode::SuperLeft),
    ("OSRight", KeyCode::SuperRight), ("Open", KeyCode::Open), ("PageDown", KeyCode::PageDown),
    ("PageUp", KeyCode::PageUp), ("Paste", KeyCode::Paste), ("Pause", KeyCode::Pause),
    ("Period", KeyCode::Period), ("Power", KeyCode::Power), ("PrintScreen", KeyCode::PrintScreen),
    ("Props", KeyCode::Props), ("Quote", KeyCode::Quote), ("Resume", KeyCode::Resume),
    ("ScrollLock", KeyCode::ScrollLock), ("Select", KeyCode::Select),
    ("Semicolon", KeyCode::Semicolon), ("ShiftLeft", KeyCode::ShiftLeft),
    ("ShiftRight", KeyCode::ShiftRight), ("Slash", KeyCode::Slash), ("Sleep", KeyCode::Sleep),
    ("Space", KeyCode::Space), ("SuperLeft", KeyCode::SuperLeft),
    ("SuperRight", KeyCode::SuperRight), ("Suspend", KeyCode::Suspend), ("Tab", KeyCode::Tab),
    ("Turbo", KeyCode::Turbo), ("Undo", KeyCode::Undo), ("VolumeDown", KeyCode::AudioVolumeDown),
    ("VolumeMute", KeyCode::AudioVolumeMute), ("VolumeUp", KeyCode::AudioVolumeUp),
    ("WakeUp", KeyCode::WakeUp),
];

const fn total_code_len(items: &[(&str, KeyCode)]) -> usize {
    let (mut sum, mut i) = (0, 0);
    while i < items.len() {
        sum += items[i].0.len();
        i += 1;
    }
    sum
}

const fn code_len_bounds(items: &[(&str, KeyCode)]) -> (usize, usize) {
    assert!(!items.is_empty(), "web key code table must be non-empty");
    let (mut min, mut max, mut i) = (items[0].0.len(), items[0].0.len(), 1);
    while i < items.len() {
        let len = items[i].0.len();
        if len < min {
            min = len;
        }
        if len > max {
            max = len;
        }
        i += 1;
    }
    (min, max)
}

const fn bytes_lt(a: &[u8], b: &[u8]) -> bool {
    let mut i = 0;
    while i < a.len() && i < b.len() {
        if a[i] != b[i] {
            return a[i] < b[i];
        }
        i += 1;
    }
    a.len() < b.len()
}

const fn pack_code_pool<const B: usize>(items: &[(&str, KeyCode)]) -> [u8; B] {
    let (mut out, mut pos, mut i) = ([0u8; B], 0, 0);
    while i < items.len() {
        let (bytes, mut j) = (items[i].0.as_bytes(), 0);
        while j < bytes.len() {
            out[pos] = bytes[j];
            pos += 1;
            j += 1;
        }
        i += 1;
    }
    assert!(pos == B, "web key code pool length mismatch");
    out
}

const fn pack_code_offsets<const N: usize>(items: &[(&str, KeyCode)]) -> [u16; N] {
    assert!(items.len() + 1 == N, "web key code offset count mismatch");
    let (mut out, mut pos, mut i) = ([0u16; N], 0, 0);
    while i < items.len() {
        let cur = items[i].0.as_bytes();
        assert!(!cur.is_empty(), "web key code must be non-empty");
        let mut j = 0;
        while j < cur.len() {
            assert!(cur[j].is_ascii(), "web key code must be ASCII");
            j += 1;
        }
        if i > 0 {
            assert!(bytes_lt(items[i - 1].0.as_bytes(), cur), "web key codes must be strictly sorted");
        }
        assert!(pos <= u16::MAX as usize, "web key code pool exceeds u16::MAX");
        out[i] = pos as u16;
        pos += cur.len();
        i += 1;
    }
    assert!(pos <= u16::MAX as usize, "web key code pool exceeds u16::MAX");
    out[i] = pos as u16;
    out
}

const fn pack_codes<const N: usize>(items: &[(&str, KeyCode)]) -> [KeyCode; N] {
    assert!(N > 0 && items.len() == N, "web key code count mismatch");
    let (mut out, mut i) = ([items[0].1; N], 0);
    while i < items.len() {
        out[i] = items[i].1;
        i += 1;
    }
    out
}

const MIN_CODE_LEN: usize = code_len_bounds(&RAW_CODES).0;
const MAX_CODE_LEN: usize = code_len_bounds(&RAW_CODES).1;
const CODE_POOL_LEN: usize = total_code_len(&RAW_CODES);
static CODE_POOL: [u8; CODE_POOL_LEN] = pack_code_pool(&RAW_CODES);
static CODE_OFFSETS: [u16; CODE_COUNT + 1] = pack_code_offsets(&RAW_CODES);
static CODE_KEYS: [KeyCode; CODE_COUNT] = pack_codes(&RAW_CODES);
