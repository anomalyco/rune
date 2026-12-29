//! Explicit menu access keys (`.access_key(char)`), underline cue rendering, open-menu mnemonic
//! dispatch, and Windows/Linux `Menubar` Alt/F10/`Alt+<key>` activation helpers.

use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;

use rune::{
    ChordKey, Color, El, Key, KeyEvent, KeyHandler, Modifier, Mods, PhysicalKeyCode, Shortcut,
    Span, StateAccess, TextStyle, Tx, TxHandler, text,
};
use rune_unicode::Script;

use super::super::overlay::trigger_key;
use super::menubar::{MenubarShared, OpenChangeFn, focus_slot_menu};
use super::state::{MenuCloser, run_item_select};
use super::{Closers, Menu, MenuEntry, SetOpen};

/// Precomputed keys and focus targets for one enabled [`super::MenubarMenu`] slot.
#[derive(Clone)]
pub(super) struct EnabledSlot {
    pub(super) slot_idx: usize,
    pub(super) key: String,
    pub(super) anchor_key: String,
    pub(super) menu_key: String,
    pub(super) access_key: Option<char>,
    pub(super) has_focusable_item: bool,
    pub(super) last_item_key: Option<String>,
}

impl EnabledSlot {
    pub(super) fn from_menu(slot_idx: usize, menu: &Menu, access_key: Option<char>) -> Self {
        let mut has_focusable_item = false;
        let mut last_item_key = None;
        for (i, entry) in menu.entries.iter().enumerate() {
            if let MenuEntry::Item(item) = entry
                && item.is_focusable()
            {
                has_focusable_item = true;
                last_item_key = Some(item.resolved_key(&menu.key, i));
            }
        }
        Self {
            slot_idx,
            key: menu.key.clone(),
            anchor_key: trigger_key(&menu.key),
            menu_key: format!("{}-menu", menu.key),
            access_key,
            has_focusable_item,
            last_item_key,
        }
    }
}

/// Action taken when a single-key mnemonic matches an enabled item inside an open [`super::Menu`].
pub(super) enum MnemonicAction {
    Select {
        calls: Rc<[TxHandler]>,
        closers: Closers,
        menu_closer: Option<MenuCloser>,
        clear_cues: bool,
    },
    Submenu {
        toggle: SetOpen,
        sub_menu_key: String,
        already_open: bool,
    },
    FocusOnly,
}

/// One enabled item with an explicit `.access_key(char)` inside an open [`super::Menu`].
pub(super) struct MnemonicTarget {
    pub(super) key: char,
    pub(super) row_key: String,
    pub(super) action: MnemonicAction,
}

/// Platform default for [`super::Menubar`] Alt / F10 / `Alt+<key>` activation: on for Windows,
/// Linux, and web; off for macOS, iOS, and Android.
pub(super) const fn default_alt_activation() -> bool {
    !cfg!(any(target_os = "macos", target_os = "ios", target_os = "android"))
}

/// Normalizes an explicit menu access key, rejecting control characters, whitespace, and `&`.
pub(super) fn normalize_access_key(key: char) -> Option<char> {
    (!key.is_control() && !key.is_whitespace() && key != '&').then_some(key)
}

/// Case-insensitive Unicode scalar comparison for access-key matching.
pub(super) fn chars_match_ci(a: char, b: char) -> bool {
    if a.is_ascii() && b.is_ascii() {
        a.eq_ignore_ascii_case(&b)
    } else {
        a.to_lowercase().eq(b.to_lowercase())
    }
}

fn underline_range(label: &str, access_key: char) -> Option<Range<usize>> {
    for (idx, ch) in label.char_indices() {
        if chars_match_ci(ch, access_key) {
            return Some(idx..idx + ch.len_utf8());
        }
    }
    None
}

fn append_access_key_suffix(out: &mut String, access_key: char) -> Range<usize> {
    out.reserve(4);
    out.push('(');
    let start = out.len();
    if access_key.is_ascii() {
        out.push(access_key.to_ascii_uppercase());
    } else {
        for up in access_key.to_uppercase() {
            out.push(up);
        }
    }
    let end = out.len();
    out.push(')');
    start..end
}

