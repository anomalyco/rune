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

#[cfg(target_os = "windows")]
use std::cell::RefCell;
#[cfg(target_os = "windows")]
use std::rc::Rc;
#[cfg(target_os = "windows")]
use std::sync::atomic::{AtomicUsize, Ordering};
#[cfg(target_os = "windows")]
use std::sync::Arc;

use super::{Description, EntryKind, Location};
use crate::{KeyEvent, Mods, PhysicalKeyCode, Shortcut};

#[cfg(target_os = "windows")]
use super::MenuError;

#[cfg(target_os = "windows")]
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
#[cfg(target_os = "windows")]
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
#[cfg(target_os = "windows")]
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateMenu, CreatePopupMenu, DestroyMenu, DrawMenuBar, GetClientRect, GetMenu,
    GetWindowRect, HMENU, IsWindow, IsZoomed, MF_CHECKED, MF_GRAYED, MF_POPUP, MF_SEPARATOR,
    MF_STRING, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOZORDER, SetMenu, SetWindowPos,
    WM_COMMAND, WM_ENTERMENULOOP, WM_EXITMENULOOP, WM_NCDESTROY,
};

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

#[cfg(target_os = "windows")]
type Sink = Arc<dyn Fn(&str) + Send + Sync>;

/// Unique subclass ids for attached Win32 menu bars (`RUNM` prefix).
#[cfg(target_os = "windows")]
static NEXT_SUBCLASS: AtomicUsize = AtomicUsize::new(0x5255_4E4D);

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
mod imp {
    use super::*;

    /// An owned Win32 `HMENU`, destroyed with all of its submenus when dropped.
    pub(crate) struct OwnedMenu(pub(crate) HMENU);

