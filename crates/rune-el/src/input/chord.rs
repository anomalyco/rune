//! In-app key chords: "mod+shift+t" as data, matched against a `KeyEvent` and drawn per
//! platform. `mod` is the platform's primary modifier (⌘ on macOS, Ctrl elsewhere); `ctrl`,
//! `alt`, `shift` and `super` name keys. Both sides of a match resolve to the keys held on
//! the platform, so "mod+b" and "ctrl+b" are the same chord on Windows and Linux, and
//! different ones (⌘B and ⌃B) on macOS. `Keybind` adds alternatives and per-platform chords.
use std::{fmt, hash::{Hash, Hasher}, str::FromStr};

use super::key_table::{char_named, chord_key_from_key, chord_key_named, modifier_named, parse_function_key};
pub use crate::edit::KeyPlatform;
use crate::edit::{ALT, CTRL, HYPER, PRIMARY, SHIFT, SUPER, fold, held};
use crate::{Key, KeyEvent, MediaKey, Mods, PhysicalKeyCode};

/// One modifier as a chord names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ChordMod {
    /// "mod": ⌘ on macOS, Ctrl elsewhere.
    Primary,
    /// "ctrl": the Control key. Off macOS it is the primary modifier, so it equals `Primary`.
    Ctrl,
    /// "alt": Option on macOS.
    Alt,
    Shift,
    /// "super": the logo key (Windows key, Super); ⌘ on macOS, where it equals `Primary`.
    Super,
    /// "hyper": the Hyper modifier (Linux XKB `Hyper` on `Mod3`/`Mod4`, distinct from `Super`,
    /// or browser DOM `"Hyper"`). Match with [`Chord::matches_tx`] so Rune reads
    /// [`Tx::key_modifier_state`](crate::Tx::key_modifier_state).
    Hyper,
}

impl ChordMod {
    #[doc(hidden)] pub const fn bit(self) -> u8 {
        match self {
            Self::Primary => PRIMARY,
            Self::Ctrl => CTRL,
            Self::Alt => ALT,
            Self::Shift => SHIFT,
            Self::Super => SUPER,
            Self::Hyper => HYPER,
        }
    }
}

/// The key a chord ends in. A character is the one the key types without Shift ('t', '[',
/// '1', ','), lowercase; name the unshifted key and add `shift` ("mod+shift+[", not "mod+{").
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ChordKey {
    Char(char),
    Enter,
    Tab,
    Escape,
    Backspace,
    Delete,
    Insert,
    Home,
    End,
    PageUp,
    PageDown,
    Left,
    Right,
    Up,
    Down,
    /// F1 through F24.
    Function(u8),
    ContextMenu,
    PrintScreen,
    CapsLock,
    NumLock,
    ScrollLock,
    ModeChange,
    GroupNext,
    Pause,
    /// A hardware media transport key (`mediaplaypause`/`playpause`, `mediaplay`,
    /// `mediapause`, `mediatracknext`/`medianext`, `mediatrackprevious`/`mediaprev`,
    /// `mediastop`, `mediafastforward`/`fastforward`, `mediarewind`/`rewind`).
    Media(MediaKey),
    /// Dedicated browser/history Back key (`browserback`).
    BrowserBack,
    /// Dedicated browser/history Forward key (`browserforward`).
    BrowserForward,
}

/// A key with modifiers, as an app binds it: `Chord::parse("mod+shift+t")`. Parsing is
/// case-insensitive and ignores spaces around each "+"; modifiers are `mod` (alias `primary`),
/// `ctrl` (`control`), `alt` (`option`, `opt`), `shift`, `super` (`cmd`, `command`, `meta`,
/// `win`, `logo`: the literal ⌘ or logo key, which is rarely what a cross-platform binding
/// wants), and `hyper` (Linux XKB `Hyper` / DOM `"Hyper"`; match via `matches_tx`). Keys are a character or a name: `enter` (`return`), `tab`, `escape` (`esc`),
/// `backspace`, `delete` (`del`), `insert`, `home`, `end`, `pageup`, `pagedown`,
/// `left`/`right`/`up`/`down` (`arrowleft`, …), `space`, `plus` (or a trailing "+":
/// "mod++"), `comma`, the punctuation names (`minus`, `bracketleft`, …), `f1`–`f24`,
/// `contextmenu` (`menu`), `printscreen`, `capslock`, `numlock`, `scrolllock`, `modechange`, `groupnext`, `pause`, `browserback`, `browserforward`, and the hardware media keys (`mediaplaypause`/`playpause`, `mediaplay`, `mediapause`, `mediatracknext`/`medianext`, `mediatrackprevious`/`mediaprev`, `mediastop`, `mediafastforward`/`fastforward`, `mediarewind`/`rewind`). "{" and "}" read as Shift
/// with "[" and "]", the keys that type them on a US layout. `Display` writes the canonical
/// form back ("mod+shift+t"), for settings files.
#[derive(Clone, Copy, Debug)]
pub struct Chord {
    mods: u8,
    key: ChordKey,
}

