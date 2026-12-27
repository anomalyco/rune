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

use super::plan::{chars_match_ci, group_named_menus, order_entries};
#[cfg(any(test, feature = "test-hooks", target_os = "windows"))]
#[doc(hidden)] pub use super::plan::{AcceleratorEntry, find_accelerator};
use super::{Description, EntryKind};
#[doc(hidden)] pub use super::MAX_SUBMENU_DEPTH;
use crate::Shortcut;

/// Win32 `MF_*` flag values, kept in plain `u32` so planning tests run on every OS and
/// cross-checked at compile time against `rune_win32` on Windows.
#[doc(hidden)] pub const FLAG_STRING: u32 = 0x0000_0000;
#[doc(hidden)] pub const FLAG_GRAYED: u32 = 0x0000_0001;
#[doc(hidden)] pub const FLAG_CHECKED: u32 = 0x0000_0008;
#[doc(hidden)] pub const FLAG_POPUP: u32 = 0x0000_0010;
#[cfg(target_os = "windows")]
#[doc(hidden)] pub const FLAG_SEPARATOR: u32 = 0x0000_0800;

#[cfg(target_os = "windows")]
const _: () = {
    use rune_win32::Win32::UI::WindowsAndMessaging::{MF_CHECKED, MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING};
    assert!(FLAG_STRING == MF_STRING);
    assert!(FLAG_GRAYED == MF_GRAYED);
    assert!(FLAG_CHECKED == MF_CHECKED);
    assert!(FLAG_POPUP == MF_POPUP);
    assert!(FLAG_SEPARATOR == MF_SEPARATOR);
};

/// First Win32 `WM_COMMAND` id assigned to a menu item. Kept clear of standard dialog ids
/// (`1..=11`) and `WM_SYSCOMMAND`'s `0xF000..` range.
#[doc(hidden)] pub const COMMAND_BASE: u16 = 0x1000;
/// Last Win32 `WM_COMMAND` id assigned to a menu item (inclusive).
#[doc(hidden)] pub const COMMAND_MAX: u16 = 0xEFFF;
const COMMAND_SPAN: usize = (COMMAND_MAX - COMMAND_BASE) as usize + 1;

/// Escapes a title so Windows shows it literally: `&` would underline the next character as a
/// mnemonic and a tab would start the right-aligned shortcut column. Shared with `popup_menu::win32`.
#[doc(hidden)] pub fn escape_title(title: &str) -> String {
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
#[doc(hidden)] pub fn format_title_with_access_key(title: &str, access_key: Option<char>) -> String {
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
#[doc(hidden)] pub fn format_item_label_with_access_key(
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

/// Formats a menu item's title with an optional mnemonic `access_key` and right-aligned shortcut
/// column after a tab, preferring a non-empty display-only `shortcut_hint` over `equivalent`.
#[doc(hidden)] pub fn format_item_label_with_hint(
    title: &str,
    access_key: Option<char>,
    equivalent: Option<&Shortcut>,
    shortcut_hint: Option<&str>,
) -> String {
    if let Some(hint) = shortcut_hint.filter(|h| !h.is_empty()) {
        let mut out = format_title_with_access_key(title, access_key);
        out.push('\t');
        out.push_str(&escape_title(hint));
        return out;
    }
    format_item_label_with_access_key(title, access_key, equivalent)
}

/// Formats a menu item's title with its right-aligned shortcut hint after a tab, as Windows menus
/// draw it. Shared with `popup_menu::win32`.
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn format_item_label(title: &str, equivalent: Option<&Shortcut>) -> String {
    format_item_label_with_access_key(title, None, equivalent)
}

/// Win32 `AppendMenuW` flags for a leaf action item.
#[doc(hidden)] pub const fn action_flags(enabled: bool, checked: bool) -> u32 {
    FLAG_STRING
        | if enabled { 0 } else { FLAG_GRAYED }
        | if checked { FLAG_CHECKED } else { 0 }
}

