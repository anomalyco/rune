//! Canonical single source of truth for named keys, modifier tables, punctuation key names,
//! and keycap formatting. Shared by winit key mapping, browser DOM key events, headless scripts,
//! key chords, global shortcuts, and the `--keys` overlay.

use std::borrow::Cow;


/// Private mobile-only mirror of the `winit::keyboard::NamedKey` variants listed in
/// [`NAMED_KEYS`] so the table stays unified without depending on `winit` on iOS or Android.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[doc(hidden)] pub enum NamedKey {
    Enter, Tab, Escape, Backspace, Delete, Insert, Home, End, PageUp, PageDown,
    ArrowLeft, ArrowRight, ArrowUp, ArrowDown, ContextMenu, PrintScreen,
    CapsLock, NumLock, ScrollLock, ModeChange, GroupNext, Pause,
    MediaPlayPause, MediaPlay, MediaPause, MediaTrackNext, MediaTrackPrevious,
    MediaStop, MediaFastForward, MediaRewind, BrowserBack, BrowserForward,
}

use super::chord::{ChordKey, ChordMod, KeyPlatform};
use crate::PhysicalKeyCode;
use crate::edit::{Key, MediaKey, Mods};

// ── Packed String Pool Helpers ───────────────────────────────────────────────

const fn pool_total_len(items: &[&str]) -> usize {
    let (mut sum, mut i) = (0, 0);
    while i < items.len() { sum += items[i].len(); i += 1; }
    sum
}
const fn pool_len_bounds(items: &[&str], base: usize, count: usize) -> (usize, usize) {
    assert!(count > 0 && base + count <= items.len(), "key table must be non-empty");
    let (mut min, mut max, mut i) = (items[base].len(), items[base].len(), 1);
    while i < count {
        let n = items[base + i].len();
        if n < min { min = n; } else if n > max { max = n; }
        i += 1;
    }
    (min, max)
}
const fn pack_str_pool<const B: usize>(items: &[&str]) -> [u8; B] {
    let (mut out, mut pos, mut i) = ([0u8; B], 0, 0);
    while i < items.len() {
        let (bytes, mut j) = (items[i].as_bytes(), 0);
        while j < bytes.len() { out[pos] = bytes[j]; pos += 1; j += 1; }
        i += 1;
    }
    assert!(pos == B, "key pool length mismatch");
    out
}
const fn pack_str_offsets<const N: usize>(items: &[&str], ascii_only: bool) -> [u16; N] {
    assert!(items.len() + 1 == N, "key offset count mismatch");
    let (mut out, mut pos, mut i) = ([0u16; N], 0, 0);
    while i < items.len() {
        let (cur, mut j) = (items[i].as_bytes(), 0);
        assert!(!cur.is_empty() && pos <= u16::MAX as usize, "invalid key table entry or pool offset");
        while ascii_only && j < cur.len() { assert!(cur[j].is_ascii(), "key table entry must be ASCII"); j += 1; }
        out[i] = pos as u16;
        pos += cur.len();
        i += 1;
    }
    assert!(pos <= u16::MAX as usize, "key pool exceeds u16::MAX");
    out[i] = pos as u16;
    out
}
const fn bytes_lt(a: &[u8], b: &[u8]) -> bool {
    let mut i = 0;
    while i < a.len() && i < b.len() { if a[i] != b[i] { return a[i] < b[i]; } i += 1; }
    a.len() < b.len()
}
const fn sort_indices<const N: usize>(items: &[&str], base: usize) -> [u8; N] {
    assert!(base + N <= items.len() && base + N <= u8::MAX as usize, "key sort count mismatch");
    let (mut order, mut i, mut g, gaps) = ([0u8; N], 0, 0, [132usize, 57, 23, 10, 4, 1]);
    while i < N { order[i] = (base + i) as u8; i += 1; }
    while g < gaps.len() {
        let (gap, mut idx) = (gaps[g], gaps[g]);
        while idx < N {
            let (cur, mut j) = (order[idx], idx);
            let cur_bytes = items[cur as usize].as_bytes();
            while j >= gap && bytes_lt(cur_bytes, items[order[j - gap] as usize].as_bytes()) {
                order[j] = order[j - gap];
                j -= gap;
            }
            order[j] = cur;
            idx += 1;
        }
        g += 1;
    }
    let mut k = 1;
    while k < N {
        assert!(bytes_lt(items[order[k - 1] as usize].as_bytes(), items[order[k] as usize].as_bytes()), "key table names must be strictly sorted and unique");
        k += 1;
    }
    order
}
const fn pool_str(pool: &'static [u8], offs: &[u16], idx: usize) -> &'static str {
    let slice = pool.split_at(offs[idx + 1] as usize).0.split_at(offs[idx] as usize).1;
    match core::str::from_utf8(slice) { Ok(s) => s, Err(_) => panic!("key pool is verified UTF-8 at compile time") }
}
fn bsearch_pool(pool: &[u8], offs: &[u16], sorted: &[u8], needle: &[u8], bounds: (usize, usize)) -> Option<usize> {
    if needle.len() < bounds.0 || needle.len() > bounds.1 { return None; }
    let (mut lo, mut hi) = (0usize, sorted.len());
    while lo < hi {
        let mid = usize::midpoint(lo, hi);
        let idx = usize::from(sorted[mid]);
        match pool[usize::from(offs[idx])..usize::from(offs[idx + 1])].cmp(needle) {
            core::cmp::Ordering::Less => lo = mid + 1,
            core::cmp::Ordering::Greater => hi = mid,
            core::cmp::Ordering::Equal => return Some(idx),
        }
    }
    None
}
macro_rules! def_static_pool {
    ($raw:expr, $ascii:expr, $pool:ident, $offs:ident) => {
        static $pool: [u8; pool_total_len(&$raw)] = pack_str_pool(&$raw);
        static $offs: [u16; $raw.len() + 1] = pack_str_offsets(&$raw, $ascii);
    };
}

/// One modifier's parse aliases (canonical first) and keycap labels per platform.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub struct ModSpec {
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
#[doc(hidden)] pub const MODS: &[ModSpec] = &[
    ModSpec { chord: ChordMod::Primary, aliases: &["mod", "primary"], glyph: "⌘", word: "Ctrl", win_word: "Ctrl" },
    ModSpec { chord: ChordMod::Ctrl, aliases: &["ctrl", "control"], glyph: "⌃", word: "Ctrl", win_word: "Ctrl" },
    ModSpec { chord: ChordMod::Alt, aliases: &["alt", "option", "opt"], glyph: "⌥", word: "Alt", win_word: "Alt" },
    ModSpec { chord: ChordMod::Shift, aliases: &["shift"], glyph: "⇧", word: "Shift", win_word: "Shift" },
    ModSpec { chord: ChordMod::Super, aliases: &["super", "cmd", "command", "meta", "win", "logo"], glyph: "⌘", word: "Super", win_word: "Win" },
    ModSpec { chord: ChordMod::Hyper, aliases: &["hyper"], glyph: "Hyper", word: "Hyper", win_word: "Hyper" },
];