/// A chord or keybind string that doesn't parse.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChordError(#[doc(hidden)] pub String);

impl fmt::Display for ChordError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { write!(f, "invalid key chord: {}", self.0) }
}

impl std::error::Error for ChordError {}

impl Chord {
    /// The key alone; add modifiers with `with`. The key is stored as parsing would write it:
    /// a character lowercased, '{' and '}' as Shift with '[' and ']', a tab, newline, escape,
    /// backspace or delete character as that key, and a function key within F1–F24.
    pub const fn new(key: ChordKey) -> Self {
        let (mods, key) = match key {
            ChordKey::Char('{') => (SHIFT, ChordKey::Char('[')),
            ChordKey::Char('}') => (SHIFT, ChordKey::Char(']')),
            ChordKey::Char('\t') => (0, ChordKey::Tab),
            ChordKey::Char('\n' | '\r') => (0, ChordKey::Enter),
            ChordKey::Char('\u{1b}') => (0, ChordKey::Escape),
            ChordKey::Char('\u{8}') => (0, ChordKey::Backspace),
            ChordKey::Char('\u{7f}') => (0, ChordKey::Delete),
            ChordKey::Char(c) => (0, ChordKey::Char(c.to_ascii_lowercase())),
            ChordKey::Function(n) => (0, ChordKey::Function(if n < 1 { 1 } else if n > 24 { 24 } else { n })),
            key => (0, key),
        };
        Self { mods, key }
    }

    /// This chord with `m` held too.
    pub const fn with(self, m: ChordMod) -> Self { Self { mods: self.mods | m.bit(), key: self.key } }

    pub fn parse(s: &str) -> Result<Self, ChordError> { s.parse() }

    /// The key, a character lowercased.
    pub fn key(&self) -> ChordKey {
        match self.key { ChordKey::Char(c) => ChordKey::Char(lower(c)), key => key }
    }

    /// Whether the chord names `m`, as written (before platform resolution).
    pub fn has(&self, m: ChordMod) -> bool { self.mods & m.bit() != 0 }

    /// Whether `ev` is this chord on this platform: the same keys held, no more and no fewer,
    /// and the same key. Letters match either case. A shifted character also matches the key
    /// that types it unshifted on a US layout ('{' for "shift+["); use `matches_tx` in a key
    /// handler to follow the user's layout instead.
    pub fn matches(&self, ev: &KeyEvent) -> bool { self.matches_on(ev, KeyPlatform::current()) }

    /// `matches`, also comparing a character chord with `tx.key_base()`, the character the
    /// key types with no modifiers under the current layout (⌥B types "∫" on a Mac, ⇧[ types
    /// "{"), so the binding follows the layout as the menu bar's does. Where neither that
    /// character nor the typed text is ASCII (a Cyrillic, Greek, or Indic layout, "ü" on German,
    /// or a multi-scalar all-non-ASCII key sequence) an ASCII chord falls back to
    /// `tx.physical_key()`, the key in that place on a US layout. An ASCII digit chord with at
    /// least one non-Shift modifier (such as `ctrl+1`) also falls back to `tx.physical_key()`
    /// (`Digit0`–`Digit9`) when neither the typed character nor `tx.key_base()` is an ASCII
    /// digit and AltGr is not active, so layouts whose unshifted digit row types ASCII
    /// punctuation (such as French AZERTY) still match digit-row shortcuts while bare or
    /// Shift-only typing, AltGr input, and layouts that relocate digits keep their logical
    /// characters. Resolves `mod` using `tx.key_platform()` (set via `Runtime::set_key_platform`,
    /// defaulting to `KeyPlatform::current()`).
    pub fn matches_tx(&self, ev: &KeyEvent, tx: &crate::Tx) -> bool { self.matches_tx_on(ev, tx, tx.key_platform()) }