/// Win32 `AppendMenuW` flags for a nested submenu item.
#[doc(hidden)] pub const fn submenu_flags(enabled: bool, checked: bool) -> u32 {
    FLAG_STRING
        | FLAG_POPUP
        | if enabled { 0 } else { FLAG_GRAYED }
        | if checked { FLAG_CHECKED } else { 0 }
}

/// Win32 `AppendMenuW` flags for a top-level menu bar popup.
#[doc(hidden)] pub const fn top_menu_flags() -> u32 {
    FLAG_STRING | FLAG_POPUP
}

/// Extracts our menu command id from `WM_COMMAND`'s `wparam` and `lparam`, returning `None` for
/// child-control notifications (`lparam != 0`), non-menu notify codes (`HIWORD(wparam) != 0`), or
/// ids outside `COMMAND_BASE..=COMMAND_MAX`.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub const fn menu_command_id(wparam: usize, lparam: isize) -> Option<u16> {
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
#[doc(hidden)] pub struct CommandEntry {
    #[doc(hidden)] pub id: String,
    #[doc(hidden)] pub enabled: bool,
}

/// Maps 16-bit Win32 `WM_COMMAND` ids (`COMMAND_BASE..=COMMAND_MAX`) back to Rune menu item ids.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct CommandTable {
    start: u16,
    #[doc(hidden)] pub entries: Vec<CommandEntry>,
}

impl CommandTable {
    /// Creates an empty table whose first allocated id sits at `start` slots past `COMMAND_BASE`
    /// (wrapped within `COMMAND_BASE..=COMMAND_MAX`), so successive menu bars receive disjoint
    /// command ids while an earlier menu's `WM_COMMAND` may still be in flight.
    #[doc(hidden)] pub fn with_start(start: u16) -> Self {
        Self {
            start: (usize::from(start) % COMMAND_SPAN) as u16,
            entries: Vec::new(),
        }
    }

    /// Slot offset immediately after this table's last allocated id, wrapped into the id span.
    #[doc(hidden)] pub fn next_start(&self) -> u16 {
        ((usize::from(self.start) + self.entries.len()) % COMMAND_SPAN) as u16
    }

    /// Whether `id` is present and enabled in this table.
    #[doc(hidden)] pub fn has_enabled(&self, id: &str) -> bool {
        self.entries.iter().any(|entry| entry.enabled && entry.id == id)
    }

    /// Allocates the next Win32 command id for `id`, or `None` once the full
    /// `COMMAND_BASE..=COMMAND_MAX` range is exhausted.
    #[doc(hidden)] pub fn alloc(&mut self, id: String, enabled: bool) -> Option<u16> {
        if self.entries.len() >= COMMAND_SPAN {
            return None;
        }
        let slot = (usize::from(self.start) + self.entries.len()) % COMMAND_SPAN;
        let cmd_id = COMMAND_BASE + slot as u16;
        self.entries.push(CommandEntry { id, enabled });
        Some(cmd_id)
    }

    /// Resolves a `WM_COMMAND` id to an enabled item's id, refusing disabled or out-of-range ids.
    #[doc(hidden)] pub fn lookup(&self, command_id: u16) -> Option<&str> {
        if !(COMMAND_BASE..=COMMAND_MAX).contains(&command_id) {
            return None;
        }
        let slot = usize::from(command_id - COMMAND_BASE);
        let index = (slot + COMMAND_SPAN - usize::from(self.start)) % COMMAND_SPAN;
        let entry = self.entries.get(index)?;
        entry.enabled.then_some(entry.id.as_str())
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn len(&self) -> usize {
        self.entries.len()
    }
}

/// One planned entry inside a Win32 popup menu.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum EntryPlan {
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
#[doc(hidden)] pub struct TopMenuPlan {
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    pub name: String,
    pub title: String,
    pub entries: Vec<EntryPlan>,
}

/// Complete Win32 menu bar plan derived from a validated `Description` snapshot.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct BarPlan {
    pub tops: Vec<TopMenuPlan>,
    pub commands: CommandTable,
    pub accelerators: Vec<AcceleratorEntry>,
}

