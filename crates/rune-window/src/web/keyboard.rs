//! W3C UI Events DOM `KeyboardEvent.{code, key, location}` mapping into `rune-window` keyboard types.

use core::cmp::Ordering;

use web_sys::KeyboardEvent;

use crate::event::ElementState;
use crate::keyboard::{
    Key, KeyCode, KeyEvent, KeyLocation, NamedKey, NativeKey, NativeKeyCode, PhysicalKey, SmolStr,
};

/// Maps a DOM `KeyboardEvent.code` string to a [`PhysicalKey`].
pub(crate) fn physical_key(code: &str) -> PhysicalKey {
    let bytes = code.as_bytes();
    if let Some(key) = fast_physical_key(bytes) {
        return PhysicalKey::Code(key);
    }
    if bytes.len() < MIN_CODE_LEN || bytes.len() > MAX_CODE_LEN {
        return PhysicalKey::Unidentified(NativeKeyCode::Unidentified);
    }
    let (mut lo, mut hi) = (0usize, CODE_BLOCK_COUNT);
    while lo < hi {
        let mid = usize::midpoint(lo, hi);
        match block_first_code(mid).cmp(bytes) {
            Ordering::Less => lo = mid + 1,
            Ordering::Greater => hi = mid,
            Ordering::Equal => return PhysicalKey::Code(CODE_KEYS[mid * CODE_BLOCK_SIZE]),
        }
    }
    if lo == 0 {
        return PhysicalKey::Unidentified(NativeKeyCode::Unidentified);
    }
    let block = lo - 1;
    let start_idx = block * CODE_BLOCK_SIZE;
    let end_idx = (start_idx + CODE_BLOCK_SIZE).min(CODE_COUNT);
    let mut pos = usize::from(CODE_BLOCK_OFFS[block]);
    let mut buf = [0u8; MAX_CODE_LEN];
    let (_, first_len, first_start) = decode_suffix_span(start_idx, pos);
    let first_end = first_start + first_len;
    buf[..first_len].copy_from_slice(&CODE_SUFFIXES[first_start..first_end]);
    pos = first_end;
    for idx in start_idx + 1..end_idx {
        let (shared, suffix_len, suffix_start) = decode_suffix_span(idx, pos);
        let suffix_end = suffix_start + suffix_len;
        let len = shared + suffix_len;
        buf[shared..len].copy_from_slice(&CODE_SUFFIXES[suffix_start..suffix_end]);
        pos = suffix_end;
        match buf[..len].cmp(bytes) {
            Ordering::Less => {}
            Ordering::Greater => break,
            Ordering::Equal => return PhysicalKey::Code(CODE_KEYS[idx]),
        }
    }
    PhysicalKey::Unidentified(NativeKeyCode::Unidentified)
}

#[inline]
fn decode_suffix_span(idx: usize, pos: usize) -> (usize, usize, usize) {
    let hdr = usize::from(CODE_HEADERS[idx]);
    let shared = hdr >> 4;
    let low = hdr & CODE_SUFFIX_ESCAPE;
    if low == CODE_SUFFIX_ESCAPE {
        (shared, usize::from(CODE_SUFFIXES[pos]), pos + 1)
    } else {
        (shared, low + 1, pos)
    }
}

#[inline]
fn block_first_code(block: usize) -> &'static [u8] {
    let (_, len, start) =
        decode_suffix_span(block * CODE_BLOCK_SIZE, usize::from(CODE_BLOCK_OFFS[block]));
    &CODE_SUFFIXES[start..start + len]
}

