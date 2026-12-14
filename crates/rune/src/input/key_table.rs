//! Canonical single source of truth for named keys, modifier tables, punctuation key names,
//! and keycap formatting. Shared by winit key mapping, browser DOM key events, headless scripts,
//! key chords, global shortcuts, and the `--keys` overlay.

use std::borrow::Cow;

use winit::keyboard::NamedKey;

use super::chord::{ChordKey, ChordMod, KeyPlatform};
use crate::PhysicalKeyCode;
use crate::edit::{Key, MediaKey, Mods};

/// One modifier's parse aliases (canonical first) and keycap labels per platform.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ModSpec {
    pub chord: ChordMod,
    /// Lowercase names, canonical first (`Chord`'s `Display` writes `aliases[0]`).
    pub aliases: &'static [&'static str],
    /// macOS and `--keys` overlay glyph (`⌃`, `⌥`, `⇧`, `⌘`).
    pub glyph: &'static str,
    /// Word label off macOS (`"Ctrl"`, `"Alt"`, `"Shift"`, `"Super"`).
    pub word: &'static str,
    /// Windows `Chord` word label (`"Win"` for Super, otherwise `word`).
    pub win_word: &'static str,
}

/// Modifiers in `Chord`'s canonical `Display` order: `mod`, `ctrl`, `alt`, `shift`, `super`, `hyper`.
pub(crate) const MODS: &[ModSpec] = &[
    ModSpec { chord: ChordMod::Primary, aliases: &["mod", "primary"], glyph: "⌘", word: "Ctrl", win_word: "Ctrl" },
    ModSpec { chord: ChordMod::Ctrl, aliases: &["ctrl", "control"], glyph: "⌃", word: "Ctrl", win_word: "Ctrl" },
    ModSpec { chord: ChordMod::Alt, aliases: &["alt", "option", "opt"], glyph: "⌥", word: "Alt", win_word: "Alt" },
    ModSpec { chord: ChordMod::Shift, aliases: &["shift"], glyph: "⇧", word: "Shift", win_word: "Shift" },
    ModSpec { chord: ChordMod::Super, aliases: &["super", "cmd", "command", "meta", "win", "logo"], glyph: "⌘", word: "Super", win_word: "Win" },
    ModSpec { chord: ChordMod::Hyper, aliases: &["hyper"], glyph: "Hyper", word: "Hyper", win_word: "Hyper" },
];

/// Metadata for one non-character, non-function named key across every input and display layer.
pub(crate) struct NamedKeySpec {
    pub chord: ChordKey,
    pub key: Key,
    pub winit: NamedKey,
    /// DOM `KeyboardEvent.key` name (e.g. `"ArrowLeft"`, `"Enter"`).
    pub dom_name: &'static str,
    /// Headless script key name (e.g. `"Left"`, `"Enter"`).
    pub script_name: &'static str,
    /// Lowercase chord / shortcut aliases, canonical first.
    pub aliases: &'static [&'static str],
    /// macOS keycap label.
    pub mac_label: &'static str,
    /// Non-macOS `Chord` keycap label.
    pub pc_label: &'static str,
    /// Non-macOS `Shortcut` keycap label (`"Return"` for Enter, else `pc_label`).
    pub shortcut_pc_label: &'static str,
    /// Compact `--keys` overlay cap label.
    pub overlay_label: &'static str,
}