/// Metadata for one non-character, non-function named key across every input and display layer.
#[doc(hidden)] pub struct NamedKeySpec {
    pub chord: ChordKey,
    pub key: Key,
    #[cfg_attr(any(target_os = "ios", target_os = "android"), allow(dead_code))]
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
#[doc(hidden)] pub const NAMED_KEYS: &[NamedKeySpec] = &[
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


/// Printable punctuation keys whose stable name differs from their symbol.
#[doc(hidden)] pub const PUNCTUATION: &[(char, &str, &str)] = &[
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

// Relocation-free static tables derived at compile time from `MODS`, `NAMED_KEYS`, and `PUNCTUATION`.
const MOD_COUNT: usize = MODS.len();
const MOD_ALIAS_BASE: usize = MOD_COUNT * 3; // 0: glyph, 1: word, 2: win_word
const MOD_ALIAS_COUNT: usize = { let (mut s, mut i) = (0, 0); while i < MOD_COUNT { s += MODS[i].aliases.len(); i += 1; } s };
const RAW_MOD: ([&str; MOD_ALIAS_BASE + MOD_ALIAS_COUNT], [ChordMod; MOD_ALIAS_COUNT]) = {
    let (mut strs, mut chords, mut i, mut pos) = ([""; MOD_ALIAS_BASE + MOD_ALIAS_COUNT], [ChordMod::Primary; MOD_ALIAS_COUNT], 0, 0);
    while i < MOD_COUNT {
        let (m, mut j) = (MODS[i], 0);
        strs[i] = m.glyph; strs[MOD_COUNT + i] = m.word; strs[MOD_COUNT * 2 + i] = m.win_word;
        while j < m.aliases.len() { strs[MOD_ALIAS_BASE + pos] = m.aliases[j]; chords[pos] = m.chord; pos += 1; j += 1; }
        i += 1;
    }
    (strs, chords)
};
def_static_pool!(RAW_MOD.0, false, MOD_POOL, MOD_OFFS);
const MOD_ALIAS_BOUNDS: (usize, usize) = pool_len_bounds(&RAW_MOD.0, MOD_ALIAS_BASE, MOD_ALIAS_COUNT);
static MOD_ALIAS_SORTED: [u8; MOD_ALIAS_COUNT] = sort_indices(&RAW_MOD.0, MOD_ALIAS_BASE);
static MOD_ALIAS_CHORD: [ChordMod; MOD_ALIAS_COUNT] = RAW_MOD.1;