/// Fast path for regular `Key[A-Z]`, `Digit[0-9]`, `Numpad[0-9]`, `Lang[1-5]`, and `F[1-35]` codes.
#[rustfmt::skip]
fn fast_physical_key(bytes: &[u8]) -> Option<KeyCode> {
    Some(match bytes {
        [b'K', b'e', b'y', c] => match *c {
            b'A' => KeyCode::KeyA, b'B' => KeyCode::KeyB, b'C' => KeyCode::KeyC,
            b'D' => KeyCode::KeyD, b'E' => KeyCode::KeyE, b'F' => KeyCode::KeyF,
            b'G' => KeyCode::KeyG, b'H' => KeyCode::KeyH, b'I' => KeyCode::KeyI,
            b'J' => KeyCode::KeyJ, b'K' => KeyCode::KeyK, b'L' => KeyCode::KeyL,
            b'M' => KeyCode::KeyM, b'N' => KeyCode::KeyN, b'O' => KeyCode::KeyO,
            b'P' => KeyCode::KeyP, b'Q' => KeyCode::KeyQ, b'R' => KeyCode::KeyR,
            b'S' => KeyCode::KeyS, b'T' => KeyCode::KeyT, b'U' => KeyCode::KeyU,
            b'V' => KeyCode::KeyV, b'W' => KeyCode::KeyW, b'X' => KeyCode::KeyX,
            b'Y' => KeyCode::KeyY, b'Z' => KeyCode::KeyZ,
            _ => return None,
        },
        [b'D', b'i', b'g', b'i', b't', d] => match *d {
            b'0' => KeyCode::Digit0, b'1' => KeyCode::Digit1, b'2' => KeyCode::Digit2,
            b'3' => KeyCode::Digit3, b'4' => KeyCode::Digit4, b'5' => KeyCode::Digit5,
            b'6' => KeyCode::Digit6, b'7' => KeyCode::Digit7, b'8' => KeyCode::Digit8,
            b'9' => KeyCode::Digit9,
            _ => return None,
        },
        [b'N', b'u', b'm', b'p', b'a', b'd', d] => match *d {
            b'0' => KeyCode::Numpad0, b'1' => KeyCode::Numpad1, b'2' => KeyCode::Numpad2,
            b'3' => KeyCode::Numpad3, b'4' => KeyCode::Numpad4, b'5' => KeyCode::Numpad5,
            b'6' => KeyCode::Numpad6, b'7' => KeyCode::Numpad7, b'8' => KeyCode::Numpad8,
            b'9' => KeyCode::Numpad9,
            _ => return None,
        },
        [b'L', b'a', b'n', b'g', d] => match *d {
            b'1' => KeyCode::Lang1, b'2' => KeyCode::Lang2, b'3' => KeyCode::Lang3,
            b'4' => KeyCode::Lang4, b'5' => KeyCode::Lang5,
            _ => return None,
        },
        [b'F', d] if *d >= b'1' && *d <= b'9' => f_key(*d - b'0')?,
        [b'F', t, d] if *t >= b'1' && *t <= b'3' && *d >= b'0' && *d <= b'9' => {
            f_key((*t - b'0') * 10 + (*d - b'0'))?
        }
        _ => return None,
    })
}