impl NamedKeySpec {
    const fn new(
        chord: ChordKey,
        key: Key,
        winit: NamedKey,
        dom_name: &'static str,
        aliases: &'static [&'static str],
        mac_label: &'static str,
        pc_label: &'static str,
    ) -> Self {
        Self {
            chord,
            key,
            winit,
            dom_name,
            script_name: dom_name,
            aliases,
            mac_label,
            pc_label,
            shortcut_pc_label: pc_label,
            overlay_label: mac_label,
        }
    }

    const fn script(mut self, name: &'static str) -> Self { self.script_name = name; self }
    const fn shortcut_pc(mut self, label: &'static str) -> Self { self.shortcut_pc_label = label; self }
    const fn overlay(mut self, label: &'static str) -> Self { self.overlay_label = label; self }
}

/// Every non-function named key Rune handles.
pub(crate) const NAMED_KEYS: &[NamedKeySpec] = &[
    NamedKeySpec::new(ChordKey::Enter, Key::Enter, NamedKey::Enter, "Enter", &["enter", "return"], "↩", "Enter").shortcut_pc("Return"),
    NamedKeySpec::new(ChordKey::Tab, Key::Tab, NamedKey::Tab, "Tab", &["tab"], "⇥", "Tab"),
    NamedKeySpec::new(ChordKey::Escape, Key::Escape, NamedKey::Escape, "Escape", &["escape", "esc"], "⎋", "Esc"),
    NamedKeySpec::new(ChordKey::Backspace, Key::Backspace, NamedKey::Backspace, "Backspace", &["backspace"], "⌫", "Backspace"),
    NamedKeySpec::new(ChordKey::Delete, Key::Delete, NamedKey::Delete, "Delete", &["delete", "del"], "⌦", "Delete"),
    NamedKeySpec::new(ChordKey::Insert, Key::Insert, NamedKey::Insert, "Insert", &["insert", "ins"], "Insert", "Insert").overlay("Ins"),
    NamedKeySpec::new(ChordKey::Home, Key::Home, NamedKey::Home, "Home", &["home"], "↖", "Home"),
    NamedKeySpec::new(ChordKey::End, Key::End, NamedKey::End, "End", &["end"], "↘", "End"),
    NamedKeySpec::new(ChordKey::PageUp, Key::PageUp, NamedKey::PageUp, "PageUp", &["pageup", "pgup"], "⇞", "Page Up"),
    NamedKeySpec::new(ChordKey::PageDown, Key::PageDown, NamedKey::PageDown, "PageDown", &["pagedown", "pgdn"], "⇟", "Page Down"),
    NamedKeySpec::new(ChordKey::Left, Key::Left, NamedKey::ArrowLeft, "ArrowLeft", &["left", "arrowleft"], "←", "←").script("Left"),
    NamedKeySpec::new(ChordKey::Right, Key::Right, NamedKey::ArrowRight, "ArrowRight", &["right", "arrowright"], "→", "→").script("Right"),
    NamedKeySpec::new(ChordKey::Up, Key::Up, NamedKey::ArrowUp, "ArrowUp", &["up", "arrowup"], "↑", "↑").script("Up"),
    NamedKeySpec::new(ChordKey::Down, Key::Down, NamedKey::ArrowDown, "ArrowDown", &["down", "arrowdown"], "↓", "↓").script("Down"),
    NamedKeySpec::new(ChordKey::ContextMenu, Key::ContextMenu, NamedKey::ContextMenu, "ContextMenu", &["contextmenu", "menu"], "Menu", "Menu").overlay("≣"),
    NamedKeySpec::new(ChordKey::PrintScreen, Key::PrintScreen, NamedKey::PrintScreen, "PrintScreen", &["printscreen", "prtsc"], "Print Screen", "Print Screen").overlay("PrtSc"),
    NamedKeySpec::new(ChordKey::CapsLock, Key::CapsLock, NamedKey::CapsLock, "CapsLock", &["capslock"], "⇪", "Caps Lock").overlay("Caps"),
    NamedKeySpec::new(ChordKey::NumLock, Key::NumLock, NamedKey::NumLock, "NumLock", &["numlock"], "Num Lock", "Num Lock").overlay("NumLk"),
    NamedKeySpec::new(ChordKey::ScrollLock, Key::ScrollLock, NamedKey::ScrollLock, "ScrollLock", &["scrolllock"], "Scroll Lock", "Scroll Lock").overlay("ScrLk"),
    NamedKeySpec::new(ChordKey::ModeChange, Key::ModeChange, NamedKey::ModeChange, "ModeChange", &["modechange"], "Mode Change", "Mode Change").overlay("Mode"),
    NamedKeySpec::new(ChordKey::GroupNext, Key::GroupNext, NamedKey::GroupNext, "GroupNext", &["groupnext"], "Group Next", "Group Next").overlay("Grp"),
    NamedKeySpec::new(ChordKey::Pause, Key::Pause, NamedKey::Pause, "Pause", &["pause", "break"], "Pause", "Pause"),
    NamedKeySpec::new(ChordKey::Media(MediaKey::PlayPause), Key::Media(MediaKey::PlayPause), NamedKey::MediaPlayPause, "MediaPlayPause", &["mediaplaypause", "playpause"], "⏯", "Play/Pause"),
    NamedKeySpec::new(ChordKey::Media(MediaKey::Play), Key::Media(MediaKey::Play), NamedKey::MediaPlay, "MediaPlay", &["mediaplay"], "▶", "Play"),
    NamedKeySpec::new(ChordKey::Media(MediaKey::Pause), Key::Media(MediaKey::Pause), NamedKey::MediaPause, "MediaPause", &["mediapause"], "⏸", "Pause"),
    NamedKeySpec::new(ChordKey::Media(MediaKey::Next), Key::Media(MediaKey::Next), NamedKey::MediaTrackNext, "MediaTrackNext", &["mediatracknext", "medianext"], "⏭", "Next Track"),
    NamedKeySpec::new(ChordKey::Media(MediaKey::Previous), Key::Media(MediaKey::Previous), NamedKey::MediaTrackPrevious, "MediaTrackPrevious", &["mediatrackprevious", "mediaprevious", "mediaprev"], "⏮", "Previous Track"),
    NamedKeySpec::new(ChordKey::Media(MediaKey::Stop), Key::Media(MediaKey::Stop), NamedKey::MediaStop, "MediaStop", &["mediastop"], "⏹", "Stop"),
    NamedKeySpec::new(ChordKey::Media(MediaKey::FastForward), Key::Media(MediaKey::FastForward), NamedKey::MediaFastForward, "MediaFastForward", &["mediafastforward", "fastforward"], "⏩", "Fast Forward"),
    NamedKeySpec::new(ChordKey::Media(MediaKey::Rewind), Key::Media(MediaKey::Rewind), NamedKey::MediaRewind, "MediaRewind", &["mediarewind", "rewind"], "⏪", "Rewind"),
    NamedKeySpec::new(ChordKey::BrowserBack, Key::BrowserBack, NamedKey::BrowserBack, "BrowserBack", &["browserback"], "Back", "Back"),
    NamedKeySpec::new(ChordKey::BrowserForward, Key::BrowserForward, NamedKey::BrowserForward, "BrowserForward", &["browserforward"], "Forward", "Forward"),
];

const WINIT_FUNCTION_KEYS: &[NamedKey] = &[
    NamedKey::F1, NamedKey::F2, NamedKey::F3, NamedKey::F4, NamedKey::F5, NamedKey::F6,
    NamedKey::F7, NamedKey::F8, NamedKey::F9, NamedKey::F10, NamedKey::F11, NamedKey::F12,
    NamedKey::F13, NamedKey::F14, NamedKey::F15, NamedKey::F16, NamedKey::F17, NamedKey::F18,
    NamedKey::F19, NamedKey::F20, NamedKey::F21, NamedKey::F22, NamedKey::F23, NamedKey::F24,
];

/// Printable punctuation keys whose stable name differs from their symbol.
pub(crate) const PUNCTUATION: &[(char, &str, &str)] = &[
    ('-', "minus", "-"),
    ('=', "equal", "="),
    (',', "comma", ","),
    ('.', "period", "."),
    ('/', "slash", "/"),
    (';', "semicolon", ";"),
    ('\'', "quote", "'"),
    ('[', "bracketleft", "["),
    (']', "bracketright", "]"),
    ('\\', "backslash", "\\"),
    ('`', "backquote", "`"),
];

// ── Modifiers ────────────────────────────────────────────────────────────────

/// Builds `Mods` from raw platform modifier keys: `cmd` follows Super on macOS, Ctrl on
/// Windows/Linux, and either Super or Ctrl on `wasm32`.
pub(crate) const fn mods_from_keys(shift: bool, ctrl: bool, alt: bool, logo: bool) -> Mods {
    let cmd = if cfg!(target_arch = "wasm32") {
        logo || ctrl
    } else if cfg!(any(target_os = "macos", target_os = "ios")) {
        logo
    } else {
        ctrl
    };
    Mods { shift, cmd, alt, ctrl, logo }
}

/// Builds `Mods` for browser DOM bridge events: either Meta/Super or Ctrl is `cmd` on the web,
/// while native test hosts match `mods_from_keys` so `held` never aliases Ctrl onto Super on macOS.
#[cfg_attr(not(all(target_arch = "wasm32", target_os = "unknown")), allow(dead_code))]
pub(crate) const fn web_mods(shift: bool, ctrl: bool, alt: bool, logo: bool) -> Mods {
    let cmd = if cfg!(all(target_arch = "wasm32", target_os = "unknown")) {
        logo || ctrl
    } else if cfg!(any(target_os = "macos", target_os = "ios")) {
        logo
    } else {
        ctrl
    };
    Mods { shift, cmd, alt, ctrl, logo }
}

/// Builds `Mods` for a headless script step (`"key"`, `"key-up"`, `"wheel"`).
///
/// - `cmd: true` sets the cross-platform primary shortcut modifier (`Mods::cmd`) alongside `logo`
///   (Command) on macOS/iOS and alongside `ctrl` (Control) on Linux and Windows. Use `"cmd": true`
///   in scripts for portable application shortcuts such as Command+S / Ctrl+S.
/// - `ctrl: true` sets physical Control (`Mods::ctrl`) without setting `Mods::cmd`: on Linux
///   and Windows it still matches `mod+...` via `Chord::matches`, but handlers checking `Mods::cmd`
///   (or `Key::Command`) will not see `cmd` set and `ctrl: true` will not match `mod+...` on
///   macOS/iOS. Use `ctrl: true` only for bindings that explicitly require physical Control.
pub(crate) const fn mods_from_script(shift: bool, ctrl: bool, alt: bool, logo: bool, cmd: bool) -> Mods {
    let mac = cfg!(any(target_os = "macos", target_os = "ios"));
    Mods { shift, cmd, alt, ctrl: ctrl || (cmd && !mac), logo: logo || (cmd && mac) }
}

pub(crate) const fn mod_spec(m: ChordMod) -> &'static ModSpec {
    match m {
        ChordMod::Primary => &MODS[0],
        ChordMod::Ctrl => &MODS[1],
        ChordMod::Alt => &MODS[2],
        ChordMod::Shift => &MODS[3],
        ChordMod::Super => &MODS[4],
        ChordMod::Hyper => &MODS[5],
    }
}

/// Parses a lowercased modifier name (`"mod"`, `"ctrl"`, `"option"`, `"cmd"`, ...).
pub(crate) fn modifier_named(name: &str) -> Option<ChordMod> {
    MODS.iter().find(|m| m.aliases.contains(&name)).map(|m| m.chord)
}

/// A modifier's keycap label for `Chord::keycaps_on(platform)`.
pub(crate) fn modifier_label(m: ChordMod, platform: KeyPlatform) -> &'static str {
    let s = mod_spec(m);
    match platform {
        KeyPlatform::Mac => s.glyph,
        KeyPlatform::Windows => s.win_word,
        KeyPlatform::Linux => s.word,
    }
}