const NAMED_COUNT: usize = NAMED_KEYS.len();
const NAMED_ALIAS_BASE: usize = NAMED_COUNT * 5; // 0: dom, 1: mac, 2: pc, 3: shortcut_pc, 4: overlay
const NAMED_ALIAS_COUNT: usize = { let (mut s, mut i) = (0, 0); while i < NAMED_COUNT { s += NAMED_KEYS[i].aliases.len(); i += 1; } s };
const RAW_NAMED: ([&str; NAMED_ALIAS_BASE + NAMED_ALIAS_COUNT], [u8; NAMED_ALIAS_COUNT], [u8; NAMED_COUNT], [ChordKey; NAMED_COUNT]) = {
    let (mut strs, mut owners, mut canon, mut chords) = ([""; NAMED_ALIAS_BASE + NAMED_ALIAS_COUNT], [0u8; NAMED_ALIAS_COUNT], [0u8; NAMED_COUNT], [ChordKey::Enter; NAMED_COUNT]);
    let (mut i, mut pos) = (0, 0);
    while i < NAMED_COUNT {
        let (k, mut j) = (&NAMED_KEYS[i], 0);
        assert!(!k.aliases.is_empty(), "named key must have at least one alias");
        strs[i] = k.dom_name; strs[NAMED_COUNT + i] = k.mac_label; strs[NAMED_COUNT * 2 + i] = k.pc_label;
        strs[NAMED_COUNT * 3 + i] = k.shortcut_pc_label; strs[NAMED_COUNT * 4 + i] = k.overlay_label;
        canon[i] = pos as u8; chords[i] = k.chord;
        while j < k.aliases.len() { strs[NAMED_ALIAS_BASE + pos] = k.aliases[j]; owners[pos] = i as u8; pos += 1; j += 1; }
        i += 1;
    }
    (strs, owners, canon, chords)
};
def_static_pool!(RAW_NAMED.0, false, NAMED_POOL, NAMED_OFFS);
const NAMED_DOM_BOUNDS: (usize, usize) = pool_len_bounds(&RAW_NAMED.0, 0, NAMED_COUNT);
const NAMED_ALIAS_BOUNDS: (usize, usize) = pool_len_bounds(&RAW_NAMED.0, NAMED_ALIAS_BASE, NAMED_ALIAS_COUNT);
static NAMED_DOM_SORTED: [u8; NAMED_COUNT] = sort_indices(&RAW_NAMED.0, 0);
static NAMED_ALIAS_SORTED: [u8; NAMED_ALIAS_COUNT] = sort_indices(&RAW_NAMED.0, NAMED_ALIAS_BASE);
static NAMED_ALIAS_KEY: [u8; NAMED_ALIAS_COUNT] = RAW_NAMED.1;
static NAMED_CANONICAL: [u8; NAMED_COUNT] = RAW_NAMED.2;
static NAMED_CHORDS: [ChordKey; NAMED_COUNT] = RAW_NAMED.3;

