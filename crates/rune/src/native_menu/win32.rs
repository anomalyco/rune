//! Win32 native menu bars (`CreateMenu` / `CreatePopupMenu` / `AppendMenuW` / `SetMenu` /
//! `DrawMenuBar`) for standard OS-decorated Windows windows (`!borderless && titlebar.is_none()`,
//! corresponding to `DecorationMode::Server`).
//!
//! Custom-titlebar (`App::titlebar`) and borderless windows keep the Win32 menu bar unattached so
//! Rune's custom chrome is never clobbered. Named top-level menus (`MenuItem::menu`) become
//! top-level pop-ups on the window's menu bar; macOS-only `Location::App` (including
//! `MenuItem::about`) and `Location::Dock` entries are omitted from the Win32 bar.
//!
//! Planning, label/shortcut formatting, flag calculation, command-ID tables and accelerator
//! matching are pure Rust so they compile and test on every platform.

use super::{Description, EntryKind, Location};
use crate::{KeyEvent, Mods, PhysicalKeyCode, Shortcut};

/// Win32 `MF_*` flag values, kept in plain `u32` so planning tests run on every OS and
/// cross-checked at compile time against `windows_sys` on Windows.
pub(super) const FLAG_STRING: u32 = 0x0000_0000;
pub(super) const FLAG_GRAYED: u32 = 0x0000_0001;
pub(super) const FLAG_CHECKED: u32 = 0x0000_0008;
pub(super) const FLAG_POPUP: u32 = 0x0000_0010;
#[cfg(target_os = "windows")]
pub(super) const FLAG_SEPARATOR: u32 = 0x0000_0800;

#[cfg(target_os = "windows")]
const _: () = {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MF_CHECKED, MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING};
    assert!(FLAG_STRING == MF_STRING);
    assert!(FLAG_GRAYED == MF_GRAYED);
    assert!(FLAG_CHECKED == MF_CHECKED);
    assert!(FLAG_POPUP == MF_POPUP);
    assert!(FLAG_SEPARATOR == MF_SEPARATOR);
};

/// First Win32 `WM_COMMAND` id assigned to a menu item. Kept clear of standard dialog ids
/// (`1..=11`) and `WM_SYSCOMMAND`'s `0xF000..` range.
pub(super) const COMMAND_BASE: u16 = 0x1000;
/// Last Win32 `WM_COMMAND` id assigned to a menu item (inclusive).
pub(super) const COMMAND_MAX: u16 = 0xEFFF;

/// Case-insensitive comparison of two Unicode scalar values for menu access keys.
fn chars_match_ci(a: char, b: char) -> bool {
    if a.is_ascii() && b.is_ascii() {
        a.eq_ignore_ascii_case(&b)
    } else {
        a.to_lowercase().eq(b.to_lowercase())
    }
}

/// Escapes a title so Windows shows it literally: `&` would underline the next character as a
/// mnemonic and a tab would start the right-aligned shortcut column. Shared with `popup_menu::win32`.
pub(crate) fn escape_title(title: &str) -> String {
    let bytes = title.as_bytes();
    if !bytes.iter().any(|&b| b == b'&' || b == b'\t') {
        return title.to_owned();
    }
    let mut out = String::with_capacity(title.len() + 4);
    let mut last = 0;
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'&' || b == b'\t' {
            out.push_str(&title[last..i]);
            out.push_str(if b == b'&' { "&&" } else { " " });
            last = i + 1;
        }
    }
    out.push_str(&title[last..]);
    out
}