    impl Drop for OwnedMenu {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: a menu created by this thread and not attached to a live window.
                unsafe { DestroyMenu(self.0) };
            }
        }
    }

    pub(crate) fn wide(s: &str) -> Vec<u16> {
        let mut out = Vec::with_capacity(s.len() + 1);
        if s.is_ascii() {
            out.extend(s.bytes().map(u16::from));
        } else {
            out.extend(s.encode_utf16());
        }
        out.push(0);
        out
    }

    /// Builds a Win32 menu bar (`CreateMenu`) and its pop-ups from `plan`. Returns `Ok(None)`
    /// when `plan.tops` is empty so no empty bar is attached to the window.
    pub(super) unsafe fn build_bar(plan: &BarPlan) -> Result<Option<OwnedMenu>, MenuError> {
        if plan.tops.is_empty() {
            return Ok(None);
        }
        // SAFETY: Win32 menu creation on the UI thread; every submenu handed to `AppendMenuW`
        // becomes owned by `bar` and is forgotten only after `AppendMenuW` succeeds.
        unsafe {
            let bar = OwnedMenu(CreateMenu());
            if bar.0.is_null() {
                return Err(MenuError::Backend("CreateMenu failed".into()));
            }
            for top in &plan.tops {
                let popup = build_popup(&top.entries)?;
                if AppendMenuW(bar.0, top_menu_flags(), popup.0 as usize, wide(&top.title).as_ptr()) == 0 {
                    return Err(MenuError::Backend("AppendMenuW failed for top-level menu".into()));
                }
                std::mem::forget(popup);
            }
            Ok(Some(bar))
        }
    }

    unsafe fn build_popup(entries: &[EntryPlan]) -> Result<OwnedMenu, MenuError> {
        // SAFETY: Win32 popup creation on the UI thread; NUL-terminated UTF-16 labels are copied
        // by `AppendMenuW`. Nested submenus transfer ownership to `popup` on success.
        unsafe {
            let popup = OwnedMenu(CreatePopupMenu());
            if popup.0.is_null() {
                return Err(MenuError::Backend("CreatePopupMenu failed".into()));
            }
            for entry in entries {
                match entry {
                    EntryPlan::Action { command_id, label, flags } => {
                        if AppendMenuW(popup.0, *flags, usize::from(*command_id), wide(label).as_ptr()) == 0 {
                            return Err(MenuError::Backend("AppendMenuW failed for menu item".into()));
                        }
                    }
                    EntryPlan::Separator => {
                        if AppendMenuW(popup.0, MF_SEPARATOR, 0, std::ptr::null()) == 0 {
                            return Err(MenuError::Backend("AppendMenuW failed for separator".into()));
                        }
                    }
                    EntryPlan::Submenu { label, flags, children } => {
                        let child = build_popup(children)?;
                        if AppendMenuW(popup.0, *flags, child.0 as usize, wide(label).as_ptr()) == 0 {
                            return Err(MenuError::Backend("AppendMenuW failed for submenu".into()));
                        }
                        std::mem::forget(child);
                    }
                }
            }
            Ok(popup)
        }
    }

    fn client_height(hwnd: HWND) -> i32 {
        let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        // SAFETY: queries a live window's client rect on this thread.
        unsafe { GetClientRect(hwnd, &mut r) };
        r.bottom - r.top
    }

    /// Preserves a restored window's client height when attaching or removing its menu bar,
    /// mirroring `CustomFrame::install`.
    fn preserve_client_height(hwnd: HWND, before_height: i32) {
        let delta = before_height - client_height(hwnd);
        if delta == 0 {
            return;
        }
        // SAFETY: live window owned by this thread; only adjusts restored outer height.
        unsafe {
            if IsZoomed(hwnd) != 0 {
                return;
            }
            let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
            if GetWindowRect(hwnd, &mut r) != 0 {
                SetWindowPos(
                    hwnd,
                    std::ptr::null_mut(),
                    0,
                    0,
                    r.right - r.left,
                    (r.bottom - r.top + delta).max(1),
                    SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
                );
            }
        }
    }

    struct BarState {
        hwnd: HWND,
        subclass_id: usize,
        attached: HMENU,
        commands: CommandTable,
        accelerators: Vec<AcceleratorEntry>,
        sink: Option<Sink>,
        modal_turns: Option<crate::popup_menu::Turns>,
        destroyed: bool,
    }

    /// Per-window Win32 menu bar controller attached to one standard OS-decorated `HWND`.
    pub(crate) struct Native {
        state: Rc<RefCell<BarState>>,
    }

    impl Native {
        pub(crate) fn new(hwnd: HWND) -> Result<Self, MenuError> {
            let subclass_id = NEXT_SUBCLASS.fetch_add(1, Ordering::Relaxed);
            let state = Rc::new(RefCell::new(BarState {
                hwnd,
                subclass_id,
                attached: std::ptr::null_mut(),
                commands: CommandTable::default(),
                accelerators: Vec::new(),
                sink: None,
                modal_turns: None,
                destroyed: false,
            }));
            let raw = Rc::into_raw(state.clone());
            // SAFETY: `raw` stays alive until either `Drop` or `WM_NCDESTROY` removes the subclass.
            if unsafe { SetWindowSubclass(hwnd, Some(procedure), subclass_id, raw as usize) } == 0 {
                // SAFETY: subclass registration failed, so reclaim the reference immediately.
                drop(unsafe { Rc::from_raw(raw) });
                return Err(MenuError::Backend("SetWindowSubclass failed".into()));
            }
            Ok(Self { state })
        }

        pub(in crate::native_menu) fn set(&mut self, descriptions: &[Description], sink: Sink) -> Result<(), MenuError> {
            let (hwnd, destroyed) = {
                let s = self.state.borrow();
                (s.hwnd, s.destroyed)
            };
            // SAFETY: validates `hwnd` on the UI thread before calling Win32 menu APIs.
            if destroyed || unsafe { IsWindow(hwnd) == 0 } {
                return Ok(());
            }
            let plan = plan_menu_bar(descriptions, |name| crate::labels::label(crate::Label::Menu(name)));
            // SAFETY: builds the replacement menu bar before touching the existing one so failures
            // leave the previous bar intact.
            unsafe {
                let new_menu = build_bar(&plan)?;
                let new_raw = new_menu.as_ref().map_or(std::ptr::null_mut(), |m| m.0);
                let before_height = client_height(hwnd);
                let old_raw = self.state.borrow().attached;
                if old_raw.is_null() && new_raw.is_null() {
                    let mut s = self.state.borrow_mut();
                    s.commands = plan.commands;
                    s.accelerators = plan.accelerators;
                    s.sink = Some(sink);
                    return Ok(());
                }
                if SetMenu(hwnd, new_raw) == 0 {
                    return Err(MenuError::Backend("SetMenu failed".into()));
                }
                if let Some(menu) = new_menu {
                    std::mem::forget(menu);
                }
                {
                    let mut s = self.state.borrow_mut();
                    s.attached = new_raw;
                    s.commands = plan.commands;
                    s.accelerators = plan.accelerators;
                    s.sink = Some(sink);
                }
                DrawMenuBar(hwnd);
                if !old_raw.is_null() {
                    DestroyMenu(old_raw);
                }
                if old_raw.is_null() != new_raw.is_null() {
                    preserve_client_height(hwnd, before_height);
                }
            }
            Ok(())
        }

        /// Looks up a keyboard shortcut among the currently attached Win32 menu bar's enabled items.
        /// Returns `(run, keys_first)`.
        pub(crate) fn match_accelerator(
            &self,
            physical: Option<PhysicalKeyCode>,
            logical: Option<&KeyEvent>,
            mods: Mods,
        ) -> Option<(Arc<dyn Fn() + Send + Sync>, bool)> {
            let s = self.state.borrow();
            let (id, keys_first) = find_accelerator(&s.accelerators, physical, logical, mods)?;
            let sink = s.sink.clone()?;
            let id = id.to_owned();
            Some((Arc::new(move || sink(&id)), keys_first))
        }
    }

    impl Drop for Native {
        fn drop(&mut self) {
            let (hwnd, subclass_id, attached, destroyed) = {
                let mut s = self.state.borrow_mut();
                s.modal_turns = None;
                s.sink = None;
                let attached = std::mem::replace(&mut s.attached, std::ptr::null_mut());
                (s.hwnd, s.subclass_id, attached, s.destroyed)
            };
            // SAFETY: only touches `hwnd` if it has not already run `WM_NCDESTROY` and is live.
            unsafe {
                if !destroyed && IsWindow(hwnd) != 0 {
                    if RemoveWindowSubclass(hwnd, Some(procedure), subclass_id) != 0 {
                        // SAFETY: reclaims the `Rc` clone handed to `SetWindowSubclass`.
                        drop(Rc::from_raw(Rc::as_ptr(&self.state)));
                    }
                    if !attached.is_null() {
                        if GetMenu(hwnd) == attached {
                            let before_height = client_height(hwnd);
                            SetMenu(hwnd, std::ptr::null_mut());
                            DrawMenuBar(hwnd);
                            preserve_client_height(hwnd, before_height);
                        }
                        DestroyMenu(attached);
                    }
                }
            }
        }
    }

    unsafe extern "system" fn procedure(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        id: usize,
        data: usize,
    ) -> LRESULT {
        let ptr = data as *const RefCell<BarState>;
        if message == WM_NCDESTROY {
            // SAFETY: removes the subclass and reclaims its `Rc` clone; Windows destroys the
            // attached `HMENU` automatically during `DestroyWindow`, so we clear `attached`
            // without calling `DestroyMenu`.
            unsafe {
                if RemoveWindowSubclass(hwnd, Some(procedure), id) != 0 {
                    let state = Rc::from_raw(ptr);
                    let mut s = state.borrow_mut();
                    s.destroyed = true;
                    s.attached = std::ptr::null_mut();
                    s.modal_turns = None;
                    s.sink = None;
                }
                return DefSubclassProc(hwnd, message, wparam, lparam);
            }
        }
        // Hold an owned `Rc` across the call so re-entrant `set_menu` or window teardown cannot
        // free `BarState` while `procedure` is on the stack.
        // SAFETY: `ptr` is live while this subclass is installed.
        let state: Rc<RefCell<BarState>> = unsafe {
            Rc::increment_strong_count(ptr);
            Rc::from_raw(ptr)
        };
        match message {
            WM_COMMAND => {
                if let Some(cmd_id) = menu_command_id(wparam, lparam) {
                    let found = {
                        let s = state.borrow();
                        s.commands
                            .lookup(cmd_id)
                            .and_then(|item_id| s.sink.clone().map(|sink| (item_id.to_owned(), sink)))
                    };
                    if let Some((item_id, sink)) = found {
                        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| sink(&item_id))).is_err() {
                            eprintln!("rune: native menu callback panicked");
                        }
                        return 0;
                    }
                }
            }
            WM_ENTERMENULOOP if wparam == 0 => {
                let mut s = state.borrow_mut();
                if s.modal_turns.is_none() {
                    s.modal_turns = Some(crate::popup_menu::turns(hwnd));
                }
            }
            WM_EXITMENULOOP => {
                state.borrow_mut().modal_turns = None;
            }
            _ => {}
        }
        // SAFETY: chains every unhandled message to winit's window procedure.
        unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
    }
}

#[cfg(target_os = "windows")]
pub(crate) use imp::{Native, OwnedMenu, wide};

#[cfg(test)]
#[path = "win32_tests.rs"]
mod tests;