const PUNCT_COUNT: usize = PUNCTUATION.len();
const RAW_PUNCT: ([&str; PUNCT_COUNT], [u8; PUNCT_COUNT]) = {
    let (mut names, mut syms, mut i) = ([""; PUNCT_COUNT], [0u8; PUNCT_COUNT], 0);
    while i < PUNCT_COUNT {
        let (ch, name, sym) = PUNCTUATION[i];
        assert!(ch.is_ascii() && sym.len() == 1 && sym.as_bytes()[0] == ch as u8, "punctuation must be 1-byte ASCII");
        names[i] = name; syms[i] = ch as u8;
        i += 1;
    }
    (names, syms)
};
def_static_pool!(RAW_PUNCT.0, true, PUNCT_POOL, PUNCT_OFFS);
const PUNCT_LEN_BOUNDS: (usize, usize) = pool_len_bounds(&RAW_PUNCT.0, 0, PUNCT_COUNT);
static PUNCT_SORTED: [u8; PUNCT_COUNT] = sort_indices(&RAW_PUNCT.0, 0);
static PUNCT_SYMS: [u8; PUNCT_COUNT] = RAW_PUNCT.1;

// ── Modifiers ────────────────────────────────────────────────────────────────

/// Builds `Mods` from raw platform modifier keys: `cmd` follows Super on macOS, Ctrl on
/// Windows/Linux, and either Super or Ctrl on `wasm32`.
#[doc(hidden)] pub const fn mods_from_keys(shift: bool, ctrl: bool, alt: bool, logo: bool) -> Mods {
    let cmd = if cfg!(target_arch = "wasm32") {
        logo || ctrl
    } else if cfg!(any(target_os = "macos", target_os = "ios")) {
        logo
    } else {
        ctrl
    };
    Mods { shift, cmd, alt, ctrl, logo }
}

/// Builds `Mods` for browser DOM bridge events, where either Meta/Super or Ctrl is `cmd`
/// regardless of the host target running tests.
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
#[doc(hidden)] pub const fn web_mods(shift: bool, ctrl: bool, alt: bool, logo: bool) -> Mods {
    Mods { shift, cmd: logo || ctrl, alt, ctrl, logo }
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
#[cfg(any(feature = "tooling", feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
#[doc(hidden)] pub const fn mods_from_script(shift: bool, ctrl: bool, alt: bool, logo: bool, cmd: bool) -> Mods {
    let mac = cfg!(any(target_os = "macos", target_os = "ios"));
    Mods { shift, cmd, alt, ctrl: ctrl || (cmd && !mac), logo: logo || (cmd && mac) }
}

const fn mod_idx(m: ChordMod) -> usize {
    match m { ChordMod::Primary => 0, ChordMod::Ctrl => 1, ChordMod::Alt => 2, ChordMod::Shift => 3, ChordMod::Super => 4, ChordMod::Hyper => 5 }
}
fn mod_field(idx: usize, field: usize) -> &'static str { pool_str(&MOD_POOL, &MOD_OFFS, field * MOD_COUNT + idx) }

#[doc(hidden)] pub const fn mod_spec(m: ChordMod) -> &'static ModSpec { &MODS[mod_idx(m)] }

/// Parses a lowercased modifier name (`"mod"`, `"ctrl"`, `"option"`, `"cmd"`, ...).
#[doc(hidden)] pub fn modifier_named(name: &str) -> Option<ChordMod> {
    bsearch_pool(&MOD_POOL, &MOD_OFFS, &MOD_ALIAS_SORTED, name.as_bytes(), MOD_ALIAS_BOUNDS)
        .map(|idx| MOD_ALIAS_CHORD[idx - MOD_ALIAS_BASE])
}

/// A modifier's keycap label for `Chord::keycaps_on(platform)`.
#[doc(hidden)] pub fn modifier_label(m: ChordMod, platform: KeyPlatform) -> &'static str {
    let field = match platform { KeyPlatform::Mac => 0, KeyPlatform::Linux => 1, KeyPlatform::Windows => 2 };
    mod_field(mod_idx(m), field)
}

fn held_mod_indices(m: Mods) -> impl Iterator<Item = usize> {
    let mac = cfg!(any(target_os = "macos", target_os = "ios"));
    [(m.ctrl || (!mac && m.cmd), 1), (m.alt, 2), (m.shift, 3), (m.logo || (mac && m.cmd), 4)]
        .into_iter().filter(|&(on, _)| on).map(|(_, idx)| idx)
}

