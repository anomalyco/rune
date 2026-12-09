//! Pure Android key-event, editor-action, and `InputConnection` translation.
//!
//! Compiles on every host target so Android keycode mapping, modifier translation,
//! dead-key handling, editor actions, and `InputConnection` edit dispatch are
//! verified by unit tests off-device.

use crate::edit::Ime;
use crate::runtime::{AppDriver, RuntimeCore};
use crate::{Key, KeyEvent, MediaKey, Mods, PhysicalInput, PhysicalKeyCode};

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

/// Upper bound on synthetic Backspace/Delete key events queued by one
/// `InputConnection.deleteSurroundingText` call so a malformed IME request
/// cannot stall the UI thread.
pub(crate) const MAX_DELETE_SURROUNDING: usize = 4096;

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

/// Translated text or key action ready to apply to a Rune `RuntimeCore`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum TextInputAction {
    Ime(Ime),
    FinishCompositionFromIme,
    DeleteSurrounding { before: usize, after: usize },
    KeyDown {
        event: KeyEvent,
        physical: Option<PhysicalKeyCode>,
        base: Option<char>,
        repeat: bool,
    },
}

impl TextInputAction {
    pub(crate) fn key_down(event: KeyEvent, repeat: bool) -> Self {
        Self::KeyDown { event, physical: None, base: None, repeat }
    }

    pub(crate) fn mapped_key_down(mapped: MappedKey, repeat: bool) -> Self {
        Self::KeyDown { event: mapped.event, physical: mapped.physical, base: mapped.base, repeat }
    }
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

/// Converts `InputConnection.setComposingText(text, newCursorPosition)` into a Rune `Ime::Preedit`.
///
/// Android defines `newCursorPosition <= 0` as relative to the start of the composing text and
/// `> 0` as relative to the end of the text minus one (so `1` places the caret after the full text).
pub(crate) fn composing_text_event(text: String, new_cursor_position: i32) -> Ime {
    if text.is_empty() {
        return Ime::Preedit(String::new(), None, Vec::new());
    }
    let pos = if new_cursor_position <= 0 { 0 } else { text.len() };
    Ime::Preedit(text, Some((pos, pos)), Vec::new())
}

/// Converts `InputConnection.commitText(text, newCursorPosition)` into a Rune `Ime::Commit`.
pub(crate) fn commit_text_event(text: String) -> Ime {
    Ime::Commit(text)
}

/// Clamps a `deleteSurroundingText` character count to a safe non-negative bound.
pub(crate) fn clamp_delete_count(count: i32) -> usize {
    count.clamp(0, MAX_DELETE_SURROUNDING as i32) as usize
}

fn apply_text_input_inner(rt: &mut RuntimeCore, app: Option<&mut dyn AppDriver>, action: TextInputAction) -> bool {
    match action {
        TextInputAction::Ime(mut ev) => {
            if rt.has_secure_focus() {
                return match ev {
                    Ime::Commit(ref mut text) => rt.commit_secure_text(std::mem::take(text)),
                    _ => false,
                };
            }
            rt.ime(ev);
            true
        }
        TextInputAction::FinishCompositionFromIme => {
            if rt.has_secure_focus() {
                return false;
            }
            rt.finish_composition_from_ime();
            true
        }
        TextInputAction::DeleteSurrounding { before, after } => {
            if before == 0 && after == 0 {
                return false;
            }
            for _ in 0..before {
                rt.key(KeyEvent::from(Key::Backspace));
            }
            for _ in 0..after {
                rt.key(KeyEvent::from(Key::Delete));
            }
            true
        }
        TextInputAction::KeyDown { event, physical, base, repeat } => {
            if matches!(event.key, Key::Media(_)) && !rt.media_keys() {
                return false;
            }
            if let (Some(app), Some(key)) = (app, physical) {
                let text = match &event.key { Key::Text(t) => Some(t.clone()), _ => None };
                let base_str = base.map(String::from);
                let consumed_mods = crate::window::consumed_from(false, event.mods, text.as_deref(), base_str.as_deref());
                let input = PhysicalInput::Key { key, mods: event.mods, pressed: true, repeat, text, consumed_mods };
                return rt.physical_then(app, input, Some(event), base, None);
            }
            if repeat { rt.repeat_key(event); } else { rt.key(event); }
            true
        }
    }
}

/// Applies one translated Android text or key action to `rt`, returning whether the runtime
/// accepted work and needs a frame.
pub(crate) fn apply_text_input(rt: &mut RuntimeCore, action: TextInputAction) -> bool {
    apply_text_input_inner(rt, None, action)
}

/// Applies one translated Android text or key action with an [`AppDriver`] so hardware key
/// presses preserve `Tx::physical_key()` and `Tx::key_base()`.
pub(crate) fn apply_text_input_with_driver(rt: &mut RuntimeCore, app: &mut dyn AppDriver, action: TextInputAction) -> bool {
    apply_text_input_inner(rt, Some(app), action)
}

/// Applies one translated Android key release with an [`AppDriver`] so held-key tracking and
/// `on_key_up` handlers match the press's `Tx::physical_key()` and `Tx::key_base()`.
pub(crate) fn apply_key_up(rt: &mut RuntimeCore, app: &mut dyn AppDriver, mapped: MappedKey) -> bool {
    if matches!(mapped.event.key, Key::Media(_)) && !rt.media_keys() {
        return false;
    }
    if let Some(key) = mapped.physical {
        let mods = mapped.event.mods;
        let logical = rt.wants_key_up().then_some(mapped.event);
        let input = PhysicalInput::Key { key, mods, pressed: false, repeat: false, text: None, consumed_mods: Mods::default() };
        rt.physical_then(app, input, logical, mapped.base, None)
    } else {
        rt.key_up(app, mapped.event)
    }
}

#[cfg(target_os = "android")]
#[allow(unsafe_code)]
pub(super) mod jni {
    use std::ffi::c_void;
    use std::ptr;