fn held_mod_specs(m: Mods) -> impl Iterator<Item = &'static ModSpec> {
    let mac = cfg!(any(target_os = "macos", target_os = "ios"));
    [
        (m.ctrl || (!mac && m.cmd), ChordMod::Ctrl),
        (m.alt, ChordMod::Alt),
        (m.shift, ChordMod::Shift),
        (m.logo || (mac && m.cmd), ChordMod::Super),
    ]
    .into_iter()
    .filter(|&(on, _)| on).map(|(_, cm)| mod_spec(cm))
}

/// Apple's order: Control, Option, Shift, Command (`⌃⌥⇧⌘`), for the `--keys` overlay.
/// `cmd` folds into Control off macOS and Command on macOS.
pub(crate) fn modifier_glyphs(m: Mods) -> String {
    held_mod_specs(m).map(|s| s.glyph).collect()
}

/// Localizes a keycap word longer than one character (`"Ctrl"`, `"Shift"`, `"Page Up"`,
/// `"Space"`, `"F5"`) through [`crate::Label::Key`]. Single characters and macOS glyphs stay
/// untouched so native key equivalents never pick up a translated word.
fn key_word(word: &str) -> String {
    let multi = if word.is_ascii() {
        word.len() > 1
    } else {
        word.len() > 4 || word.chars().nth(1).is_some()
    };
    if multi {
        crate::labels::label(crate::Label::Key(word))
    } else {
        word.to_owned()
    }
}