/// Apple's order: Control, Option, Shift, Command (`⌃⌥⇧⌘`), for the `--keys` overlay.
/// `cmd` folds into Control off macOS and Command on macOS.
#[doc(hidden)] pub fn modifier_glyphs(m: Mods) -> String {
    held_mod_indices(m).map(|i| mod_field(i, 0)).collect()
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
#[doc(hidden)] pub fn modifier_keycaps(m: Mods) -> Vec<String> {
    let mac = cfg!(any(target_os = "macos", target_os = "ios"));
    held_mod_indices(m).map(|i| if mac { mod_field(i, 0).to_owned() } else { key_word(mod_field(i, 1)) }).collect()
}

// ── Named & Function Keys ────────────────────────────────────────────────────

/// Parses `"F1"`..`"F24"` (with `prefix = 'F'`) or `"f1"`..`"f24"` (with `prefix = 'f'`),
/// rejecting `"F0"`, `"F01"`, `"F+1"`, and `"F25"`.
#[doc(hidden)] pub fn parse_function_key(s: &str, prefix: char) -> Option<u8> {
    let digits = s.strip_prefix(prefix)?.as_bytes();
    let n = match digits {
        [d @ b'1'..=b'9'] => d - b'0',
        [d1 @ b'1'..=b'2', d2 @ b'0'..=b'9'] => (d1 - b'0') * 10 + (d2 - b'0'),
        _ => return None,
    };
    (1..=24).contains(&n).then_some(n)
}


macro_rules! named_key_lut {
    (plain: [$($i:literal => ($k:ident, $w:ident)),* $(,)?], media: [$($mi:literal => ($m:ident, $mw:ident)),* $(,)?]) => {
        const fn named_idx_by_key(key: &Key) -> Option<usize> { Some(match key { $(Key::$k => $i,)* $(Key::Media(MediaKey::$m) => $mi,)* _ => return None }) }
        const fn named_idx_by_chord(key: ChordKey) -> Option<usize> { Some(match key { $(ChordKey::$k => $i,)* $(ChordKey::Media(MediaKey::$m) => $mi,)* _ => return None }) }
        #[doc(hidden)] pub const fn named_idx_by_winit(n: NamedKey) -> usize { match n { $(NamedKey::$w => $i,)* $(NamedKey::$mw => $mi,)* } }
        #[doc(hidden)] pub fn named_key_at(idx: usize) -> Option<Key> { Some(match idx { $($i => Key::$k,)* $($mi => Key::Media(MediaKey::$m),)* _ => return None }) }
    };
}
named_key_lut! {
    plain: [
        0 => (Enter, Enter), 1 => (Tab, Tab), 2 => (Escape, Escape), 3 => (Backspace, Backspace), 4 => (Delete, Delete), 5 => (Insert, Insert),
        6 => (Home, Home), 7 => (End, End), 8 => (PageUp, PageUp), 9 => (PageDown, PageDown), 10 => (Left, ArrowLeft), 11 => (Right, ArrowRight),
        12 => (Up, ArrowUp), 13 => (Down, ArrowDown), 14 => (ContextMenu, ContextMenu), 15 => (PrintScreen, PrintScreen),
        16 => (CapsLock, CapsLock), 17 => (NumLock, NumLock), 18 => (ScrollLock, ScrollLock), 19 => (ModeChange, ModeChange),
        20 => (GroupNext, GroupNext), 21 => (Pause, Pause), 30 => (BrowserBack, BrowserBack), 31 => (BrowserForward, BrowserForward),
    ],
    media: [
        22 => (PlayPause, MediaPlayPause), 23 => (Play, MediaPlay), 24 => (Pause, MediaPause), 25 => (Next, MediaTrackNext),
        26 => (Previous, MediaTrackPrevious), 27 => (Stop, MediaStop), 28 => (FastForward, MediaFastForward), 29 => (Rewind, MediaRewind),
    ]
}
const fn named_script_alias_idx(name: &[u8]) -> Option<usize> {
    match name { b"Left" => Some(10), b"Right" => Some(11), b"Up" => Some(12), b"Down" => Some(13), _ => None }
}
const _: () = {
    let (mut i, mut j) = (0, 0);
    while i < NAMED_COUNT {
        let k = &NAMED_KEYS[i];
        assert!(named_idx_by_winit(k.winit) == i, "named_idx_by_winit mismatch");
        assert!(matches!(named_idx_by_chord(k.chord), Some(x) if x == i), "named_idx_by_chord mismatch");
        assert!(matches!(named_idx_by_key(&k.key), Some(x) if x == i), "named_idx_by_key mismatch");
        let (dom, script) = (k.dom_name.as_bytes(), k.script_name.as_bytes());
        assert!(named_script_alias_idx(dom).is_none(), "script alias collides with DOM name");
        if bytes_lt(dom, script) || bytes_lt(script, dom) {
            assert!(matches!(named_script_alias_idx(script), Some(x) if x == i), "script alias override mismatch");
        }
        i += 1;
    }
    while j < MOD_COUNT { assert!(mod_idx(MODS[j].chord) == j, "mod_idx mismatch"); j += 1; }
};
fn named_field(idx: usize, field: usize) -> &'static str { pool_str(&NAMED_POOL, &NAMED_OFFS, field * NAMED_COUNT + idx) }
fn named_canonical(idx: usize) -> &'static str { pool_str(&NAMED_POOL, &NAMED_OFFS, NAMED_ALIAS_BASE + usize::from(NAMED_CANONICAL[idx])) }
fn named_idx_by_dom(name: &str) -> Option<usize> { bsearch_pool(&NAMED_POOL, &NAMED_OFFS, &NAMED_DOM_SORTED, name.as_bytes(), NAMED_DOM_BOUNDS) }