/// Escapes `title` for Win32 menus while optionally inserting a single mnemonic `&` before the
/// first case-insensitive match of `access_key`, or appending `(&X)` when absent (for example on
/// CJK labels). Literal `&` characters in `title` are always doubled to `&&`. Shared with
/// `popup_menu::win32`.
pub(crate) fn format_title_with_access_key(title: &str, access_key: Option<char>) -> String {
    let Some(key) = access_key.and_then(super::normalize_access_key) else {
        return escape_title(title);
    };
    let mut out = String::with_capacity(title.len() + 4);
    let mut inserted = false;
    if title.is_ascii() && key.is_ascii() {
        let key_byte = key as u8;
        for &b in title.as_bytes() {
            if b == b'&' {
                out.push_str("&&");
            } else if b == b'\t' {
                out.push(' ');
            } else {
                if !inserted && b.eq_ignore_ascii_case(&key_byte) {
                    out.push('&');
                    inserted = true;
                }
                out.push(char::from(b));
            }
        }
        if !inserted {
            out.push_str("(&");
            out.push(char::from(key_byte.to_ascii_uppercase()));
            out.push(')');
        }
        return out;
    }
    for ch in title.chars() {
        if ch == '&' {
            out.push_str("&&");
        } else if ch == '\t' {
            out.push(' ');
        } else {
            if !inserted && chars_match_ci(ch, key) {
                out.push('&');
                inserted = true;
            }
            out.push(ch);
        }
    }
    if !inserted {
        out.push_str("(&");
        for up in key.to_uppercase() {
            out.push(up);
        }
        out.push(')');
    }
    out
}

/// Formats a menu item's title with an optional mnemonic `access_key` and its right-aligned
/// shortcut hint after a tab, as Windows menus draw it. Shared with `popup_menu::win32`.
pub(crate) fn format_item_label_with_access_key(
    title: &str,
    access_key: Option<char>,
    equivalent: Option<&Shortcut>,
) -> String {
    let mut title = format_title_with_access_key(title, access_key);
    if let Some(shortcut) = equivalent {
        title.push('\t');
        for (i, cap) in shortcut.menu_keycaps().iter().enumerate() {
            if i > 0 {
                title.push('+');
            }
            title.push_str(cap);
        }
    }
    title
}

/// Formats a menu item's title with its right-aligned shortcut hint after a tab, as Windows menus
/// draw it. Shared with `popup_menu::win32`.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn format_item_label(title: &str, equivalent: Option<&Shortcut>) -> String {
    format_item_label_with_access_key(title, None, equivalent)
}

/// Win32 `AppendMenuW` flags for a leaf action item.
pub(super) const fn action_flags(enabled: bool, checked: bool) -> u32 {
    FLAG_STRING
        | if enabled { 0 } else { FLAG_GRAYED }
        | if checked { FLAG_CHECKED } else { 0 }
}

/// Win32 `AppendMenuW` flags for a nested submenu item.
pub(super) const fn submenu_flags(enabled: bool, checked: bool) -> u32 {
    FLAG_STRING
        | FLAG_POPUP
        | if enabled { 0 } else { FLAG_GRAYED }
        | if checked { FLAG_CHECKED } else { 0 }
}

/// Win32 `AppendMenuW` flags for a top-level menu bar popup.
pub(super) const fn top_menu_flags() -> u32 {
    FLAG_STRING | FLAG_POPUP
}

/// Extracts our menu command id from `WM_COMMAND`'s `wparam` and `lparam`, returning `None` for
/// child-control notifications (`lparam != 0`), non-menu notify codes (`HIWORD(wparam) != 0`), or
/// ids outside `COMMAND_BASE..=COMMAND_MAX`.
pub(super) const fn menu_command_id(wparam: usize, lparam: isize) -> Option<u16> {
    if lparam != 0 {
        return None;
    }
    let notify = ((wparam >> 16) & 0xFFFF) as u16;
    if notify != 0 {
        return None;
    }
    let id = (wparam & 0xFFFF) as u16;
    if id >= COMMAND_BASE && id <= COMMAND_MAX { Some(id) } else { None }
}

/// One allocated Win32 command slot.
#[derive(Clone, Debug, PartialEq, Eq)]
struct CommandEntry {
    id: String,
    enabled: bool,
}

/// Maps 16-bit Win32 `WM_COMMAND` ids (`COMMAND_BASE..=COMMAND_MAX`) back to Rune menu item ids.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct CommandTable {
    entries: Vec<CommandEntry>,
}

impl CommandTable {
    /// Allocates the next Win32 command id for `id`, or `None` once `COMMAND_MAX` is exhausted.
    pub(super) fn alloc(&mut self, id: String, enabled: bool) -> Option<u16> {
        let offset = u16::try_from(self.entries.len()).ok()?;
        let cmd_id = COMMAND_BASE.checked_add(offset)?;
        if cmd_id > COMMAND_MAX {
            return None;
        }
        self.entries.push(CommandEntry { id, enabled });
        Some(cmd_id)
    }

