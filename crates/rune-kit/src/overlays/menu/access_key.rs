//! Explicit menu access keys (`.access_key(char)`), underline cue rendering, open-menu mnemonic
//! dispatch, and Windows/Linux `Menubar` Alt/F10/`Alt+<key>` activation helpers.

use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;

use rune::{Color, El, Key, KeyEvent, Modifier, Mods, Span, TextStyle, Tx, text};

use super::super::overlay::trigger_key;
use super::menubar::{OpenChangeFn, focus_slot_menu};
use super::{AnyState, Bind, Closers, KeyFn, Menu, MenuEntry, close_submenus};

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
                && item.is_enabled()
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

/// Type-erased [`super::MenuItem::on_select_tx`] callback.
pub(super) type SelectFn = Rc<dyn Fn(&mut AnyState, &mut Tx)>;

/// One state-erased item select callback paired with typed element binders so both pointer/Enter
/// presses and single-key open-menu mnemonics invoke the exact same callback without making `Menu`
/// generic over app state.
#[derive(Clone)]
pub(super) struct SelectEntry {
    pub(super) call: SelectFn,
    pub(super) press: Rc<dyn Fn(El, SelectFn) -> El>,
    pub(super) key: Bind<KeyFn>,
}

impl SelectEntry {
    pub(super) fn new<S: 'static>(f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        Self {
            call: Rc::new(move |s: &mut AnyState, tx: &mut Tx| {
                if let Some(s) = s.downcast_mut::<S>() {
                    f(s, tx);
                }
            }),
            press: Rc::new(|e: El, h: SelectFn| {
                e.on_press_tx(move |s: &mut S, tx: &mut Tx| h(s as &mut AnyState, tx))
            }),
            key: Rc::new(|e: El, h: KeyFn| {
                e.chain_on_key(move |s: &mut S, ev: &KeyEvent, tx: &mut Tx| {
                    h(s as &mut AnyState, ev, tx)
                })
            }),
        }
    }
}