/// Maps a DOM `KeyboardEvent.key` or headless script key name (including `"F1"`–`"F24"`) to a
/// Rune `Key`. Case-sensitive (`"Enter"`, `"ArrowLeft"` / `"Left"`, `"F1"`..`"F24"`).
#[doc(hidden)] pub fn named_key_from_str(name: &str) -> Option<Key> {
    if let Some(n) = parse_function_key(name, 'F') {
        return Some(Key::Function(n));
    }
    named_idx_by_dom(name).or_else(|| named_script_alias_idx(name.as_bytes())).and_then(named_key_at)
}

/// The DOM `KeyboardEvent.key` name of `key`: a character key's text, `"F1"`..`"F24"`, or
/// the named key's DOM name (`"ArrowLeft"`, `"Enter"`, `"MediaPlayPause"`). `None` for a key
/// with no DOM name Rune knows (a lone modifier).
pub fn dom_key(key: &Key) -> Option<Cow<'static, str>> {
    match key {
        Key::Text(t) => Some(Cow::Owned(t.clone())),
        Key::Command(c) => Some(Cow::Owned(c.to_string())),
        Key::Function(n) => Some(Cow::Owned(format!("F{n}"))),
        _ => named_idx_by_key(key).map(|i| Cow::Borrowed(named_field(i, 0))),
    }
}

/// The `Key` for a DOM `KeyboardEvent.key` name: one character as `Key::Text`, `"F1"`..`"F24"`,
/// or a named key's DOM name. Case-sensitive; `None` for names Rune doesn't handle.
pub fn key_from_dom(name: &str) -> Option<Key> {
    if let Some(n) = parse_function_key(name, 'F') { return Some(Key::Function(n)); }
    if let Some(idx) = named_idx_by_dom(name) { return named_key_at(idx); }
    let single_char = match name.len() {
        1 => true,
        2..=4 if !name.as_bytes()[0].is_ascii() => name.chars().nth(1).is_none(),
        _ => false,
    };
    single_char.then(|| Key::Text(name.to_owned()))
}

// ── Physical Key Codes (W3C UI Events `KeyboardEvent.code`) ──────────────────

const DOM_CODE_COUNT: usize = 193;
const KEY_CODE_COUNT: usize = PhysicalKeyCode::F35 as usize + 1;