/// Resolves the drawn label text and UTF-8 byte range to underline for `access_key`.
///
/// Matches the first occurrence of `access_key` inside `label` case-insensitively without altering
/// literal `&` characters. When `access_key` does not appear in `label` (such as CJK titles like
/// `"ファイル"` with `'f'`), appends `"(F)"` and underlines the appended uppercase letter.
#[cfg(test)]
pub(super) fn underline_label(label: &str, access_key: char) -> (String, Range<usize>) {
    if let Some(range) = underline_range(label, access_key) {
        return (label.to_owned(), range);
    }
    let mut out = String::with_capacity(label.len() + 4);
    out.push_str(label);
    let range = append_access_key_suffix(&mut out, access_key);
    (out, range)
}

/// Builds a menu or menubar label text element, underlining `access_key` only while `show_cues` is
/// `true`. Keeps literal `&` characters untouched.
pub(super) fn access_key_text(
    mut label: String,
    access_key: Option<char>,
    show_cues: bool,
    font: TextStyle,
    ink: Color,
    truncate: bool,
) -> El {
    let mut e = if show_cues && let Some(key) = access_key {
        let range = underline_range(&label, key)
            .unwrap_or_else(|| append_access_key_suffix(&mut label, key));
        text(label)
            .key("label")
            .font(font)
            .color(ink)
            .spans([Span::new(range.start, range.end).underline(ink)])
    } else {
        text(label).key("label").font(font).color(ink)
    };
    if truncate {
        e = e.truncate();
    }
    e
}

/// Extracts a single non-whitespace, non-control character from `ev.key`.
fn single_char_key(ev: &KeyEvent) -> Option<char> {
    if let Key::Text(t) = &ev.key {
        let mut chars = t.chars();
        if let (Some(c), None) = (chars.next(), chars.next())
            && !c.is_whitespace()
            && !c.is_control()
        {
            return Some(c);
        }
    }
    None
}

fn is_non_latin_char(c: char) -> bool {
    !c.is_ascii() && rune_unicode::script(c) != Script::Latin
}

/// Returns the unshifted US-layout printable character for `code`, reusing [`Shortcut`]'s
/// physical key table (the same mapping backing `Chord::matches_tx`).
fn physical_us_char(code: PhysicalKeyCode) -> Option<char> {
    let shortcut = Shortcut::from_physical_key(code, Mods::default()).ok()?;
    match shortcut.to_chord().key() {
        ChordKey::Char(c) if !c.is_whitespace() && !c.is_control() => Some(c),
        _ => None,
    }
}

/// Returns the US-layout fallback character for a non-Latin key press (such as Greek, Cyrillic,
/// or multi-scalar Indic/Arabic text) when `AltGr` is inactive and neither the typed text nor
/// `tx.key_base()` is ASCII or Latin-script, so AZERTY, QWERTZ, Dvorak, and accented Latin
/// layouts keep their logical characters.
fn non_latin_physical_fallback(
    ev: &KeyEvent,
    tx: &Tx,
    printable_base: Option<char>,
    allow_key_base: bool,
) -> Option<char> {
    if tx.key_modifier_state().alt_graph() {
        return None;
    }
    if tx.key_base().is_some_and(|b| !is_non_latin_char(b)) {
        return None;
    }
    let typed_non_latin = match &ev.key {
        Key::Text(t) => {
            !t.is_empty()
                && t.chars().all(|c| !c.is_whitespace() && !c.is_control() && is_non_latin_char(c))
        }
        _ => allow_key_base && printable_base.is_some_and(is_non_latin_char),
    };
    if !typed_non_latin {
        return None;
    }
    tx.physical_key().and_then(physical_us_char)
}

/// Ordered mnemonic candidates for `ev`: the typed logical character first, then `tx.key_base()`
/// when `allow_key_base` is `true` (for `Alt+<key>` chords), and finally the US-layout physical
/// key fallback for non-Latin layouts. Callers try each candidate in order so a matching
/// non-Latin access key always takes precedence over the physical-key fallback.
fn mnemonic_candidates(ev: &KeyEvent, tx: &Tx, allow_key_base: bool) -> [Option<char>; 3] {
    let logical = single_char_key(ev);
    let printable_base = tx.key_base().filter(|c| !c.is_whitespace() && !c.is_control());
    let base = if allow_key_base { printable_base.filter(|&b| logical != Some(b)) } else { None };
    let physical = non_latin_physical_fallback(ev, tx, printable_base, allow_key_base)
        .filter(|&p| logical != Some(p) && base != Some(p));
    [logical, base, physical]
}