/// Keycaps for held modifiers (`rune::modifier_keycaps`): glyphs on macOS, localized words elsewhere.
pub(crate) fn modifier_keycaps(m: Mods) -> Vec<String> {
    let mac = cfg!(any(target_os = "macos", target_os = "ios"));
    held_mod_specs(m).map(|s| if mac { s.glyph.to_owned() } else { key_word(s.word) }).collect()
}

// ── Named & Function Keys ────────────────────────────────────────────────────

/// Parses `"F1"`..`"F24"` (with `prefix = 'F'`) or `"f1"`..`"f24"` (with `prefix = 'f'`),
/// rejecting `"F0"`, `"F01"`, `"F+1"`, and `"F25"`.
pub(crate) fn parse_function_key(s: &str, prefix: char) -> Option<u8> {
    let digits = s.strip_prefix(prefix)?.as_bytes();
    let n = match digits {
        [d @ b'1'..=b'9'] => d - b'0',
        [d1 @ b'1'..=b'2', d2 @ b'0'..=b'9'] => (d1 - b'0') * 10 + (d2 - b'0'),
        _ => return None,
    };
    (1..=24).contains(&n).then_some(n)
}

/// Maps a winit `NamedKey` to a Rune `Key`.
pub(crate) fn key_from_winit(n: NamedKey) -> Option<Key> {
    if n == NamedKey::Space { return Some(Key::Text(" ".into())); }
    if let Some(i) = WINIT_FUNCTION_KEYS.iter().position(|&f| f == n) {
        return Some(Key::Function((i + 1) as u8));
    }
    NAMED_KEYS.iter().find(|k| k.winit == n).map(|k| k.key.clone())
}

/// Maps a DOM `KeyboardEvent.key` or headless script key name (including `"F1"`–`"F24"`) to a
/// Rune `Key`. Case-sensitive (`"Enter"`, `"ArrowLeft"` / `"Left"`, `"F1"`..`"F24"`).
pub(crate) fn named_key_from_str(name: &str) -> Option<Key> {
    if let Some(n) = parse_function_key(name, 'F') {
        return Some(Key::Function(n));
    }
    NAMED_KEYS.iter().find(|k| k.dom_name == name || k.script_name == name).map(|k| k.key.clone())
}

/// The DOM `KeyboardEvent.key` name of `key`: a character key's text, `"F1"`..`"F24"`, or
/// the named key's DOM name (`"ArrowLeft"`, `"Enter"`, `"MediaPlayPause"`). `None` for a key
/// with no DOM name Rune knows (a lone modifier).
pub fn dom_key(key: &Key) -> Option<Cow<'static, str>> {
    match key {
        Key::Text(t) => Some(Cow::Owned(t.clone())),
        Key::Command(c) => Some(Cow::Owned(c.to_string())),
        Key::Function(n) => Some(Cow::Owned(format!("F{n}"))),
        _ => NAMED_KEYS.iter().find(|k| k.key == *key).map(|k| Cow::Borrowed(k.dom_name)),
    }
}

/// The `Key` for a DOM `KeyboardEvent.key` name: one character as `Key::Text`, `"F1"`..`"F24"`,
/// or a named key's DOM name. Case-sensitive; `None` for names Rune doesn't handle.
pub fn key_from_dom(name: &str) -> Option<Key> {
    if let Some(n) = parse_function_key(name, 'F') { return Some(Key::Function(n)); }
    if let Some(k) = NAMED_KEYS.iter().find(|k| k.dom_name == name) { return Some(k.key.clone()); }
    let single_char = match name.len() {
        1 => true,
        2..=4 if !name.as_bytes()[0].is_ascii() => name.chars().nth(1).is_none(),
        _ => false,
    };
    single_char.then(|| Key::Text(name.to_owned()))
}

// ── Physical Key Codes (W3C UI Events `KeyboardEvent.code`) ──────────────────

macro_rules! dom_code_table {
    ($($variant:ident => $name:literal),* $(,)?) => {
        /// The W3C UI Events `KeyboardEvent.code` name of `key` (`"KeyA"`, `"ShiftLeft"`,
        /// `"Numpad0"`, `"IntlBackslash"`, `"MetaLeft"` for [`PhysicalKeyCode::SuperLeft`]),
        /// or `None` for keys without a W3C `code` value (such as [`PhysicalKeyCode::Meta`]).
        ///
        /// ```
        /// use rune::{PhysicalKeyCode, dom_code};
        ///
        /// assert_eq!(dom_code(PhysicalKeyCode::KeyA), Some("KeyA"));
        /// assert_eq!(dom_code(PhysicalKeyCode::SuperLeft), Some("MetaLeft"));
        /// assert_eq!(dom_code(PhysicalKeyCode::IntlBackslash), Some("IntlBackslash"));
        /// assert_eq!(dom_code(PhysicalKeyCode::Meta), None);
        /// ```
        pub const fn dom_code(key: PhysicalKeyCode) -> Option<&'static str> {
            match key {
                $(PhysicalKeyCode::$variant => Some($name),)*
                _ => None,
            }
        }

        /// The [`PhysicalKeyCode`] for a W3C UI Events `KeyboardEvent.code` name (`"KeyA"`,
        /// `"MetaLeft"`, `"Numpad0"`, `"IntlBackslash"`). Case-sensitive; `None` for unknown
        /// or unmapped names.
        ///
        /// ```
        /// use rune::{PhysicalKeyCode, physical_key_from_dom};
        ///
        /// assert_eq!(physical_key_from_dom("KeyA"), Some(PhysicalKeyCode::KeyA));
        /// assert_eq!(physical_key_from_dom("MetaLeft"), Some(PhysicalKeyCode::SuperLeft));
        /// assert_eq!(physical_key_from_dom("SuperLeft"), None);
        /// ```
        pub fn physical_key_from_dom(code: &str) -> Option<PhysicalKeyCode> {
            match code {
                $($name => Some(PhysicalKeyCode::$variant),)*
                _ => None,
            }
        }

        #[cfg(test)]
        const DOM_CODES: &[(PhysicalKeyCode, &str)] = &[
            $((PhysicalKeyCode::$variant, $name),)*
        ];
    };
}

