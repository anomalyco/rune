//! Map Android hardware keys, modifiers, and editor actions to Rune key events.

use crate::{Key, KeyEvent, MediaKey, Mods, PhysicalKeyCode};

/// Android `KeyEvent.META_SHIFT_ON | META_SHIFT_LEFT_ON | META_SHIFT_RIGHT_ON`.
pub(crate) const META_SHIFT_MASK: i32 = 0x01 | 0x40 | 0x80;
/// Android `KeyEvent.META_ALT_ON | META_ALT_LEFT_ON | META_ALT_RIGHT_ON`.
pub(crate) const META_ALT_MASK: i32 = 0x02 | 0x10 | 0x20;
/// Android `KeyEvent.META_CTRL_ON | META_CTRL_LEFT_ON | META_CTRL_RIGHT_ON`.
pub(crate) const META_CTRL_MASK: i32 = 0x1000 | 0x2000 | 0x4000;
/// Android `KeyEvent.META_META_ON | META_META_LEFT_ON | META_META_RIGHT_ON`.
pub(crate) const META_META_MASK: i32 = 0x10000 | 0x20000 | 0x40000;

/// Android `KeyCharacterMap.COMBINING_ACCENT` high bit marking a dead key.
pub(crate) const COMBINING_ACCENT: u32 = 0x8000_0000;

// Android `KeyEvent.KEYCODE_*` constants (identical to NDK `AKEYCODE_*`).
pub(crate) const KEYCODE_0: i32 = 7;
pub(crate) const KEYCODE_9: i32 = 16;
pub(crate) const KEYCODE_DPAD_UP: i32 = 19;
pub(crate) const KEYCODE_DPAD_DOWN: i32 = 20;
pub(crate) const KEYCODE_DPAD_LEFT: i32 = 21;
pub(crate) const KEYCODE_DPAD_RIGHT: i32 = 22;
pub(crate) const KEYCODE_DPAD_CENTER: i32 = 23;
pub(crate) const KEYCODE_A: i32 = 29;
pub(crate) const KEYCODE_Z: i32 = 54;
pub(crate) const KEYCODE_COMMA: i32 = 55;
pub(crate) const KEYCODE_PERIOD: i32 = 56;
pub(crate) const KEYCODE_TAB: i32 = 61;
pub(crate) const KEYCODE_SPACE: i32 = 62;
pub(crate) const KEYCODE_ENTER: i32 = 66;
pub(crate) const KEYCODE_DEL: i32 = 67;
pub(crate) const KEYCODE_GRAVE: i32 = 68;
pub(crate) const KEYCODE_MINUS: i32 = 69;
pub(crate) const KEYCODE_EQUALS: i32 = 70;
pub(crate) const KEYCODE_LEFT_BRACKET: i32 = 71;
pub(crate) const KEYCODE_RIGHT_BRACKET: i32 = 72;
pub(crate) const KEYCODE_BACKSLASH: i32 = 73;
pub(crate) const KEYCODE_SEMICOLON: i32 = 74;
pub(crate) const KEYCODE_APOSTROPHE: i32 = 75;
pub(crate) const KEYCODE_SLASH: i32 = 76;
pub(crate) const KEYCODE_MENU: i32 = 82;
pub(crate) const KEYCODE_MEDIA_PLAY_PAUSE: i32 = 85;
pub(crate) const KEYCODE_MEDIA_STOP: i32 = 86;
pub(crate) const KEYCODE_MEDIA_NEXT: i32 = 87;
pub(crate) const KEYCODE_MEDIA_PREVIOUS: i32 = 88;
pub(crate) const KEYCODE_MEDIA_REWIND: i32 = 89;
pub(crate) const KEYCODE_MEDIA_FAST_FORWARD: i32 = 90;
pub(crate) const KEYCODE_PAGE_UP: i32 = 92;
pub(crate) const KEYCODE_PAGE_DOWN: i32 = 93;
pub(crate) const KEYCODE_ESCAPE: i32 = 111;
pub(crate) const KEYCODE_FORWARD_DEL: i32 = 112;
pub(crate) const KEYCODE_CAPS_LOCK: i32 = 115;
pub(crate) const KEYCODE_SCROLL_LOCK: i32 = 116;
pub(crate) const KEYCODE_SYSRQ: i32 = 120;
pub(crate) const KEYCODE_BREAK: i32 = 121;
pub(crate) const KEYCODE_MOVE_HOME: i32 = 122;
pub(crate) const KEYCODE_MOVE_END: i32 = 123;
pub(crate) const KEYCODE_INSERT: i32 = 124;
pub(crate) const KEYCODE_FORWARD: i32 = 125;
pub(crate) const KEYCODE_MEDIA_PLAY: i32 = 126;
pub(crate) const KEYCODE_MEDIA_PAUSE: i32 = 127;
pub(crate) const KEYCODE_F1: i32 = 131;
pub(crate) const KEYCODE_F12: i32 = 142;
pub(crate) const KEYCODE_NUM_LOCK: i32 = 143;
pub(crate) const KEYCODE_NUMPAD_0: i32 = 144;
pub(crate) const KEYCODE_NUMPAD_9: i32 = 153;
pub(crate) const KEYCODE_NUMPAD_DIVIDE: i32 = 154;
pub(crate) const KEYCODE_NUMPAD_MULTIPLY: i32 = 155;
pub(crate) const KEYCODE_NUMPAD_SUBTRACT: i32 = 156;
pub(crate) const KEYCODE_NUMPAD_ADD: i32 = 157;
pub(crate) const KEYCODE_NUMPAD_DOT: i32 = 158;
pub(crate) const KEYCODE_NUMPAD_COMMA: i32 = 159;
pub(crate) const KEYCODE_NUMPAD_ENTER: i32 = 160;
pub(crate) const KEYCODE_NUMPAD_EQUALS: i32 = 161;
pub(crate) const KEYCODE_NUMPAD_LEFT_PAREN: i32 = 162;
pub(crate) const KEYCODE_NUMPAD_RIGHT_PAREN: i32 = 163;