    use jni_sys::{
        JNI_FALSE, JNI_TRUE, JNIEnv, JNINativeMethod, jboolean, jint, jintArray, jobject, jstring,
    };

    use super::{TextInputAction, map_editor_action, map_key};
    use crate::platform::android::ime_window::ImeEdit;
    use crate::platform::android::{bridge, host};

    pub(in crate::platform::android) fn native_methods() -> Vec<JNINativeMethod> {
        vec![
            bridge::jni_method(
                c"nativeCommitText",
                c"(Ljava/lang/String;)V",
                native_commit_text as *const () as *mut c_void,
            ),
            bridge::jni_method(
                c"nativeSetComposingText",
                c"(Ljava/lang/String;I)V",
                native_set_composing_text as *const () as *mut c_void,
            ),
            bridge::jni_method(
                c"nativeFinishComposingText",
                c"()V",
                native_finish_composing_text as *const () as *mut c_void,
            ),
            bridge::jni_method(
                c"nativeSetComposingRegion",
                c"(II)V",
                native_set_composing_region as *const () as *mut c_void,
            ),
            bridge::jni_method(
                c"nativeSetSelection",
                c"(II)V",
                native_set_selection as *const () as *mut c_void,
            ),
            bridge::jni_method(
                c"nativeDeleteSurroundingText",
                c"(II)V",
                native_delete_surrounding_text as *const () as *mut c_void,
            ),
            bridge::jni_method(
                c"nativeDeleteSurroundingTextInCodePoints",
                c"(II)V",
                native_delete_surrounding_text_in_code_points as *const () as *mut c_void,
            ),
            bridge::jni_method(
                c"nativeGetTextBeforeCursor",
                c"(I)Ljava/lang/String;",
                native_get_text_before_cursor as *const () as *mut c_void,
            ),
            bridge::jni_method(
                c"nativeGetTextAfterCursor",
                c"(I)Ljava/lang/String;",
                native_get_text_after_cursor as *const () as *mut c_void,
            ),
            bridge::jni_method(
                c"nativeGetSelectedText",
                c"()Ljava/lang/String;",
                native_get_selected_text as *const () as *mut c_void,
            ),
            bridge::jni_method(
                c"nativeGetWindowText",
                c"()Ljava/lang/String;",
                native_get_window_text as *const () as *mut c_void,
            ),
            bridge::jni_method(
                c"nativeGetSelection",
                c"()[I",
                native_get_selection as *const () as *mut c_void,
            ),
            bridge::jni_method(
                c"nativeEditorAction",
                c"(I)Z",
                native_editor_action as *const () as *mut c_void,
            ),
            bridge::jni_method(
                c"nativeKeyDown",
                c"(IIIIZ)Z",
                native_key_down as *const () as *mut c_void,
            ),
            bridge::jni_method(
                c"nativeKeyUp",
                c"(IIII)Z",
                native_key_up as *const () as *mut c_void,
            ),
        ]
    }