dom_code_table! {
    // Writing system keys
    Backquote => "Backquote", Backslash => "Backslash", BracketLeft => "BracketLeft", BracketRight => "BracketRight", Comma => "Comma",
    Digit0 => "Digit0", Digit1 => "Digit1", Digit2 => "Digit2", Digit3 => "Digit3", Digit4 => "Digit4",
    Digit5 => "Digit5", Digit6 => "Digit6", Digit7 => "Digit7", Digit8 => "Digit8", Digit9 => "Digit9",
    Equal => "Equal", IntlBackslash => "IntlBackslash", IntlRo => "IntlRo", IntlYen => "IntlYen",
    KeyA => "KeyA", KeyB => "KeyB", KeyC => "KeyC", KeyD => "KeyD", KeyE => "KeyE", KeyF => "KeyF", KeyG => "KeyG",
    KeyH => "KeyH", KeyI => "KeyI", KeyJ => "KeyJ", KeyK => "KeyK", KeyL => "KeyL", KeyM => "KeyM", KeyN => "KeyN",
    KeyO => "KeyO", KeyP => "KeyP", KeyQ => "KeyQ", KeyR => "KeyR", KeyS => "KeyS", KeyT => "KeyT", KeyU => "KeyU",
    KeyV => "KeyV", KeyW => "KeyW", KeyX => "KeyX", KeyY => "KeyY", KeyZ => "KeyZ",
    Minus => "Minus", Period => "Period", Quote => "Quote", Semicolon => "Semicolon", Slash => "Slash",
    // Functional keys
    AltLeft => "AltLeft", AltRight => "AltRight", Backspace => "Backspace", CapsLock => "CapsLock", ContextMenu => "ContextMenu",
    ControlLeft => "ControlLeft", ControlRight => "ControlRight", Enter => "Enter",
    SuperLeft => "MetaLeft", SuperRight => "MetaRight", ShiftLeft => "ShiftLeft", ShiftRight => "ShiftRight",
    Space => "Space", Tab => "Tab",
    Convert => "Convert", KanaMode => "KanaMode", Lang1 => "Lang1", Lang2 => "Lang2", Lang3 => "Lang3", Lang4 => "Lang4", Lang5 => "Lang5", NonConvert => "NonConvert",
    // Control pad & arrow pad
    Delete => "Delete", End => "End", Help => "Help", Home => "Home", Insert => "Insert", PageDown => "PageDown", PageUp => "PageUp",
    ArrowDown => "ArrowDown", ArrowLeft => "ArrowLeft", ArrowRight => "ArrowRight", ArrowUp => "ArrowUp",
    // Numpad
    NumLock => "NumLock",
    Numpad0 => "Numpad0", Numpad1 => "Numpad1", Numpad2 => "Numpad2", Numpad3 => "Numpad3", Numpad4 => "Numpad4",
    Numpad5 => "Numpad5", Numpad6 => "Numpad6", Numpad7 => "Numpad7", Numpad8 => "Numpad8", Numpad9 => "Numpad9",
    NumpadAdd => "NumpadAdd", NumpadBackspace => "NumpadBackspace", NumpadClear => "NumpadClear", NumpadClearEntry => "NumpadClearEntry",
    NumpadComma => "NumpadComma", NumpadDecimal => "NumpadDecimal", NumpadDivide => "NumpadDivide", NumpadEnter => "NumpadEnter",
    NumpadEqual => "NumpadEqual", NumpadHash => "NumpadHash",
    NumpadMemoryAdd => "NumpadMemoryAdd", NumpadMemoryClear => "NumpadMemoryClear", NumpadMemoryRecall => "NumpadMemoryRecall",
    NumpadMemoryStore => "NumpadMemoryStore", NumpadMemorySubtract => "NumpadMemorySubtract",
    NumpadMultiply => "NumpadMultiply", NumpadParenLeft => "NumpadParenLeft", NumpadParenRight => "NumpadParenRight",
    NumpadStar => "NumpadStar", NumpadSubtract => "NumpadSubtract",
    // Function section
    Escape => "Escape", Fn => "Fn", FnLock => "FnLock", PrintScreen => "PrintScreen", ScrollLock => "ScrollLock", Pause => "Pause",
    F1 => "F1", F2 => "F2", F3 => "F3", F4 => "F4", F5 => "F5", F6 => "F6", F7 => "F7", F8 => "F8", F9 => "F9", F10 => "F10",
    F11 => "F11", F12 => "F12", F13 => "F13", F14 => "F14", F15 => "F15", F16 => "F16", F17 => "F17", F18 => "F18", F19 => "F19", F20 => "F20",
    F21 => "F21", F22 => "F22", F23 => "F23", F24 => "F24", F25 => "F25", F26 => "F26", F27 => "F27", F28 => "F28", F29 => "F29", F30 => "F30",
    F31 => "F31", F32 => "F32", F33 => "F33", F34 => "F34", F35 => "F35",
    // Media keys
    BrowserBack => "BrowserBack", BrowserFavorites => "BrowserFavorites", BrowserForward => "BrowserForward", BrowserHome => "BrowserHome",
    BrowserRefresh => "BrowserRefresh", BrowserSearch => "BrowserSearch", BrowserStop => "BrowserStop",
    Eject => "Eject", LaunchApp1 => "LaunchApp1", LaunchApp2 => "LaunchApp2", LaunchMail => "LaunchMail",
    MediaPlayPause => "MediaPlayPause", MediaSelect => "MediaSelect", MediaStop => "MediaStop", MediaTrackNext => "MediaTrackNext", MediaTrackPrevious => "MediaTrackPrevious",
    Power => "Power", Sleep => "Sleep", AudioVolumeDown => "AudioVolumeDown", AudioVolumeMute => "AudioVolumeMute", AudioVolumeUp => "AudioVolumeUp", WakeUp => "WakeUp",
    // Legacy, non-standard and special keys
    Hyper => "Hyper", Turbo => "Turbo", Abort => "Abort", Resume => "Resume", Suspend => "Suspend",
    Again => "Again", Copy => "Copy", Cut => "Cut", Find => "Find", Open => "Open", Paste => "Paste", Props => "Props", Select => "Select", Undo => "Undo",
    Hiragana => "Hiragana", Katakana => "Katakana",
}