    /// `matches`, resolving the chord with `platform`'s conventions: for tests, or an app that
    /// lets the user pick a keymap. `ev.mods` reads as this build reports them. Chords that name
    /// `hyper` require [`Self::matches_tx`] / [`Self::matches_tx_on`] and return `false` here.
    pub fn matches_on(&self, ev: &KeyEvent, platform: KeyPlatform) -> bool {
        self.matches_with(ev, None, None, None, platform)
    }

    /// `matches_tx` with `platform`'s conventions; see `matches_on`.
    pub fn matches_tx_on(&self, ev: &KeyEvent, tx: &crate::Tx, platform: KeyPlatform) -> bool {
        self.matches_with(ev, tx.key_base(), tx.physical_key(), Some(tx.key_modifier_state()), platform)
    }

    /// Whether `self` and `other` are the same keys on `platform`: "mod+b" and "ctrl+b" are
    /// on Windows and Linux, not on macOS. For conflict checks in a shortcut table or editor.
    pub fn same_keys(&self, other: &Chord, platform: KeyPlatform) -> bool {
        self.key() == other.key() && fold(self.mods, platform) == fold(other.mods, platform)
    }

    /// The modifiers this chord needs on `platform`, in label order: ⌃⌥⇧⌘ (plus Hyper) on macOS,
    /// where `Super` folds into `Primary`; Ctrl, Alt, Shift, Super, Hyper elsewhere, where `Ctrl`
    /// does.
    pub fn mods_on(&self, platform: KeyPlatform) -> Vec<ChordMod> {
        let bits = fold(self.mods, platform);
        let order = if platform == KeyPlatform::Mac {
            [ChordMod::Ctrl, ChordMod::Alt, ChordMod::Shift, ChordMod::Primary, ChordMod::Hyper]
        } else {
            [ChordMod::Primary, ChordMod::Alt, ChordMod::Shift, ChordMod::Super, ChordMod::Hyper]
        };
        order.into_iter().filter(|m| bits & m.bit() != 0).collect()
    }

    #[doc(hidden)] pub fn matches_with(
        &self,
        ev: &KeyEvent,
        base: Option<char>,
        physical: Option<PhysicalKeyCode>,
        ext: Option<crate::KeyModifierState>,
        platform: KeyPlatform,
    ) -> bool {
        let ext = ext.unwrap_or_default();
        if ext.xkb_meta() {
            return false;
        }
        let want = fold(self.mods, platform);
        let held = held(ev.mods, platform) | if ext.hyper() { HYPER } else { 0 };
        let ChordKey::Char(c) = self.key() else { return want == held && chord_key_from_key(&ev.key) == Some(self.key) };
        let Some(typed) = classify_typed(&ev.key) else {
            return false;
        };
        let base = base.map(lower);
        // Past the typed character, the key's own: its unmodified character when the layout
        // gives one, else the US key that types it shifted, and past non-ASCII text (single or
        // multi-scalar) the US key in its place, as browsers' shortcut handling falls back to `code`.
        // Modified ASCII digit chords also fall back to `Digit0`–`Digit9` when neither the typed
        // character nor the layout base is an ASCII digit (e.g. French AZERTY's digit row),
        // skipping AltGr text and layouts that relocate digits.
        let us = || c.is_ascii() && physical.and_then(crate::shortcuts::us_char) == Some(c);
        match typed {
            TypedKey::Single(ch) => {
                let typed = fold_ctrl_char_on(ch, ev.mods, held, platform);
                if want == held {
                    let win_altgr_text = platform == KeyPlatform::Windows
                        && ev.mods.ctrl
                        && ev.mods.alt
                        && matches!(ev.key, Key::Text(_));
                    return typed == c
                        || match base {
                            Some(b) => b == c || (!b.is_ascii() && !typed.is_ascii() && us()),
                            None => (ev.mods.shift && us_unshifted(typed) == Some(c)) || (!typed.is_ascii() && us()),
                        }
                        || (c.is_ascii_digit()
                            && want & !SHIFT != 0
                            && !ext.alt_graph()
                            && !win_altgr_text
                            && !typed.is_ascii_digit()
                            && base.is_none_or(|b| !b.is_ascii_digit())
                            && us());
                }
                // A chord on a shifted character ("mod+plus") is that character with or without the
                // Shift that types it: Ctrl+Shift+= on a US layout, Ctrl++ on a German one.
                held == want | SHIFT && !c.is_alphanumeric() && typed == c && base != Some(c)
            }
            TypedKey::MultiNonAscii | TypedKey::Dead => {
                want == held && match base {
                    Some(b) => b == c || (!b.is_ascii() && us()),
                    None => us(),
                }
            }
        }
    }
}