    /// Resolves a `WM_COMMAND` id to an enabled item's id, refusing disabled or out-of-range ids.
    pub(super) fn lookup(&self, command_id: u16) -> Option<&str> {
        let index = usize::from(command_id.checked_sub(COMMAND_BASE)?);
        let entry = self.entries.get(index)?;
        entry.enabled.then_some(entry.id.as_str())
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }
}

/// An enabled menu item's keyboard accelerator, active while the Win32 menu bar is attached.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct AcceleratorEntry {
    pub shortcut: Shortcut,
    pub id: String,
    pub keys_first: bool,
}

/// One planned entry inside a Win32 popup menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum EntryPlan {
    Action {
        command_id: u16,
        label: String,
        flags: u32,
    },
    Separator,
    Submenu {
        label: String,
        flags: u32,
        children: Vec<EntryPlan>,
    },
}

/// One planned top-level menu on the Win32 menu bar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct TopMenuPlan {
    #[cfg_attr(not(test), allow(dead_code))]
    pub name: String,
    pub title: String,
    pub entries: Vec<EntryPlan>,
}

/// Complete Win32 menu bar plan derived from a validated `Description` snapshot.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct BarPlan {
    pub tops: Vec<TopMenuPlan>,
    pub commands: CommandTable,
    pub accelerators: Vec<AcceleratorEntry>,
}

/// Standard menu bar ordering: File, Edit, app menus (in first-seen order), Window, Help.
fn top_rank(name: &str) -> u8 {
    match name {
        "File" => 1,
        "Edit" => 2,
        "Window" => 4,
        "Help" => 5,
        _ => 3,
    }
}