fn find_matching_target(targets: &[MnemonicTarget], ch: char) -> Option<(usize, bool)> {
    let mut first: Option<usize> = None;
    for (i, t) in targets.iter().enumerate() {
        if chars_match_ci(t.key, ch) {
            if let Some(idx) = first {
                return Some((idx, true));
            }
            first = Some(i);
        }
    }
    first.map(|idx| (idx, false))
}

pub(super) fn is_lone_alt_release(ev: &KeyEvent) -> bool {
    matches!(
        ev.key,
        Key::Modifier { modifier: Modifier::AltLeft | Modifier::AltRight, pressed: false }
    )
}

pub(super) fn is_plain_f10(ev: &KeyEvent) -> bool {
    ev.key == Key::Function(10) && ev.mods == Mods::default()
}

pub(super) fn is_alt_mnemonic_chord(ev: &KeyEvent, tx: &Tx) -> bool {
    ev.mods.alt
        && !(ev.mods.ctrl || ev.mods.cmd || ev.mods.logo || ev.mods.shift)
        && !tx.key_modifier_state().alt_graph()
        && !tx.key_modifier_state().hyper()
        && !tx.key_modifier_state().xkb_meta()
}

pub(super) fn is_plain_mnemonic_key(ev: &KeyEvent, tx: &Tx) -> bool {
    !(ev.mods.alt || ev.mods.ctrl || ev.mods.cmd || ev.mods.logo)
        && !tx.key_modifier_state().hyper()
        && !tx.key_modifier_state().xkb_meta()
}

/// Attaches open-menu single-key mnemonic handling to `surface` (`role="menu"`).
///
/// When exactly one enabled item matches the pressed character, activates it (or opens its
/// controlled submenu and focuses inside). When multiple enabled items share the same access key,
/// cycles keyboard focus among them without activating. When no access key matches, returns
/// `false` so Rune's built-in focus-moving typeahead runs unchanged.
pub(super) fn wire_menu_mnemonics(surface: El, targets: Vec<MnemonicTarget>) -> El {
    if targets.is_empty() {
        return surface;
    }
    let targets: Rc<[MnemonicTarget]> = targets.into();
    surface.chain_on_key_handler(KeyHandler::from_erased(move |s, ev, tx| -> bool {
        if !is_plain_mnemonic_key(ev, tx) {
            return false;
        }
        let Some((ch, first_idx, has_multiple)) = mnemonic_candidates(ev, tx, false)
            .into_iter()
            .flatten()
            .find_map(|ch| find_matching_target(&targets, ch).map(|(idx, multi)| (ch, idx, multi)))
        else {
            return false;
        };
        if !has_multiple {
            if tx.key_repeat() {
                return true;
            }
            let target = &targets[first_idx];
            match &target.action {
                MnemonicAction::Select { calls, closers, menu_closer, clear_cues } => {
                    run_item_select(s, tx, closers, menu_closer.as_ref(), *clear_cues, calls);
                }
                MnemonicAction::Submenu { toggle, sub_menu_key, already_open } => {
                    tx.focus_when_shown(sub_menu_key.clone(), true);
                    if !*already_open {
                        toggle.call(s, true, tx);
                    }
                }
                MnemonicAction::FocusOnly => {
                    tx.focus(target.row_key.clone(), true);
                }
            }
            return true;
        }
        let focused = tx.focused();
        let mut seen_current = false;
        let mut next_idx = first_idx;
        for (i, t) in targets.iter().enumerate() {
            if !chars_match_ci(t.key, ch) {
                continue;
            }
            if seen_current {
                next_idx = i;
                break;
            }
            if focused == Some(t.row_key.as_str()) {
                seen_current = true;
            }
        }
        tx.focus(targets[next_idx].row_key.clone(), true);
        true
    }))
}