#[rustfmt::skip]
fn f_key(n: u8) -> Option<KeyCode> {
    Some(match n {
        1 => KeyCode::F1, 2 => KeyCode::F2, 3 => KeyCode::F3, 4 => KeyCode::F4, 5 => KeyCode::F5,
        6 => KeyCode::F6, 7 => KeyCode::F7, 8 => KeyCode::F8, 9 => KeyCode::F9, 10 => KeyCode::F10,
        11 => KeyCode::F11, 12 => KeyCode::F12, 13 => KeyCode::F13, 14 => KeyCode::F14,
        15 => KeyCode::F15, 16 => KeyCode::F16, 17 => KeyCode::F17, 18 => KeyCode::F18,
        19 => KeyCode::F19, 20 => KeyCode::F20, 21 => KeyCode::F21, 22 => KeyCode::F22,
        23 => KeyCode::F23, 24 => KeyCode::F24, 25 => KeyCode::F25, 26 => KeyCode::F26,
        27 => KeyCode::F27, 28 => KeyCode::F28, 29 => KeyCode::F29, 30 => KeyCode::F30,
        31 => KeyCode::F31, 32 => KeyCode::F32, 33 => KeyCode::F33, 34 => KeyCode::F34,
        35 => KeyCode::F35,
        _ => return None,
    })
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

const CODE_COUNT: usize = 115;
const CODE_BLOCK_SIZE: usize = 8;
const CODE_BLOCK_COUNT: usize = CODE_COUNT.div_ceil(CODE_BLOCK_SIZE);
const CODE_SUFFIX_ESCAPE: usize = 0x0F;

/// Remaining DOM `KeyboardEvent.code` entries (including legacy aliases) outside
/// `fast_physical_key`, sorted by ascending ASCII bytes. Compile-time source only; packed into
/// front-coded `CODE_*` statics with zero runtime relocations.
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
    ("ControlRight", KeyCode::ControlRight), ("Convert", KeyCode::Convert),
    ("Copy", KeyCode::Copy), ("Cut", KeyCode::Cut), ("Delete", KeyCode::Delete),
    ("Eject", KeyCode::Eject), ("End", KeyCode::End), ("Enter", KeyCode::Enter),
    ("Equal", KeyCode::Equal), ("Escape", KeyCode::Escape), ("Find", KeyCode::Find),
    ("Fn", KeyCode::Fn), ("FnLock", KeyCode::FnLock), ("Help", KeyCode::Help),
    ("Hiragana", KeyCode::Hiragana), ("Home", KeyCode::Home), ("Hyper", KeyCode::Hyper),
    ("Insert", KeyCode::Insert), ("IntlBackslash", KeyCode::IntlBackslash),
    ("IntlRo", KeyCode::IntlRo), ("IntlYen", KeyCode::IntlYen), ("KanaMode", KeyCode::KanaMode),
    ("Katakana", KeyCode::Katakana), ("LaunchApp1", KeyCode::LaunchApp1),
    ("LaunchApp2", KeyCode::LaunchApp2), ("LaunchMail", KeyCode::LaunchMail),
    ("MediaPlayPause", KeyCode::MediaPlayPause), ("MediaSelect", KeyCode::MediaSelect),
    ("MediaStop", KeyCode::MediaStop), ("MediaTrackNext", KeyCode::MediaTrackNext),
    ("MediaTrackPrevious", KeyCode::MediaTrackPrevious), ("Meta", KeyCode::Meta),
    ("MetaLeft", KeyCode::SuperLeft), ("MetaRight", KeyCode::SuperRight),
    ("Minus", KeyCode::Minus), ("NonConvert", KeyCode::NonConvert), ("NumLock", KeyCode::NumLock),
    ("NumpadAdd", KeyCode::NumpadAdd), ("NumpadBackspace", KeyCode::NumpadBackspace),
    ("NumpadClear", KeyCode::NumpadClear), ("NumpadClearEntry", KeyCode::NumpadClearEntry),
    ("NumpadComma", KeyCode::NumpadComma), ("NumpadDecimal", KeyCode::NumpadDecimal),
    ("NumpadDivide", KeyCode::NumpadDivide), ("NumpadEnter", KeyCode::NumpadEnter),
    ("NumpadEqual", KeyCode::NumpadEqual), ("NumpadHash", KeyCode::NumpadHash),
    ("NumpadMemoryAdd", KeyCode::NumpadMemoryAdd),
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

const fn shared_prefix_len(a: &[u8], b: &[u8]) -> usize {
    let mut shared = 0;
    while shared < a.len() && shared < b.len() && a[shared] == b[shared] {
        shared += 1;
    }
    if shared > 15 {
        shared = 15;
    }
    shared
}

const fn packed_suffix_len(items: &[(&str, KeyCode)]) -> usize {
    let (mut sum, mut i) = (0, 0);
    while i < items.len() {
        let shared = if i % CODE_BLOCK_SIZE == 0 {
            0
        } else {
            shared_prefix_len(items[i - 1].0.as_bytes(), items[i].0.as_bytes())
        };
        let suffix_len = items[i].0.len() - shared;
        if suffix_len >= 16 {
            sum += 1;
        }
        sum += suffix_len;
        i += 1;
    }
    sum
}

const fn pack_code_blocks<const N: usize, const M: usize, const B: usize>(
    items: &[(&str, KeyCode)],
) -> ([u16; M], [u8; N], [u8; B]) {
    assert!(items.len() == N, "web key code count mismatch");
    assert!(N.div_ceil(CODE_BLOCK_SIZE) == M, "web key code block count mismatch");
    let mut block_offs = [0u16; M];
    let mut headers = [0u8; N];
    let mut suffixes = [0u8; B];
    let (mut pos, mut i) = (0, 0);
    while i < N {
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
        let shared = if i % CODE_BLOCK_SIZE == 0 {
            assert!(pos <= u16::MAX as usize, "web key code block offset exceeds u16::MAX");
            block_offs[i / CODE_BLOCK_SIZE] = pos as u16;
            0
        } else {
            shared_prefix_len(items[i - 1].0.as_bytes(), cur)
        };
        let suffix_len = cur.len() - shared;
        assert!(
            suffix_len >= 1 && suffix_len <= u8::MAX as usize,
            "web key code suffix length out of range",
        );
        let low = if suffix_len >= 16 {
            suffixes[pos] = suffix_len as u8;
            pos += 1;
            CODE_SUFFIX_ESCAPE
        } else {
            suffix_len - 1
        };
        headers[i] = ((shared as u8) << 4) | (low as u8);
        let mut k = shared;
        while k < cur.len() {
            suffixes[pos] = cur[k];
            pos += 1;
            k += 1;
        }
        i += 1;
    }
    assert!(pos == B, "web key code suffix pool length mismatch");
    assert!(pos <= u16::MAX as usize, "web key code suffix pool exceeds u16::MAX");
    (block_offs, headers, suffixes)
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
const CODE_SUFFIX_LEN: usize = packed_suffix_len(&RAW_CODES);
const PACKED_CODES: ([u16; CODE_BLOCK_COUNT], [u8; CODE_COUNT], [u8; CODE_SUFFIX_LEN]) =
    pack_code_blocks(&RAW_CODES);
static CODE_BLOCK_OFFS: [u16; CODE_BLOCK_COUNT] = PACKED_CODES.0;
static CODE_HEADERS: [u8; CODE_COUNT] = PACKED_CODES.1;
static CODE_SUFFIXES: [u8; CODE_SUFFIX_LEN] = PACKED_CODES.2;
static CODE_KEYS: [KeyCode; CODE_COUNT] = pack_codes(&RAW_CODES);