fn named_by_alias(alias: &str) -> Option<&'static NamedKeySpec> {
    NAMED_KEYS.iter().find(|k| k.aliases.contains(&alias))
}

/// Lowercase chord / shortcut alias to `ChordKey` (non-function named keys).
pub(crate) fn chord_key_named(name: &str) -> Option<ChordKey> {
    named_by_alias(name).map(|k| k.chord)
}

/// Converts a named or function `Key` to its `ChordKey`.
pub(crate) fn chord_key_from_key(key: &Key) -> Option<ChordKey> {
    if let Key::Function(n) = key { return Some(ChordKey::Function(*n)); }
    NAMED_KEYS.iter().find(|k| k.key == *key).map(|k| k.chord)
}

/// Canonical lowercase name for a named `ChordKey` (`Chord`'s `Display`).
pub(crate) fn chord_key_canonical(key: ChordKey) -> &'static str {
    NAMED_KEYS.iter().find(|k| k.chord == key).map_or("", |k| k.aliases[0])
}

/// Keycap label for a named `ChordKey` on `platform` (`Chord::keycaps_on`).
pub(crate) fn chord_key_label(key: ChordKey, platform: KeyPlatform) -> &'static str {
    let mac = platform == KeyPlatform::Mac;
    NAMED_KEYS.iter().find(|k| k.chord == key).map_or("", |k| if mac { k.mac_label } else { k.pc_label })
}

/// Normalizes a lowercase named-key alias (`"esc"` → `"escape"`, `"arrowleft"` → `"left"`).
pub(crate) fn canonical_named_alias(alias: &str) -> Option<&'static str> {
    named_by_alias(alias).map(|k| k.aliases[0])
}

/// Keycap label for a `Shortcut`'s stable lowercase named/function key (`"space"`, `"f5"`,
/// `"enter"`, `"left"`, ...). Returns `None` for letters, digits, and punctuation. Multi-character
/// words resolve through [`crate::Label::Key`]; single characters and macOS glyphs stay as given.
pub(crate) fn shortcut_named_label(name: &str) -> Option<String> {
    if name == "space" { return Some(key_word("Space")); }
    if let Some(n) = parse_function_key(name, 'f') { return Some(key_word(&format!("F{n}"))); }
    let spec = named_by_alias(name)?;
    Some(key_word(if cfg!(any(target_os = "macos", target_os = "ios")) { spec.mac_label } else { spec.shortcut_pc_label }))
}

/// Compact cap glyph for a named `Key` in the `--keys` overlay.
pub(crate) fn overlay_key_label(key: &Key) -> Option<&'static str> {
    NAMED_KEYS.iter().find(|k| k.key == *key).map(|k| k.overlay_label)
}

/// Compact cap label for a `Shortcut`'s stable lowercase key name in the `--keys` overlay.
pub(crate) fn overlay_named_label(name: &str) -> String {
    if name == "space" { return "␣".to_owned(); }
    if let Some(spec) = named_by_alias(name) { return spec.overlay_label.to_owned(); }
    if let Some(sym) = punctuation_symbol(name) { return sym.to_owned(); }
    title_case(name)
}

// ── Punctuation & Character Names ────────────────────────────────────────────

/// Parses a lowercased character name in a `Chord` string (`"space"`, `"plus"`, `"minus"`, ...).
pub(crate) fn char_named(name: &str) -> Option<char> {
    match name {
        "space" => Some(' '),
        "plus" => Some('+'),
        _ => PUNCTUATION.iter().find(|p| p.1 == name).map(|p| p.0),
    }
}

/// Canonical name for a character in `Chord`'s `Display` (`' '` → `"space"`, `'+'` → `"plus"`,
/// `','` → `"comma"`, ...).
pub(crate) fn char_name(c: char) -> Option<&'static str> {
    match c {
        ' ' => Some("space"),
        '+' => Some("plus"),
        _ => PUNCTUATION.iter().find(|p| p.0 == c).map(|p| p.1),
    }
}