// Android `EditorInfo.IME_ACTION_*` constants.
pub(crate) const IME_ACTION_UNSPECIFIED: i32 = 0;
pub(crate) const IME_ACTION_NONE: i32 = 1;
pub(crate) const IME_ACTION_GO: i32 = 2;
pub(crate) const IME_ACTION_SEARCH: i32 = 3;
pub(crate) const IME_ACTION_SEND: i32 = 4;
pub(crate) const IME_ACTION_NEXT: i32 = 5;
pub(crate) const IME_ACTION_DONE: i32 = 6;
pub(crate) const IME_ACTION_PREVIOUS: i32 = 7;

/// Translated Android key event with its optional US physical key code
/// (`Tx::physical_key`) and unmodified layout character (`Tx::key_base`).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MappedKey {
    pub(crate) event: KeyEvent,
    pub(crate) physical: Option<PhysicalKeyCode>,
    pub(crate) base: Option<char>,
}

/// Maps Android `KeyEvent.getMetaState()` bits to Rune `Mods`.
///
/// Android uses Ctrl as its primary shortcut modifier (`cmd = ctrl`), matching
/// Rune's non-Apple convention regardless of which host OS runs unit tests.
pub(crate) const fn map_mods(meta_state: i32) -> Mods {
    let shift = (meta_state & META_SHIFT_MASK) != 0;
    let alt = (meta_state & META_ALT_MASK) != 0;
    let ctrl = (meta_state & META_CTRL_MASK) != 0;
    let logo = (meta_state & META_META_MASK) != 0;
    Mods {
        shift,
        cmd: ctrl,
        alt,
        ctrl,
        logo,
    }
}

fn decode_unicode_char(code: i32) -> Option<char> {
    if code <= 0 || ((code as u32) & COMBINING_ACCENT) != 0 {
        return None;
    }
    let ch = char::from_u32(code as u32)?;
    (!ch.is_control()).then_some(ch)
}