impl PartialEq for Chord {
    fn eq(&self, other: &Self) -> bool { self.mods == other.mods && self.key() == other.key() }
}

impl Eq for Chord {}

impl Hash for Chord {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.mods.hash(state);
        self.key().hash(state);
    }
}

impl FromStr for Chord {
    type Err = ChordError;
    fn from_str(input: &str) -> Result<Self, Self::Err> {
        let invalid = || ChordError(input.into());
        // Two empty parts at the end are the plus key: "mod++", "mod + +", "+".
        let (plus, rest) = match input.trim_end().strip_suffix('+') {
            Some(before_last) => {
                let before_last = before_last.trim_end();
                if before_last.is_empty() {
                    (true, None)
                } else if let Some(before_two) = before_last.strip_suffix('+') {
                    if !before_two.contains('+') && before_two.trim().is_empty() {
                        (true, None)
                    } else {
                        (true, Some(before_two))
                    }
                } else {
                    (false, Some(input))
                }
            }
            None => (false, Some(input)),
        };
        let mut mods = 0;
        let mut key = None;
        if let Some(rest) = rest {
            for raw in rest.split('+').map(str::trim) {
                let mut ascii_buf = [0u8; 32];
                let owned;
                let part: &str = if raw.is_ascii() {
                    if raw.len() > ascii_buf.len() {
                        return Err(invalid());
                    }
                    ascii_buf[..raw.len()].copy_from_slice(raw.as_bytes());
                    ascii_buf[..raw.len()].make_ascii_lowercase();
                    std::str::from_utf8(&ascii_buf[..raw.len()]).map_err(|_| invalid())?
                } else {
                    owned = raw.to_lowercase();
                    &owned
                };
                if let Some(m) = modifier_named(part) {
                    if key.is_some() || mods & m.bit() != 0 { return Err(invalid()); }
                    mods |= m.bit();
                    continue;
                }
                if key.is_some() || plus { return Err(invalid()); }
                key = Some(key_named(part).ok_or_else(invalid)?);
            }
        }
        let key = if plus { ChordKey::Char('+') } else { key.ok_or_else(invalid)? };
        let chord = Self::new(key);
        Ok(Self { mods: mods | chord.mods, key: chord.key })
    }
}

/// Panics, at the app's line, on a keybind literal that doesn't parse.
#[cold]
#[inline(never)]
#[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
fn bad_literal(e: &ChordError) -> ! {
    panic!("{e}")
}

/// A command's chords: any of several alternatives ("mod+t, mod+n"), with other chords on
/// some platforms. `Keybind::new("mod+b").on(KeyPlatform::Windows, "alt+home")` is ⌘B on
/// macOS, Ctrl+B on Linux and Alt+Home on Windows. "" and "none" bind nothing.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Keybind {
    chords: Vec<Chord>,
    platforms: Vec<(KeyPlatform, Vec<Chord>)>,
}

impl Keybind {
    /// A keybind from a literal in the app's code. Panics if it doesn't parse; parse user
    /// input (a settings file) with `str::parse` instead.
    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    pub fn new(spec: &str) -> Self {
        // A `match`, not `unwrap_or_else`: a closure would drop `#[track_caller]` and report
        // this line instead of the caller's.
        match spec.parse::<Self>() {
            Ok(keybind) => keybind,
            Err(e) => bad_literal(&e),
        }
    }

    /// These chords instead on `platform`. Panics if `spec` doesn't parse, as `new` does.
    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    pub fn on(self, platform: KeyPlatform, spec: &str) -> Self {
        let chords = match parse_list(spec) {
            Ok(chords) => chords,
            Err(e) => bad_literal(&e),
        };
        self.on_chords(platform, &chords)
    }