macro_rules! dom_code_table {
    ($($variant:ident => $name:literal),* $(,)?) => {
        const RAW_DOM_CODES: [(PhysicalKeyCode, &str); DOM_CODE_COUNT] = [$((PhysicalKeyCode::$variant, $name),)*];
        const RAW_DOM_NAMES: [&str; DOM_CODE_COUNT] = [$($name,)*];
        #[cfg(any(test, feature = "test-helpers"))]
        #[doc(hidden)] pub const DOM_CODES: &[(PhysicalKeyCode, &str)] = &RAW_DOM_CODES;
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

// `const` backing slices (promoted to `.rodata`) keep `dom_code` usable as `pub const fn`.
const DOM_CODE_POOL_DATA: [u8; pool_total_len(&RAW_DOM_NAMES)] = pack_str_pool(&RAW_DOM_NAMES);
const DOM_CODE_POOL: &[u8] = &DOM_CODE_POOL_DATA;
const DOM_CODE_OFFS_DATA: [u16; DOM_CODE_COUNT + 1] = pack_str_offsets(&RAW_DOM_NAMES, true);
const DOM_CODE_OFFS: &[u16] = &DOM_CODE_OFFS_DATA;
const RAW_DOM_IDX: ([u8; KEY_CODE_COUNT], [PhysicalKeyCode; DOM_CODE_COUNT]) = {
    assert!(RAW_DOM_CODES.len() < u8::MAX as usize, "DOM code count exceeds u8 sentinel");
    let (mut by_key, mut keys, mut i) = ([u8::MAX; KEY_CODE_COUNT], [PhysicalKeyCode::Backquote; DOM_CODE_COUNT], 0);
    while i < DOM_CODE_COUNT {
        let (key, code) = (RAW_DOM_CODES[i].0, RAW_DOM_CODES[i].0 as usize);
        assert!(code < KEY_CODE_COUNT && by_key[code] == u8::MAX, "invalid or duplicate PhysicalKeyCode in DOM code table");
        by_key[code] = i as u8;
        keys[i] = key;
        i += 1;
    }
    (by_key, keys)
};
const DOM_CODE_BY_KEY: &[u8] = &RAW_DOM_IDX.0;
const DOM_CODE_LEN_BOUNDS: (usize, usize) = pool_len_bounds(&RAW_DOM_NAMES, 0, DOM_CODE_COUNT);
static DOM_CODE_KEYS: [PhysicalKeyCode; DOM_CODE_COUNT] = RAW_DOM_IDX.1;
static DOM_CODE_SORTED: [u8; DOM_CODE_COUNT] = sort_indices(&RAW_DOM_NAMES, 0);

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
    let code = key as usize;
    if code >= DOM_CODE_BY_KEY.len() { return None; }
    let idx = DOM_CODE_BY_KEY[code];
    if idx == u8::MAX { return None; }
    Some(pool_str(DOM_CODE_POOL, DOM_CODE_OFFS, idx as usize))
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
    bsearch_pool(DOM_CODE_POOL, DOM_CODE_OFFS, &DOM_CODE_SORTED, code.as_bytes(), DOM_CODE_LEN_BOUNDS)
        .map(|idx| DOM_CODE_KEYS[idx])
}

fn named_by_alias(alias: &str) -> Option<usize> {
    bsearch_pool(&NAMED_POOL, &NAMED_OFFS, &NAMED_ALIAS_SORTED, alias.as_bytes(), NAMED_ALIAS_BOUNDS)
        .map(|idx| usize::from(NAMED_ALIAS_KEY[idx - NAMED_ALIAS_BASE]))
}

/// Lowercase chord / shortcut alias to `ChordKey` (non-function named keys).
#[doc(hidden)] pub fn chord_key_named(name: &str) -> Option<ChordKey> {
    named_by_alias(name).map(|i| NAMED_CHORDS[i])
}

/// Converts a named or function `Key` to its `ChordKey`.
#[doc(hidden)] pub fn chord_key_from_key(key: &Key) -> Option<ChordKey> {
    if let Key::Function(n) = key { return Some(ChordKey::Function(*n)); }
    named_idx_by_key(key).map(|i| NAMED_CHORDS[i])
}

/// Canonical lowercase name for a named `ChordKey` (`Chord`'s `Display`).
#[doc(hidden)] pub fn chord_key_canonical(key: ChordKey) -> &'static str {
    named_idx_by_chord(key).map_or("", named_canonical)
}

/// Keycap label for a named `ChordKey` on `platform` (`Chord::keycaps_on`).
#[doc(hidden)] pub fn chord_key_label(key: ChordKey, platform: KeyPlatform) -> &'static str {
    let field = if platform == KeyPlatform::Mac { 1 } else { 2 };
    named_idx_by_chord(key).map_or("", |i| named_field(i, field))
}

/// Normalizes a lowercase named-key alias (`"esc"` → `"escape"`, `"arrowleft"` → `"left"`).
#[doc(hidden)] pub fn canonical_named_alias(alias: &str) -> Option<&'static str> {
    named_by_alias(alias).map(named_canonical)
}