    unsafe extern "system" fn native_commit_text(
        env: *mut JNIEnv,
        _this: jobject,
        text: jstring,
    ) {
        bridge::jni_guard((), || {
            // SAFETY: `env` and `text` are valid JNI handles on the UI thread.
            let text = unsafe { bridge::from_jstring(env, text) }.unwrap_or_default();
            let _ = host::deliver_ime_edit(env, ImeEdit::CommitText(text));
        });
    }

    unsafe extern "system" fn native_set_composing_text(
        env: *mut JNIEnv,
        _this: jobject,
        text: jstring,
        new_cursor_position: jint,
    ) {
        bridge::jni_guard((), || {
            // SAFETY: `env` and `text` are valid JNI handles on the UI thread.
            let text = unsafe { bridge::from_jstring(env, text) }.unwrap_or_default();
            let _ = host::deliver_ime_edit(
                env,
                ImeEdit::SetComposingText {
                    text,
                    new_cursor_position,
                },
            );
        });
    }

    unsafe extern "system" fn native_finish_composing_text(env: *mut JNIEnv, _this: jobject) {
        bridge::jni_guard((), || {
            let _ = host::deliver_ime_edit(env, ImeEdit::FinishComposingText);
        });
    }

    unsafe extern "system" fn native_set_composing_region(
        env: *mut JNIEnv,
        _this: jobject,
        start: jint,
        end: jint,
    ) {
        bridge::jni_guard((), || {
            let _ = host::deliver_ime_edit(env, ImeEdit::SetComposingRegion { start, end });
        });
    }

    unsafe extern "system" fn native_set_selection(
        env: *mut JNIEnv,
        _this: jobject,
        start: jint,
        end: jint,
    ) {
        bridge::jni_guard((), || {
            let _ = host::deliver_ime_edit(env, ImeEdit::SetSelection { start, end });
        });
    }

    unsafe extern "system" fn native_delete_surrounding_text(
        env: *mut JNIEnv,
        _this: jobject,
        before: jint,
        after: jint,
    ) {
        bridge::jni_guard((), || {
            let _ = host::deliver_ime_edit(
                env,
                ImeEdit::DeleteSurrounding {
                    before,
                    after,
                    in_code_points: false,
                },
            );
        });
    }

    unsafe extern "system" fn native_delete_surrounding_text_in_code_points(
        env: *mut JNIEnv,
        _this: jobject,
        before: jint,
        after: jint,
    ) {
        bridge::jni_guard((), || {
            let _ = host::deliver_ime_edit(
                env,
                ImeEdit::DeleteSurrounding {
                    before,
                    after,
                    in_code_points: true,
                },
            );
        });
    }

    unsafe fn return_opt_jstring(env: *mut JNIEnv, text: Option<String>) -> jstring {
        let Some(s) = text else {
            return ptr::null_mut();
        };
        // SAFETY: `env` is a valid UI-thread `JNIEnv*`.
        unsafe { bridge::to_jstring(env, &s) }.unwrap_or(ptr::null_mut())
    }