#[doc(hidden)] pub fn plan_entries(
    entries: &[&Description],
    ancestors_enabled: bool,
    commands: &mut CommandTable,
    accelerators: &mut Vec<AcceleratorEntry>,
) -> Vec<EntryPlan> {
    // Depth 1: root (0) -> top-level menu (1) -> children (2..=MAX_SUBMENU_DEPTH).
    plan_entries_depth(entries, ancestors_enabled, 1, commands, accelerators)
}

fn plan_entries_depth(
    entries: &[&Description],
    ancestors_enabled: bool,
    depth: usize,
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
                    label: append_badge_label(
                        format_item_label_with_hint(&d.meta.title, d.meta.access_key, d.meta.equivalent.as_ref(), d.meta.shortcut_hint.as_deref()),
                        d.meta.badge.as_deref(),
                    ),
                    flags: action_flags(effective_enabled, d.meta.checked),
                });
            }
            EntryKind::Submenu(children) => {
                let effective_enabled = ancestors_enabled && d.meta.enabled;
                let planned_children = if depth < super::MAX_SUBMENU_DEPTH {
                    let child_refs: Vec<&Description> = children.iter().collect();
                    plan_entries_depth(&child_refs, effective_enabled, depth + 1, commands, accelerators)
                } else {
                    Vec::new()
                };
                out.push(EntryPlan::Submenu {
                    label: append_badge_label(
                        format_title_with_access_key(&d.meta.title, d.meta.access_key),
                        d.meta.badge.as_deref(),
                    ),
                    flags: submenu_flags(effective_enabled, d.meta.checked),
                    children: planned_children,
                });
            }
        }
    }
    out
}

fn append_badge_label(mut label: String, badge: Option<&str>) -> String {
    if let Some(badge) = badge.filter(|b| !b.is_empty()) {
        let suffix = format!(" ({})", escape_title(badge));
        let at = label.find('\t').unwrap_or(label.len());
        label.insert_str(at, &suffix);
    }
    label
}

/// Plans a Win32 menu bar from `descriptions`, turning each distinct `Location::Named` group into
/// a top-level menu titled with `label_menu(name)`. When `app_menu_title` is `Some` (non-empty),
/// `Location::App` items are placed in slot 0 ahead of `File` under that title; otherwise
/// `Location::App` is omitted. `Location::Dock` items are always omitted.
#[inline]
#[doc(hidden)] pub fn plan_menu_bar(
    descriptions: &[Description],
    app_menu_title: Option<&str>,
    label_menu: impl Fn(&str) -> String,
) -> BarPlan {
    plan_menu_bar_dyn(descriptions, app_menu_title, &label_menu)
}

/// Like [`plan_menu_bar`], starting command-id allocation at `start_offset` slots past
/// `COMMAND_BASE` (wrapping within `COMMAND_BASE..=COMMAND_MAX`).
#[inline]
#[doc(hidden)] pub fn plan_menu_bar_from(
    descriptions: &[Description],
    app_menu_title: Option<&str>,
    start_offset: u16,
    label_menu: impl Fn(&str) -> String,
) -> BarPlan {
    plan_menu_bar_from_dyn(descriptions, app_menu_title, start_offset, &label_menu)
}

/// Non-generic body of [`plan_menu_bar`], compiled once for every `label_menu` closure.
#[doc(hidden)] pub fn plan_menu_bar_dyn(
    descriptions: &[Description],
    app_menu_title: Option<&str>,
    label_menu: &dyn Fn(&str) -> String,
) -> BarPlan {
    plan_menu_bar_from_dyn(descriptions, app_menu_title, 0, label_menu)
}

fn plan_menu_bar_from_dyn(
    descriptions: &[Description],
    app_menu_title: Option<&str>,
    start_offset: u16,
    label_menu: &dyn Fn(&str) -> String,
) -> BarPlan {
    let groups = group_named_menus(descriptions, app_menu_title);
    let mut commands = CommandTable::with_start(start_offset);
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

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
#[doc(hidden)] pub mod imp;

#[cfg(target_os = "windows")]
#[doc(hidden)] pub use imp::{ModalTurnsGuard, Native, OwnedMenu, wide};