/// Keycap label for a `Shortcut`'s stable lowercase named/function key (`"space"`, `"f5"`,
/// `"enter"`, `"left"`, ...). Returns `None` for letters, digits, and punctuation. Multi-character
/// words resolve through [`crate::Label::Key`]; single characters and macOS glyphs stay as given.
#[doc(hidden)] pub fn shortcut_named_label(name: &str) -> Option<String> {
    if name == "space" { return Some(key_word("Space")); }
    if let Some(n) = parse_function_key(name, 'f') { return Some(key_word(&format!("F{n}"))); }
    let idx = named_by_alias(name)?;
    Some(key_word(named_field(idx, if cfg!(any(target_os = "macos", target_os = "ios")) { 1 } else { 3 })))
}

/// Compact cap glyph for a named `Key` in the `--keys` overlay.
#[doc(hidden)] pub fn overlay_key_label(key: &Key) -> Option<&'static str> {
    named_idx_by_key(key).map(|i| named_field(i, 4))
}

/// Compact cap label for a `Shortcut`'s stable lowercase key name in the `--keys` overlay.
#[doc(hidden)] pub fn overlay_named_label(name: &str) -> String {
    if name == "space" { return "␣".to_owned(); }
    if let Some(idx) = named_by_alias(name) { return named_field(idx, 4).to_owned(); }
    if let Some(sym) = punctuation_symbol(name) { return sym.to_owned(); }
    title_case(name)
}

// ── Punctuation & Character Names ────────────────────────────────────────────

fn punct_name(idx: usize) -> &'static str { pool_str(&PUNCT_POOL, &PUNCT_OFFS, idx) }
fn punct_idx_by_name(name: &str) -> Option<usize> { bsearch_pool(&PUNCT_POOL, &PUNCT_OFFS, &PUNCT_SORTED, name.as_bytes(), PUNCT_LEN_BOUNDS) }
fn punct_idx_by_byte(b: u8) -> Option<usize> { PUNCT_SYMS.iter().position(|&s| s == b) }

/// Parses a lowercased character name in a `Chord` string (`"space"`, `"plus"`, `"minus"`, ...).
#[doc(hidden)] pub fn char_named(name: &str) -> Option<char> {
    match name {
        "space" => Some(' '),
        "plus" => Some('+'),
        _ => punct_idx_by_name(name).map(|i| char::from(PUNCT_SYMS[i])),
    }
}

/// Canonical name for a character in `Chord`'s `Display` (`' '` → `"space"`, `'+'` → `"plus"`,
/// `','` → `"comma"`, ...).
#[doc(hidden)] pub fn char_name(c: char) -> Option<&'static str> {
    match c {
        ' ' => Some("space"),
        '+' => Some("plus"),
        _ if c.is_ascii() => punct_idx_by_byte(c as u8).map(punct_name),
        _ => None,
    }
}

/// Maps a stable punctuation name (`"minus"`, `"bracketleft"`) to its US symbol (`"-"`, `"["`).
#[doc(hidden)] pub fn punctuation_symbol(name: &str) -> Option<&'static str> {
    let idx = punct_idx_by_name(name)?;
    let Ok(s) = core::str::from_utf8(core::slice::from_ref(&PUNCT_SYMS[idx])) else { unreachable!("ASCII") };
    Some(s)
}

/// Maps a US punctuation symbol (`"-"`, `"["`) to its stable name (`"minus"`, `"bracketleft"`).
#[doc(hidden)] pub fn punctuation_name(sym: &str) -> Option<&'static str> {
    let &[b] = sym.as_bytes() else { return None };
    punct_idx_by_byte(b).map(punct_name)
}

// ── Keycap Capitalization ────────────────────────────────────────────────────

/// Capitalizes a single character for a keycap ("k" → "K"), leaving characters whose uppercase
/// isn't one reversible character ("ß", Turkish "ı") untouched.
#[doc(hidden)] pub fn cap_char(c: char) -> char {
    if c.is_ascii() {
        return c.to_ascii_uppercase();
    }
    let mut upper = c.to_uppercase();
    let (Some(u), None) = (upper.next(), upper.next()) else { return c };
    let mut lower = u.to_lowercase();
    if (lower.next(), lower.next()) == (Some(c), None) { u } else { c }
}

/// Capitalizes a single-character keycap label ("k" → "K"); multi-character labels stay as given.
#[doc(hidden)] pub fn capital_keycap(label: &str) -> String {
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
#[doc(hidden)] pub fn title_case(name: &str) -> String {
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