/// Maps a stable punctuation name (`"minus"`, `"bracketleft"`) to its US symbol (`"-"`, `"["`).
pub(crate) fn punctuation_symbol(name: &str) -> Option<&'static str> {
    PUNCTUATION.iter().find(|p| p.1 == name).map(|p| p.2)
}

/// Maps a US punctuation symbol (`"-"`, `"["`) to its stable name (`"minus"`, `"bracketleft"`).
pub(crate) fn punctuation_name(sym: &str) -> Option<&'static str> {
    PUNCTUATION.iter().find(|p| p.2 == sym).map(|p| p.1)
}

// ── Keycap Capitalization ────────────────────────────────────────────────────

/// Capitalizes a single character for a keycap ("k" → "K"), leaving characters whose uppercase
/// isn't one reversible character ("ß", Turkish "ı") untouched.
pub(crate) fn cap_char(c: char) -> char {
    if c.is_ascii() {
        return c.to_ascii_uppercase();
    }
    let mut upper = c.to_uppercase();
    let (Some(u), None) = (upper.next(), upper.next()) else { return c };
    let mut lower = u.to_lowercase();
    if (lower.next(), lower.next()) == (Some(c), None) { u } else { c }
}

/// Capitalizes a single-character keycap label ("k" → "K"); multi-character labels stay as given.
pub(crate) fn capital_keycap(label: &str) -> String {
    if label.len() == 1 {
        return String::from(char::from(label.as_bytes()[0].to_ascii_uppercase()));
    }
    if label.is_empty() || label.len() > 4 || label.as_bytes()[0].is_ascii() {
        return label.to_owned();
    }
    let mut chars = label.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) => String::from(cap_char(c)),
        _ => label.to_owned(),
    }
}