/// Finds the enabled menubar slot matching `ch`, cycling to the next match when `current_slot_idx`
/// already refers to a matching slot.
pub(super) fn find_matching_slot(
    slots: &[EnabledSlot],
    current_slot_idx: Option<usize>,
    ch: char,
) -> Option<&EnabledSlot> {
    let mut first: Option<&EnabledSlot> = None;
    let mut seen_current = false;
    for slot in slots {
        if !slot.access_key.is_some_and(|k| chars_match_ci(k, ch)) {
            continue;
        }
        if seen_current {
            return Some(slot);
        }
        if first.is_none() {
            first = Some(slot);
        }
        if current_slot_idx == Some(slot.slot_idx) {
            seen_current = true;
        }
    }
    first
}

fn find_matching_slot_for_event<'a>(
    slots: &'a [EnabledSlot],
    current_slot_idx: Option<usize>,
    ev: &KeyEvent,
    tx: &Tx,
    allow_key_base: bool,
) -> Option<&'a EnabledSlot> {
    mnemonic_candidates(ev, tx, allow_key_base)
        .into_iter()
        .flatten()
        .find_map(|ch| find_matching_slot(slots, current_slot_idx, ch))
}

/// Handles lone Alt release, plain `F10`, and `Alt+<char>` activation chords for [`super::Menubar`].
#[allow(clippy::too_many_arguments)]
pub(super) fn handle_menubar_activation_key(
    mut s: StateAccess<'_>,
    ev: &KeyEvent,
    tx: &mut Tx,
    menubar_key: &str,
    slots: &[EnabledSlot],
    shared: &MenubarShared,
    set: &OpenChangeFn,
    allow_lone_alt: bool,
) -> bool {
    if slots.is_empty() {
        return false;
    }
    if (allow_lone_alt && is_lone_alt_release(ev)) || is_plain_f10(ev) {
        if tx.key_repeat() {
            return true;
        }
        if shared.live_open.replace(None).is_some() {
            shared.close_submenus(s.reborrow(), tx);
            set(s, None, tx);
            tx.set_keyboard_cues(false);
            tx.restore_menu_return_focus();
        } else if tx.focus_within(menubar_key) && tx.keyboard_cues_latched() {
            tx.set_keyboard_cues(false);
            tx.restore_menu_return_focus();
        } else {
            if !tx.focus_within(menubar_key) {
                tx.save_menu_return_focus();
                tx.focus(slots[0].anchor_key.clone(), true);
            }
            tx.set_keyboard_cues(true);
        }
        return true;
    }
    if is_alt_mnemonic_chord(ev, tx)
        && let Some(target) =
            find_matching_slot_for_event(slots, shared.live_open.get(), ev, tx, true)
    {
        if tx.key_repeat() {
            return true;
        }
        if shared.live_open.get().is_none() && !tx.focus_within(menubar_key) {
            tx.save_menu_return_focus();
        }
        tx.set_keyboard_cues(true);
        if shared.live_open.replace(Some(target.slot_idx)) != Some(target.slot_idx) {
            shared.close_submenus(s.reborrow(), tx);
            set(s, Some(&target.key), tx);
        }
        focus_slot_menu(tx, target, true, false);
        return true;
    }
    false
}

/// Handles Escape (exiting an armed closed bar back to saved focus) and single-key slot mnemonics
/// while focus rests on a trigger of a closed [`super::Menubar`].
pub(super) fn handle_closed_menubar_key(
    s: StateAccess<'_>,
    ev: &KeyEvent,
    tx: &mut Tx,
    slots: &[EnabledSlot],
    live_open: &Cell<Option<usize>>,
    set: &OpenChangeFn,
) -> bool {
    if live_open.get().is_some() {
        return false;
    }
    if ev.key == Key::Escape && super::plain(ev) {
        if !tx.key_repeat() {
            tx.set_keyboard_cues(false);
            tx.restore_menu_return_focus();
        }
        return true;
    }
    if is_plain_mnemonic_key(ev, tx)
        && let Some(target) = find_matching_slot_for_event(slots, None, ev, tx, false)
    {
        if !tx.key_repeat() {
            tx.set_keyboard_cues(true);
            live_open.set(Some(target.slot_idx));
            set(s, Some(&target.key), tx);
            focus_slot_menu(tx, target, true, false);
        }
        return true;
    }
    false
}