fn named_key(key_code: i32) -> Option<Key> {
    Some(match key_code {
        KEYCODE_DPAD_UP => Key::Up,
        KEYCODE_DPAD_DOWN => Key::Down,
        KEYCODE_DPAD_LEFT => Key::Left,
        KEYCODE_DPAD_RIGHT => Key::Right,
        KEYCODE_TAB => Key::Tab,
        KEYCODE_DPAD_CENTER | KEYCODE_ENTER | KEYCODE_NUMPAD_ENTER => Key::Enter,
        KEYCODE_DEL => Key::Backspace,
        KEYCODE_FORWARD_DEL => Key::Delete,
        KEYCODE_MENU => Key::ContextMenu,
        KEYCODE_MEDIA_PLAY_PAUSE => Key::Media(MediaKey::PlayPause),
        KEYCODE_MEDIA_PLAY => Key::Media(MediaKey::Play),
        KEYCODE_MEDIA_PAUSE => Key::Media(MediaKey::Pause),
        KEYCODE_MEDIA_NEXT => Key::Media(MediaKey::Next),
        KEYCODE_MEDIA_PREVIOUS => Key::Media(MediaKey::Previous),
        KEYCODE_MEDIA_STOP => Key::Media(MediaKey::Stop),
        KEYCODE_MEDIA_FAST_FORWARD => Key::Media(MediaKey::FastForward),
        KEYCODE_MEDIA_REWIND => Key::Media(MediaKey::Rewind),
        KEYCODE_PAGE_UP => Key::PageUp,
        KEYCODE_PAGE_DOWN => Key::PageDown,
        KEYCODE_ESCAPE => Key::Escape,
        KEYCODE_CAPS_LOCK => Key::CapsLock,
        KEYCODE_NUM_LOCK => Key::NumLock,
        KEYCODE_SCROLL_LOCK => Key::ScrollLock,
        KEYCODE_SYSRQ => Key::PrintScreen,
        KEYCODE_BREAK => Key::Pause,
        KEYCODE_MOVE_HOME => Key::Home,
        KEYCODE_MOVE_END => Key::End,
        KEYCODE_INSERT => Key::Insert,
        KEYCODE_FORWARD => Key::BrowserForward,
        KEYCODE_F1..=KEYCODE_F12 => Key::Function((key_code - KEYCODE_F1 + 1) as u8),
        _ => return None,
    })
}

/// US-layout base ASCII character for an Android key code, used for Ctrl chords
/// (including non-ASCII hardware layouts) and synthetic `KeyEvent`s that carry
/// `unicodeChar == 0`.
fn us_base_char(key_code: i32) -> Option<char> {
    Some(match key_code {
        KEYCODE_0..=KEYCODE_9 => (b'0' + (key_code - KEYCODE_0) as u8) as char,
        KEYCODE_A..=KEYCODE_Z => (b'a' + (key_code - KEYCODE_A) as u8) as char,
        KEYCODE_COMMA => ',',
        KEYCODE_PERIOD => '.',
        KEYCODE_GRAVE => '`',
        KEYCODE_MINUS => '-',
        KEYCODE_EQUALS => '=',
        KEYCODE_LEFT_BRACKET => '[',
        KEYCODE_RIGHT_BRACKET => ']',
        KEYCODE_BACKSLASH => '\\',
        KEYCODE_SEMICOLON => ';',
        KEYCODE_APOSTROPHE => '\'',
        KEYCODE_SLASH => '/',
        KEYCODE_NUMPAD_0..=KEYCODE_NUMPAD_9 => (b'0' + (key_code - KEYCODE_NUMPAD_0) as u8) as char,
        KEYCODE_NUMPAD_DIVIDE => '/',
        KEYCODE_NUMPAD_MULTIPLY => '*',
        KEYCODE_NUMPAD_SUBTRACT => '-',
        KEYCODE_NUMPAD_ADD => '+',
        KEYCODE_NUMPAD_DOT => '.',
        KEYCODE_NUMPAD_COMMA => ',',
        KEYCODE_NUMPAD_EQUALS => '=',
        KEYCODE_NUMPAD_LEFT_PAREN => '(',
        KEYCODE_NUMPAD_RIGHT_PAREN => ')',
        _ => return None,
    })
}

fn us_shifted_char(key_code: i32) -> Option<char> {
    let base = us_base_char(key_code)?;
    Some(match key_code {
        KEYCODE_A..=KEYCODE_Z => base.to_ascii_uppercase(),
        KEYCODE_0 => ')',
        8 => '!',
        9 => '@',
        10 => '#',
        11 => '$',
        12 => '%',
        13 => '^',
        14 => '&',
        15 => '*',
        KEYCODE_9 => '(',
        KEYCODE_COMMA => '<',
        KEYCODE_PERIOD => '>',
        KEYCODE_GRAVE => '~',
        KEYCODE_MINUS => '_',
        KEYCODE_EQUALS => '+',
        KEYCODE_LEFT_BRACKET => '{',
        KEYCODE_RIGHT_BRACKET => '}',
        KEYCODE_BACKSLASH => '|',
        KEYCODE_SEMICOLON => ':',
        KEYCODE_APOSTROPHE => '"',
        KEYCODE_SLASH => '?',
        _ => base,
    })
}