/// Action taken when a single-key mnemonic matches an enabled item inside an open [`super::Menu`].
pub(super) enum MnemonicAction {
    Select {
        calls: Rc<[SelectFn]>,
        closers: Closers,
        keep_cues: bool,
    },
    Submenu {
        toggle: super::SetOpen,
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

/// Resolves the drawn label text and UTF-8 byte range to underline for `access_key`.
///
/// Matches the first occurrence of `access_key` inside `label` case-insensitively without altering
/// literal `&` characters. When `access_key` does not appear in `label` (such as CJK titles like
/// `"ファイル"` with `'f'`), appends `"(F)"` and underlines the appended uppercase letter.
pub(super) fn underline_label(label: &str, access_key: char) -> (String, Range<usize>) {
    for (idx, ch) in label.char_indices() {
        if chars_match_ci(ch, access_key) {
            return (label.to_owned(), idx..idx + ch.len_utf8());
        }
    }
    let mut out = String::with_capacity(label.len() + 4);
    out.push_str(label);
    out.push('(');
    let start = out.len();
    for up in access_key.to_uppercase() {
        out.push(up);
    }
    let end = out.len();
    out.push(')');
    (out, start..end)
}

/// Builds a menu or menubar label text element, underlining `access_key` only while `show_cues` is
/// `true`. Keeps literal `&` characters untouched.
pub(super) fn access_key_text(
    label: String,
    access_key: Option<char>,
    show_cues: bool,
    font: TextStyle,
    ink: Color,
    truncate: bool,
) -> El {
    let mut e = if show_cues && let Some(key) = access_key {
        let (shown, range) = underline_label(&label, key);
        text(shown)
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

/// Extracts a single non-whitespace character from `ev`, optionally falling back to `key_base`.
pub(super) fn single_char_key(ev: &KeyEvent, key_base: Option<char>) -> Option<char> {
    if let Key::Text(t) = &ev.key {
        let mut chars = t.chars();
        if let (Some(c), None) = (chars.next(), chars.next())
            && !c.is_whitespace()
            && !c.is_control()
        {
            return Some(c);
        }
    }
    key_base.filter(|c| !c.is_whitespace() && !c.is_control())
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
pub(super) fn wire_menu_mnemonics(
    surface: El,
    targets: Vec<MnemonicTarget>,
    bind: Option<Bind<KeyFn>>,
) -> El {
    if targets.is_empty() {
        return surface;
    }
    let targets: Rc<[MnemonicTarget]> = targets.into();
    let dispatch = Rc::new(move |s: Option<&mut AnyState>, ev: &KeyEvent, tx: &mut Tx| -> bool {
        if !is_plain_mnemonic_key(ev, tx) {
            return false;
        }
        let Some(ch) = single_char_key(ev, None) else {
            return false;
        };
        let matches: Vec<usize> = targets
            .iter()
            .enumerate()
            .filter_map(|(i, t)| chars_match_ci(t.key, ch).then_some(i))
            .collect();
        if matches.is_empty() {
            return false;
        }
        if matches.len() == 1 {
            if tx.key_repeat() {
                return true;
            }
            let target = &targets[matches[0]];
            match (&target.action, s) {
                (MnemonicAction::Select { calls, closers, keep_cues }, Some(state)) => {
                    close_submenus(closers, state);
                    if !*keep_cues {
                        tx.set_keyboard_cues(false);
                    }
                    for call in calls.iter() {
                        call(state, tx);
                    }
                }
                (MnemonicAction::Submenu { toggle, sub_menu_key, already_open }, Some(state)) => {
                    if !*already_open {
                        toggle(state, true);
                    }
                    tx.focus_when_shown(sub_menu_key.clone(), true);
                }
                _ => {
                    tx.focus(target.row_key.clone(), true);
                }
            }
            return true;
        }
        let focused = tx.focused();
        let current = focused.and_then(|k| {
            matches.iter().position(|&idx| targets[idx].row_key == k)
        });
        let next_pos = match current {
            Some(pos) => (pos + 1) % matches.len(),
            None => 0,
        };
        tx.focus(targets[matches[next_pos]].row_key.clone(), true);
        true
    });
    match bind {
        Some(bind) => bind(
            surface,
            Rc::new(move |s: &mut AnyState, ev: &KeyEvent, tx: &mut Tx| {
                dispatch(Some(s), ev, tx)
            }),
        ),
        None => surface.on_key_any(move |ev: &KeyEvent, tx: &mut Tx| dispatch(None, ev, tx)),
    }
}

/// Finds the enabled menubar slot matching `ch`, cycling to the next match when `current_slot_idx`
/// already refers to a matching slot.
pub(super) fn find_matching_slot(
    slots: &[EnabledSlot],
    current_slot_idx: Option<usize>,
    ch: char,
) -> Option<&EnabledSlot> {
    let matches: Vec<usize> = slots
        .iter()
        .enumerate()
        .filter_map(|(i, slot)| {
            slot.access_key.filter(|&k| chars_match_ci(k, ch)).map(|_| i)
        })
        .collect();
    if matches.is_empty() {
        return None;
    }
    if matches.len() == 1 {
        return Some(&slots[matches[0]]);
    }
    let cur = current_slot_idx
        .and_then(|idx| matches.iter().position(|&i| slots[i].slot_idx == idx));
    let next = match cur {
        Some(pos) => (pos + 1) % matches.len(),
        None => 0,
    };
    Some(&slots[matches[next]])
}

/// Handles lone Alt release, plain `F10`, and `Alt+<char>` activation chords for [`super::Menubar`].
#[allow(clippy::too_many_arguments)]
pub(super) fn handle_menubar_activation_key(
    s: &mut AnyState,
    ev: &KeyEvent,
    tx: &mut Tx,
    menubar_key: &str,
    slots: &[EnabledSlot],
    live_open: &Cell<Option<usize>>,
    closers: &Closers,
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
        if live_open.replace(None).is_some() {
            close_submenus(closers, s);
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
        && let Some(ch) = single_char_key(ev, tx.key_base())
        && let Some(target) = find_matching_slot(slots, live_open.get(), ch)
    {
        if tx.key_repeat() {
            return true;
        }
        if live_open.get().is_none() && !tx.focus_within(menubar_key) {
            tx.save_menu_return_focus();
        }
        tx.set_keyboard_cues(true);
        if live_open.replace(Some(target.slot_idx)) != Some(target.slot_idx) {
            close_submenus(closers, s);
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
    s: &mut AnyState,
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
        && let Some(ch) = single_char_key(ev, None)
        && let Some(target) = find_matching_slot(slots, None, ch)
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