    unsafe extern "system" fn native_get_text_before_cursor(
        env: *mut JNIEnv,
        _this: jobject,
        n: jint,
    ) -> jstring {
        bridge::jni_guard(ptr::null_mut(), || {
            let text = host::query_ime_window(|w| w.text_before_cursor(n)).flatten();
            // SAFETY: `env` is a valid UI-thread `JNIEnv*`.
            unsafe { return_opt_jstring(env, text) }
        })
    }

    unsafe extern "system" fn native_get_text_after_cursor(
        env: *mut JNIEnv,
        _this: jobject,
        n: jint,
    ) -> jstring {
        bridge::jni_guard(ptr::null_mut(), || {
            let text = host::query_ime_window(|w| w.text_after_cursor(n)).flatten();
            // SAFETY: `env` is a valid UI-thread `JNIEnv*`.
            unsafe { return_opt_jstring(env, text) }
        })
    }

    unsafe extern "system" fn native_get_selected_text(
        env: *mut JNIEnv,
        _this: jobject,
    ) -> jstring {
        bridge::jni_guard(ptr::null_mut(), || {
            let text = host::query_ime_window(|w| w.selected_text()).flatten();
            // SAFETY: `env` is a valid UI-thread `JNIEnv*`.
            unsafe { return_opt_jstring(env, text) }
        })
    }

    unsafe extern "system" fn native_get_window_text(
        env: *mut JNIEnv,
        _this: jobject,
    ) -> jstring {
        bridge::jni_guard(ptr::null_mut(), || {
            let text = host::query_ime_window(|w| w.window_text()).flatten();
            // SAFETY: `env` is a valid UI-thread `JNIEnv*`.
            unsafe { return_opt_jstring(env, text) }
        })
    }

    unsafe extern "system" fn native_get_selection(
        env: *mut JNIEnv,
        _this: jobject,
    ) -> jintArray {
        bridge::jni_guard(ptr::null_mut(), || {
            let Some(sel) = host::query_ime_window(|w| w.selection_state()).flatten() else {
                return ptr::null_mut();
            };
            // SAFETY: `env` is a valid UI-thread `JNIEnv*`.
            unsafe { bridge::to_jint_array(env, &sel.to_array()) }.unwrap_or(ptr::null_mut())
        })
    }

    unsafe extern "system" fn native_editor_action(
        env: *mut JNIEnv,
        _this: jobject,
        action_code: jint,
    ) -> jboolean {
        bridge::jni_guard(JNI_FALSE, || {
            let Some(event) = map_editor_action(action_code) else {
                return JNI_FALSE;
            };
            if host::deliver_text_input(env, TextInputAction::key_down(event, false)) {
                JNI_TRUE
            } else {
                JNI_FALSE
            }
        })
    }

    unsafe extern "system" fn native_key_down(
        env: *mut JNIEnv,
        _this: jobject,
        key_code: jint,
        meta_state: jint,
        unicode_char: jint,
        unmodified_char: jint,
        repeat: jboolean,
    ) -> jboolean {
        bridge::jni_guard(JNI_FALSE, || {
            let Some(mapped) = map_key(key_code, meta_state, unicode_char, unmodified_char) else {
                return JNI_FALSE;
            };
            if host::deliver_text_input(env, TextInputAction::mapped_key_down(mapped, repeat != JNI_FALSE)) {
                JNI_TRUE
            } else {
                JNI_FALSE
            }
        })
    }

    unsafe extern "system" fn native_key_up(
        env: *mut JNIEnv,
        _this: jobject,
        key_code: jint,
        meta_state: jint,
        unicode_char: jint,
        unmodified_char: jint,
    ) -> jboolean {
        bridge::jni_guard(JNI_FALSE, || {
            let Some(mapped) = map_key(key_code, meta_state, unicode_char, unmodified_char) else {
                return JNI_FALSE;
            };
            if host::deliver_key_up(env, mapped) {
                JNI_TRUE
            } else {
                JNI_FALSE
            }
        })
    }
}