fn physical_key_code(key_code: i32) -> Option<PhysicalKeyCode> {
    use PhysicalKeyCode as C;
    const DIGITS: [C; 10] = [C::Digit0, C::Digit1, C::Digit2, C::Digit3, C::Digit4, C::Digit5, C::Digit6, C::Digit7, C::Digit8, C::Digit9];
    const LETTERS: [C; 26] = [
        C::KeyA, C::KeyB, C::KeyC, C::KeyD, C::KeyE, C::KeyF, C::KeyG, C::KeyH, C::KeyI,
        C::KeyJ, C::KeyK, C::KeyL, C::KeyM, C::KeyN, C::KeyO, C::KeyP, C::KeyQ, C::KeyR,
        C::KeyS, C::KeyT, C::KeyU, C::KeyV, C::KeyW, C::KeyX, C::KeyY, C::KeyZ,
    ];
    const NUMPAD: [C; 10] = [C::Numpad0, C::Numpad1, C::Numpad2, C::Numpad3, C::Numpad4, C::Numpad5, C::Numpad6, C::Numpad7, C::Numpad8, C::Numpad9];
    const FKEYS: [C; 12] = [C::F1, C::F2, C::F3, C::F4, C::F5, C::F6, C::F7, C::F8, C::F9, C::F10, C::F11, C::F12];
    const TABLE: &[(i32, C)] = &[
        (KEYCODE_DPAD_UP, C::ArrowUp), (KEYCODE_DPAD_DOWN, C::ArrowDown), (KEYCODE_DPAD_LEFT, C::ArrowLeft), (KEYCODE_DPAD_RIGHT, C::ArrowRight),
        (KEYCODE_DPAD_CENTER, C::Enter), (KEYCODE_COMMA, C::Comma), (KEYCODE_PERIOD, C::Period), (KEYCODE_TAB, C::Tab),
        (KEYCODE_SPACE, C::Space), (KEYCODE_ENTER, C::Enter), (KEYCODE_DEL, C::Backspace), (KEYCODE_GRAVE, C::Backquote),
        (KEYCODE_MINUS, C::Minus), (KEYCODE_EQUALS, C::Equal), (KEYCODE_LEFT_BRACKET, C::BracketLeft), (KEYCODE_RIGHT_BRACKET, C::BracketRight),
        (KEYCODE_BACKSLASH, C::Backslash), (KEYCODE_SEMICOLON, C::Semicolon), (KEYCODE_APOSTROPHE, C::Quote), (KEYCODE_SLASH, C::Slash),
        (KEYCODE_MENU, C::ContextMenu), (KEYCODE_MEDIA_PLAY_PAUSE, C::MediaPlayPause), (KEYCODE_MEDIA_STOP, C::MediaStop),
        (KEYCODE_MEDIA_NEXT, C::MediaTrackNext), (KEYCODE_MEDIA_PREVIOUS, C::MediaTrackPrevious),
        (KEYCODE_PAGE_UP, C::PageUp), (KEYCODE_PAGE_DOWN, C::PageDown), (KEYCODE_ESCAPE, C::Escape), (KEYCODE_FORWARD_DEL, C::Delete),
        (KEYCODE_CAPS_LOCK, C::CapsLock), (KEYCODE_SCROLL_LOCK, C::ScrollLock), (KEYCODE_SYSRQ, C::PrintScreen), (KEYCODE_BREAK, C::Pause),
        (KEYCODE_MOVE_HOME, C::Home), (KEYCODE_MOVE_END, C::End), (KEYCODE_INSERT, C::Insert), (KEYCODE_FORWARD, C::BrowserForward),
        (KEYCODE_NUM_LOCK, C::NumLock), (KEYCODE_NUMPAD_DIVIDE, C::NumpadDivide), (KEYCODE_NUMPAD_MULTIPLY, C::NumpadMultiply),
        (KEYCODE_NUMPAD_SUBTRACT, C::NumpadSubtract), (KEYCODE_NUMPAD_ADD, C::NumpadAdd), (KEYCODE_NUMPAD_DOT, C::NumpadDecimal),
        (KEYCODE_NUMPAD_COMMA, C::NumpadComma), (KEYCODE_NUMPAD_ENTER, C::NumpadEnter), (KEYCODE_NUMPAD_EQUALS, C::NumpadEqual),
        (KEYCODE_NUMPAD_LEFT_PAREN, C::NumpadParenLeft), (KEYCODE_NUMPAD_RIGHT_PAREN, C::NumpadParenRight),
    ];
    match key_code {
        KEYCODE_0..=KEYCODE_9 => Some(DIGITS[(key_code - KEYCODE_0) as usize]),
        KEYCODE_A..=KEYCODE_Z => Some(LETTERS[(key_code - KEYCODE_A) as usize]),
        KEYCODE_F1..=KEYCODE_F12 => Some(FKEYS[(key_code - KEYCODE_F1) as usize]),
        KEYCODE_NUMPAD_0..=KEYCODE_NUMPAD_9 => Some(NUMPAD[(key_code - KEYCODE_NUMPAD_0) as usize]),
        _ => TABLE.iter().find(|&&(k, _)| k == key_code).map(|&(_, c)| c),
    }
}