    /// `chords` instead on `platform`: `on` for chords built as data.
    pub fn on_chords(mut self, platform: KeyPlatform, chords: &[Chord]) -> Self {
        self.platforms.retain(|(p, _)| *p != platform);
        self.platforms.push((platform, chords.to_vec()));
        self
    }

    /// The chords that apply on `platform`.
    pub fn chords_on(&self, platform: KeyPlatform) -> &[Chord] {
        self.platforms.iter().find(|(p, _)| *p == platform).map_or(&self.chords, |(_, c)| c)
    }

    /// The chords that apply here.
    pub fn chords(&self) -> &[Chord] { self.chords_on(KeyPlatform::current()) }

    /// Whether `ev` is any of this platform's chords; see `Chord::matches`.
    pub fn matches(&self, ev: &KeyEvent) -> bool { self.matches_on(ev, KeyPlatform::current()) }

    /// Whether `ev` is any of `tx.key_platform()`'s chords; see `Chord::matches_tx`.
    pub fn matches_tx(&self, ev: &KeyEvent, tx: &crate::Tx) -> bool { self.matches_tx_on(ev, tx, tx.key_platform()) }

    /// Whether `ev` is any of `platform`'s chords; see `Chord::matches_on`.
    pub fn matches_on(&self, ev: &KeyEvent, platform: KeyPlatform) -> bool {
        self.chords_on(platform).iter().any(|c| c.matches_on(ev, platform))
    }

    /// Whether `ev` is any of `platform`'s chords; see `Chord::matches_tx_on`.
    pub fn matches_tx_on(&self, ev: &KeyEvent, tx: &crate::Tx, platform: KeyPlatform) -> bool {
        self.chords_on(platform).iter().any(|c| c.matches_tx_on(ev, tx, platform))
    }

    /// The first chord's label here ("⇧⌘T", "Ctrl+Shift+T"), or "" when nothing is bound.
    pub fn label(&self) -> String { self.label_on(KeyPlatform::current()) }

    /// The first chord's label on `platform`, or "" when nothing is bound there.
    pub fn label_on(&self, platform: KeyPlatform) -> String {
        self.chords_on(platform).first().map(|c| c.label_on(platform)).unwrap_or_default()
    }

    /// The string `parse` reads back as `platform`'s chords: "mod+t, mod+n", or "none".
    pub fn spec_on(&self, platform: KeyPlatform) -> String {
        use fmt::Write as _;
        let chords = self.chords_on(platform);
        if chords.is_empty() { return "none".into(); }
        let mut out = String::new();
        for (i, chord) in chords.iter().enumerate() {
            if i > 0 { out.push_str(", "); }
            if write!(out, "{chord}").is_err() { break; }
        }
        out
    }
}

impl From<Chord> for Keybind {
    fn from(chord: Chord) -> Self { Self { chords: vec![chord], platforms: Vec::new() } }
}

impl From<&[Chord]> for Keybind {
    fn from(chords: &[Chord]) -> Self { Self { chords: chords.to_vec(), platforms: Vec::new() } }
}

impl FromStr for Keybind {
    type Err = ChordError;
    fn from_str(spec: &str) -> Result<Self, Self::Err> {
        Ok(Self { chords: parse_list(spec)?, platforms: Vec::new() })
    }
}

/// The chords that apply here, comma-separated (`spec_on` the current platform), so a
/// settings file written here reads back as what this platform binds.
impl fmt::Display for Keybind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(&self.spec_on(KeyPlatform::current())) }
}

fn parse_list(spec: &str) -> Result<Vec<Chord>, ChordError> {
    let spec = spec.trim();
    if spec.is_empty() || spec.eq_ignore_ascii_case("none") { return Ok(Vec::new()); }
    split_separator_commas(spec).map(str::parse).collect()
}

/// Splits a comma-separated chord list while keeping a literal `,` immediately after a
/// modifier `+` inside that chord (`"ctrl+,"`, `"ctrl+,, ctrl+."`). Commas after a trailing
/// literal plus (`"mod++, mod+-"`, `"mod + +, mod+-"`) or bare plus (`"+, -"`) stay separators.
fn split_separator_commas(spec: &str) -> impl Iterator<Item = &str> {
    let mut start = 0;
    let mut done = false;
    let mut commas = spec.match_indices(',');
    std::iter::from_fn(move || {
        if done {
            return None;
        }
        for (idx, _) in commas.by_ref() {
            if !ends_with_modifier_plus(&spec[start..idx]) {
                let part = &spec[start..idx];
                start = idx + 1;
                return Some(part);
            }
        }
        done = true;
        Some(&spec[start..])
    })
}