/// Title-cases a keycap label ("k" → "K", "capslock" → "Capslock", "SPACE" → "Space"),
/// leaving characters whose capital doesn't roundtrip ("ß", Turkish "ı") as typed.
pub(crate) fn title_case(name: &str) -> String {
    if name.is_empty() {
        return String::new();
    }
    if name.is_ascii() {
        let mut out = String::with_capacity(name.len());
        let bytes = name.as_bytes();
        out.push(char::from(bytes[0].to_ascii_uppercase()));
        for &b in &bytes[1..] {
            out.push(char::from(b.to_ascii_lowercase()));
        }
        return out;
    }
    let mut chars = name.chars();
    let Some(first) = chars.next() else { return String::new() };
    let rest = chars.as_str();
    let mut out = String::with_capacity(name.len());
    out.push(cap_char(first));
    if rest.is_ascii() {
        for &b in rest.as_bytes() {
            out.push(char::from(b.to_ascii_lowercase()));
        }
    } else {
        out.push_str(&rest.to_lowercase());
    }
    out
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn tables_have_unique_entries_and_consistent_mappings() {
        let mut mod_aliases = HashSet::new();
        for (i, m) in MODS.iter().enumerate() {
            assert_eq!(mod_spec(m.chord).chord, m.chord);
            assert_eq!(MODS[i].chord, m.chord);
            assert!(!m.aliases.is_empty());
            for &a in m.aliases {
                assert!(mod_aliases.insert(a), "duplicate modifier alias: {a}");
                assert_eq!(modifier_named(a), Some(m.chord));
            }
        }

        let mut key_aliases = HashSet::new();
        let mut chords = HashSet::new();
        let mut winit_keys = HashSet::new();
        for k in NAMED_KEYS {
            assert!(chords.insert(k.chord), "duplicate ChordKey: {:?}", k.chord);
            assert!(winit_keys.insert(k.winit), "duplicate NamedKey: {:?}", k.winit);
            assert_eq!(key_from_winit(k.winit), Some(k.key.clone()));
            assert_eq!(named_key_from_str(k.dom_name), Some(k.key.clone()));
            assert_eq!(dom_key(&k.key).as_deref(), Some(k.dom_name));
            assert_eq!(key_from_dom(k.dom_name), Some(k.key.clone()));
            assert_eq!(named_key_from_str(k.script_name), Some(k.key.clone()));
            assert_eq!(chord_key_from_key(&k.key), Some(k.chord));
            assert_eq!(chord_key_canonical(k.chord), k.aliases[0]);
            assert_eq!(overlay_key_label(&k.key), Some(k.overlay_label));
            assert_eq!(overlay_named_label(k.aliases[0]), k.overlay_label);
            for &a in k.aliases {
                assert!(key_aliases.insert(a), "duplicate key alias: {a}");
                assert_eq!(chord_key_named(a), Some(k.chord));
                assert_eq!(canonical_named_alias(a), Some(k.aliases[0]));
            }
        }

        assert_eq!(WINIT_FUNCTION_KEYS.len(), 24);
        for n in 1..=24u8 {
            let f_upper = format!("F{n}");
            let f_lower = format!("f{n}");
            assert_eq!(key_from_winit(WINIT_FUNCTION_KEYS[(n - 1) as usize]), Some(Key::Function(n)));
            assert_eq!(named_key_from_str(&f_upper), Some(Key::Function(n)));
            assert_eq!(key_from_dom(&f_upper), Some(Key::Function(n)));
            assert_eq!(dom_key(&Key::Function(n)).as_deref(), Some(f_upper.as_str()));
            assert_eq!(parse_function_key(&f_upper, 'F'), Some(n));
            assert_eq!(parse_function_key(&f_lower, 'f'), Some(n));
            assert_eq!(shortcut_named_label(&f_lower), Some(f_upper));
        }
        for bad in ["F", "F0", "F01", "F+1", "F25", "f1"] {
            assert_eq!(named_key_from_str(bad), None, "should reject {bad:?}");
        }
        for text in ["a", "A", " ", "é"] {
            assert_eq!(key_from_dom(text), Some(Key::Text(text.into())));
            assert_eq!(dom_key(&Key::Text(text.into())).as_deref(), Some(text));
        }
        assert_eq!(key_from_dom("Left"), None, "script names aren't DOM names");
        assert_eq!(key_from_dom("Shift"), None);
    }

    #[test]
    fn punctuation_and_keycap_formatting_match_every_platform() {
        for &(ch, name, sym) in PUNCTUATION {
            assert_eq!(char_named(name), Some(ch));
            assert_eq!(char_name(ch), Some(name));
            assert_eq!(punctuation_symbol(name), Some(sym));
            assert_eq!(punctuation_name(sym), Some(name));
            assert_eq!(overlay_named_label(name), sym);
        }
        assert_eq!(char_named("space"), Some(' '));
        assert_eq!(char_named("plus"), Some('+'));
        assert_eq!(char_name(' '), Some("space"));
        assert_eq!(char_name('+'), Some("plus"));

        assert_eq!(modifier_label(ChordMod::Super, KeyPlatform::Mac), "⌘");
        assert_eq!(modifier_label(ChordMod::Super, KeyPlatform::Windows), "Win");
        assert_eq!(modifier_label(ChordMod::Super, KeyPlatform::Linux), "Super");
        assert_eq!(chord_key_label(ChordKey::Enter, KeyPlatform::Mac), "↩");
        assert_eq!(chord_key_label(ChordKey::Enter, KeyPlatform::Windows), "Enter");
        assert_eq!(shortcut_named_label("enter").as_deref(), Some(if cfg!(target_os = "macos") { "↩" } else { "Return" }));
        assert_eq!(overlay_named_label("space"), "␣");
        assert_eq!(overlay_named_label("insert"), "Ins");
        assert_eq!(overlay_named_label("contextmenu"), "≣");

        assert_eq!(capital_keycap("k"), "K");
        assert_eq!(capital_keycap("K"), "K");
        assert_eq!(capital_keycap("ß"), "ß");
        assert_eq!(capital_keycap("ı"), "ı");
        assert_eq!(capital_keycap("/"), "/");
        assert_eq!(capital_keycap("Space"), "Space");
        assert_eq!(title_case("k"), "K");
        assert_eq!(title_case("ß"), "ß");
        assert_eq!(title_case("ı"), "ı");
        assert_eq!(title_case("capslock"), "Capslock");
        assert_eq!(title_case("SPACE"), "Space");
        assert_eq!(title_case(""), "");
    }

    #[test]
    fn dom_code_roundtrips_every_mapped_physical_key_and_matches_w3c_names() {
        assert_eq!(DOM_CODES.len(), 193);
        let mut keys = HashSet::new();
        let mut names = HashSet::new();
        for &(key, name) in DOM_CODES {
            assert!(keys.insert(key), "duplicate PhysicalKeyCode: {key:?}");
            assert!(names.insert(name), "duplicate DOM code name: {name}");
            assert_eq!(dom_code(key), Some(name));
            assert_eq!(physical_key_from_dom(name), Some(key));
        }

        // Spot-check keys absent from shortcuts/keys.rs and W3C naming divergences from winit.
        for (key, expected) in [
            (PhysicalKeyCode::KeyA, "KeyA"),
            (PhysicalKeyCode::ShiftLeft, "ShiftLeft"),
            (PhysicalKeyCode::ShiftRight, "ShiftRight"),
            (PhysicalKeyCode::ControlLeft, "ControlLeft"),
            (PhysicalKeyCode::AltRight, "AltRight"),
            (PhysicalKeyCode::SuperLeft, "MetaLeft"),
            (PhysicalKeyCode::SuperRight, "MetaRight"),
            (PhysicalKeyCode::Numpad0, "Numpad0"),
            (PhysicalKeyCode::NumpadEnter, "NumpadEnter"),
            (PhysicalKeyCode::IntlBackslash, "IntlBackslash"),
            (PhysicalKeyCode::IntlRo, "IntlRo"),
            (PhysicalKeyCode::IntlYen, "IntlYen"),
            (PhysicalKeyCode::CapsLock, "CapsLock"),
            (PhysicalKeyCode::NumLock, "NumLock"),
            (PhysicalKeyCode::Fn, "Fn"),
            (PhysicalKeyCode::PrintScreen, "PrintScreen"),
            (PhysicalKeyCode::F24, "F24"),
            (PhysicalKeyCode::F35, "F35"),
            (PhysicalKeyCode::MediaPlayPause, "MediaPlayPause"),
            (PhysicalKeyCode::BrowserBack, "BrowserBack"),
        ] {
            assert_eq!(dom_code(key), Some(expected));
            assert_eq!(physical_key_from_dom(expected), Some(key));
        }

        assert_eq!(dom_code(PhysicalKeyCode::Meta), None);
        for bad in ["", "keya", "shiftleft", "SuperLeft", "SuperRight", "Meta", "Super", "Unidentified", "KeyA+KeyB", "0"] {
            assert_eq!(physical_key_from_dom(bad), None, "should reject {bad:?}");
        }
    }
}