fn map_command_char(key_code: i32, shift: bool, unicode_char: i32, unmodified_char: i32) -> Option<char> {
    let typed_raw = decode_unicode_char(unicode_char);
    let typed = typed_raw.filter(|c| c.is_ascii() && *c != ' ');
    let unmod = decode_unicode_char(unmodified_char).filter(|c| c.is_ascii() && *c != ' ');
    let ch = if shift {
        typed.or_else(|| match unmod {
            // Android reports unicodeChar == 0 under Ctrl; synthesize the US shifted character
            // only when the unmodified key matches the US base so non-US punctuation keeps its
            // own layout character instead of inheriting a US shifted symbol.
            Some(u) if typed_raw.is_none() && us_base_char(key_code) == Some(u) => us_shifted_char(key_code),
            Some(u) => Some(u),
            None => us_shifted_char(key_code),
        })?
    } else {
        unmod.or(typed).or_else(|| us_base_char(key_code))?
    };
    Some(ch.to_ascii_lowercase())
}

fn map_key_base(key_code: i32, unmodified_char: i32) -> Option<char> {
    decode_unicode_char(unmodified_char)
        .map(|c| if c.is_alphabetic() { crate::input::chord::lower(c) } else { c })
        .or_else(|| us_base_char(key_code))
}

/// Translates an Android `KeyEvent`'s fields into a [`MappedKey`].
///
/// - `key_code`: `event.getKeyCode()`
/// - `meta_state`: `event.getMetaState()`
/// - `unicode_char`: `event.getUnicodeChar()`
/// - `unmodified_char`: `event.getUnicodeChar(0)`
///
/// Returns `None` for system keys Rune does not intercept (Back, Home, Volume,
/// Power), standalone modifier presses, and dead keys (`COMBINING_ACCENT`).
pub(crate) fn map_key(key_code: i32, meta_state: i32, unicode_char: i32, unmodified_char: i32) -> Option<MappedKey> {
    let mods = map_mods(meta_state);
    let physical = physical_key_code(key_code);
    let wrap = |key, base| Some(MappedKey { event: KeyEvent { key, mods }, physical, base });
    if let Some(key) = named_key(key_code) {
        return wrap(key, None);
    }
    if key_code == KEYCODE_SPACE {
        let ch = if !mods.cmd && !mods.alt && !mods.logo { decode_unicode_char(unicode_char).unwrap_or(' ') } else { ' ' };
        return wrap(Key::Text(ch.to_string()), Some(' '));
    }
    let base = map_key_base(key_code, unmodified_char);
    if mods.cmd {
        return wrap(Key::Command(map_command_char(key_code, mods.shift, unicode_char, unmodified_char)?), base);
    }
    // Combining accent (dead key): wait for the composed character instead of emitting text.
    if ((unicode_char as u32) & COMBINING_ACCENT) != 0 {
        return None;
    }
    let ch = decode_unicode_char(unicode_char)
        .or_else(|| decode_unicode_char(unmodified_char))
        .or_else(|| if mods.shift { us_shifted_char(key_code) } else { us_base_char(key_code) })?;
    wrap(Key::Text(ch.to_string()), base)
}

#[cfg(test)]
pub(crate) fn map_key_event(
    key_code: i32,
    meta_state: i32,
    unicode_char: i32,
    unmodified_char: i32,
) -> Option<KeyEvent> {
    map_key(key_code, meta_state, unicode_char, unmodified_char).map(|m| m.event)
}

/// Maps an Android `EditorInfo.IME_ACTION_*` code from `InputConnection.performEditorAction`
/// to a Rune `KeyEvent`.
pub(crate) fn map_editor_action(action_code: i32) -> Option<KeyEvent> {
    match action_code {
        IME_ACTION_NONE => None,
        IME_ACTION_UNSPECIFIED
        | IME_ACTION_GO
        | IME_ACTION_SEARCH
        | IME_ACTION_SEND
        | IME_ACTION_DONE => Some(KeyEvent::from(Key::Enter)),
        IME_ACTION_NEXT => Some(KeyEvent::from(Key::Tab)),
        IME_ACTION_PREVIOUS => Some(KeyEvent {
            key: Key::Tab,
            mods: Mods {
                shift: true,
                ..Mods::default()
            },
        }),
        _ => None,
    }
}