/// Orders entries within a single menu according to `MenuItem::after`, matching macOS's
/// `anchor_index` semantics: items naming the same anchor chain in the order given, and an anchor
/// not present in this menu appends at the end.
fn order_entries<'a>(entries: &'a [&'a Description]) -> Vec<&'a Description> {
    let mut ordered: Vec<&'a Description> = Vec::with_capacity(entries.len());
    // Tracks the last item placed after each anchor so chained items keep their order.
    let mut chained: Vec<(&'a str, *const Description)> = Vec::new();
    for &entry in entries {
        let insert_at = entry.meta.after.as_deref().and_then(|anchor| {
            let pos = chained
                .iter()
                .find(|(a, _)| *a == anchor)
                .and_then(|(_, ptr)| ordered.iter().position(|d| std::ptr::eq(*d, *ptr)))
                .or_else(|| {
                    ordered
                        .iter()
                        .position(|d| !matches!(d.kind, EntryKind::Separator) && d.meta.id == anchor)
                });
            pos.map(|i| (anchor, i + 1))
        });
        if let Some((anchor, index)) = insert_at {
            ordered.insert(index, entry);
            chained.retain(|(a, _)| *a != anchor);
            chained.push((anchor, entry as *const Description));
        } else {
            ordered.push(entry);
        }
    }
    ordered
}

fn plan_entries(
    entries: &[&Description],
    ancestors_enabled: bool,
    commands: &mut CommandTable,
    accelerators: &mut Vec<AcceleratorEntry>,
) -> Vec<EntryPlan> {
    let ordered = order_entries(entries);
    let mut out = Vec::with_capacity(ordered.len());
    for d in ordered {
        match &d.kind {
            EntryKind::Separator => out.push(EntryPlan::Separator),
            EntryKind::Action => {
                let effective_enabled = ancestors_enabled && d.meta.enabled;
                let Some(command_id) = commands.alloc(d.meta.id.clone(), effective_enabled) else {
                    continue;
                };
                if effective_enabled && let Some(shortcut) = &d.meta.equivalent {
                    accelerators.push(AcceleratorEntry {
                        shortcut: shortcut.clone(),
                        id: d.meta.id.clone(),
                        keys_first: d.meta.keys_first,
                    });
                }
                out.push(EntryPlan::Action {
                    command_id,
                    label: format_item_label_with_access_key(&d.meta.title, d.meta.access_key, d.meta.equivalent.as_ref()),
                    flags: action_flags(effective_enabled, d.meta.checked),
                });
            }
            EntryKind::Submenu(children) => {
                let effective_enabled = ancestors_enabled && d.meta.enabled;
                let child_refs: Vec<&Description> = children.iter().collect();
                let planned_children = plan_entries(&child_refs, effective_enabled, commands, accelerators);
                out.push(EntryPlan::Submenu {
                    label: format_title_with_access_key(&d.meta.title, d.meta.access_key),
                    flags: submenu_flags(effective_enabled, d.meta.checked),
                    children: planned_children,
                });
            }
        }
    }
    out
}

/// Plans a Win32 menu bar from `descriptions`, turning each distinct `Location::Named` group into
/// a top-level menu titled with `label_menu(name)`. `Location::App` and `Location::Dock` items are
/// macOS-only and omitted from the Windows menu bar.
#[inline]
pub(super) fn plan_menu_bar(
    descriptions: &[Description],
    label_menu: impl Fn(&str) -> String,
) -> BarPlan {
    plan_menu_bar_dyn(descriptions, &label_menu)
}

/// Non-generic body of [`plan_menu_bar`], compiled once for every `label_menu` closure.
fn plan_menu_bar_dyn(descriptions: &[Description], label_menu: &dyn Fn(&str) -> String) -> BarPlan {
    let mut groups: Vec<(&str, Vec<&Description>)> = Vec::new();
    for d in descriptions {
        let Location::Named(name) = &d.meta.location else {
            continue;
        };
        if let Some((_, list)) = groups.iter_mut().find(|(n, _)| *n == name.as_str()) {
            list.push(d);
        } else {
            let pos = groups
                .iter()
                .position(|(n, _)| top_rank(n) > top_rank(name))
                .unwrap_or(groups.len());
            groups.insert(pos, (name.as_str(), vec![d]));
        }
    }
    let mut commands = CommandTable::default();
    let mut accelerators = Vec::new();
    let tops = groups
        .into_iter()
        .map(|(name, items)| {
            let top_access_key = items.iter().find_map(|d| d.meta.menu_access_key);
            let entries = plan_entries(&items, true, &mut commands, &mut accelerators);
            TopMenuPlan {
                name: name.to_owned(),
                title: format_title_with_access_key(&label_menu(name), top_access_key),
                entries,
            }
        })
        .collect();
    BarPlan { tops, commands, accelerators }
}

/// Whether a key press matches a menu item's `shortcut`. Letter and digit shortcuts follow the
/// logical character when mapped (matching `menu_keycaps` on alternate layouts like Dvorak);
/// non-alphanumeric keys (F-keys, arrows, punctuation) and unmapped chords fall back to physical
/// key + modifiers.
pub(super) fn matches_accelerator(
    shortcut: &Shortcut,
    physical: Option<PhysicalKeyCode>,
    logical: Option<&KeyEvent>,
    mods: Mods,
) -> bool {
    if let Some(ev) = logical && shortcut.matches_key(ev) {
        return true;
    }
    let is_alnum = crate::shortcuts::us_char(shortcut.physical_key())
        .is_some_and(|c| c.is_ascii_alphanumeric());
    if is_alnum && logical.is_some() {
        return false;
    }
    physical.is_some_and(|code| Shortcut::from_physical_key(code, mods).ok().as_ref() == Some(shortcut))
}

/// Returns the first enabled accelerator matching the key press: `(item_id, keys_first)`.
pub(super) fn find_accelerator<'a>(
    accelerators: &'a [AcceleratorEntry],
    physical: Option<PhysicalKeyCode>,
    logical: Option<&KeyEvent>,
    mods: Mods,
) -> Option<(&'a str, bool)> {
    accelerators
        .iter()
        .find(|entry| matches_accelerator(&entry.shortcut, physical, logical, mods))
        .map(|entry| (entry.id.as_str(), entry.keys_first))
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
mod imp;

#[cfg(target_os = "windows")]
pub(crate) use imp::{Native, OwnedMenu, wide};

#[cfg(test)]
#[path = "win32_tests.rs"]
mod tests;