fn ends_with_modifier_plus(prefix: &str) -> bool {
    prefix.trim().strip_suffix('+').is_some_and(|rest| {
        let rest = rest.trim_end();
        !rest.is_empty() && !rest.ends_with('+')
    })
}

fn key_named(name: &str) -> Option<ChordKey> {
    if let Some(key) = chord_key_named(name) { return Some(key); }
    if let Some(c) = char_named(name) { return Some(ChordKey::Char(c)); }
    if let Some(n) = parse_function_key(name, 'f') { return Some(ChordKey::Function(n)); }
    if name.len() == 1 {
        return Some(ChordKey::Char(char::from(name.as_bytes()[0].to_ascii_lowercase())));
    }
    if name.is_empty() || name.len() > 4 || name.as_bytes()[0].is_ascii() {
        return None;
    }
    let mut chars = name.chars();
    match (chars.next(), chars.next()) { (Some(c), None) => Some(ChordKey::Char(lower(c))), _ => None }
}

/// Normalized classification of a key event's text for character-chord matching.
enum TypedKey {
    /// A single character (`Key::Command` or single-scalar `Key::Text`), lowercased.
    Single(char),
    /// Non-empty multi-scalar `Key::Text` where every scalar is non-ASCII.
    MultiNonAscii,
    /// A dead key (`Key::Dead`), matched by its unmodified base character rather than its accent.
    Dead,
}

/// Classifies `key` for character-chord matching: a single lowercased scalar (`Single`) or a
/// non-empty multi-scalar `Key::Text` whose scalars are all non-ASCII (`MultiNonAscii`). Empty
/// text, multi-character ASCII strings, mixed ASCII/non-ASCII strings, and non-text keys return
/// `None`.
fn classify_typed(key: &Key) -> Option<TypedKey> {
    match key {
        Key::Command(c) => Some(TypedKey::Single(lower(*c))),
        Key::Dead(_) => Some(TypedKey::Dead),
        Key::Text(t) => {
            if t.len() == 1 {
                return Some(TypedKey::Single(char::from(t.as_bytes()[0].to_ascii_lowercase())));
            }
            if t.is_empty() {
                return None;
            }
            let mut chars = t.chars();
            let first = chars.next()?;
            match chars.next() {
                None => Some(TypedKey::Single(lower(first))),
                Some(second) => {
                    (!first.is_ascii() && !second.is_ascii() && chars.all(|c| !c.is_ascii()))
                        .then_some(TypedKey::MultiNonAscii)
                }
            }
        }
        _ => None,
    }
}

/// Folds an ASCII C0 control character (`U+0001..=U+001A`) back to `'a'..='z'` when Control is
/// held on `platform` (`mods.ctrl` on macOS, not `⌘` alone).
fn fold_ctrl_char_on(c: char, mods: Mods, held_bits: u8, platform: KeyPlatform) -> char {
    let ctrl_held = if platform == KeyPlatform::Mac {
        mods.ctrl
    } else {
        held_bits & PRIMARY != 0
    };
    if ctrl_held && matches!(c, '\u{01}'..='\u{1a}') {
        char::from(c as u8 + 0x60)
    } else {
        c
    }
}

/// `c` lowercased when that is one character.
#[doc(hidden)] pub fn lower(c: char) -> char {
    if c.is_ascii() {
        return c.to_ascii_lowercase();
    }
    let mut l = c.to_lowercase();
    match (l.next(), l.next()) { (Some(l), None) => l, _ => c }
}

/// The key that types `c` with Shift on a US layout.
fn us_unshifted(c: char) -> Option<char> {
    if !c.is_ascii() {
        return None;
    }
    const SHIFTED: &[u8] = b"~!@#$%^&*()_+{}|:\"<>?";
    const PLAIN: &[u8] = b"`1234567890-=[]\\;',./";
    SHIFTED.iter().position(|&s| s == c as u8).map(|i| char::from(PLAIN[i]))
}
