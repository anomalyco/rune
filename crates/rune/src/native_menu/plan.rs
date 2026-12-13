//! Shared desktop menu bar planning and keyboard-accelerator matching reused by the Windows
//! (`win32`) and Linux (`linux`) menu bar backends.
//!
//! Pure Rust with no platform handles so grouping, `MenuItem::after` ordering, mnemonic matching,
//! and accelerator matching compile and test on every platform.

use super::{Description, EntryKind, Location};
use crate::{KeyEvent, Mods, PhysicalKeyCode, Shortcut};

/// An enabled menu item's keyboard accelerator, active while the native menu bar is attached or
/// exported.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct AcceleratorEntry {
    pub shortcut: Shortcut,
    pub id: String,
    pub keys_first: bool,
}

/// Case-insensitive comparison of two Unicode scalar values for menu access keys.
pub(super) fn chars_match_ci(a: char, b: char) -> bool {
    if a.is_ascii() && b.is_ascii() {
        a.eq_ignore_ascii_case(&b)
    } else {
        a.to_lowercase().eq(b.to_lowercase())
    }
}

/// Standard desktop menu bar ordering: File, Edit, custom app menus (in first-seen order),
/// Window, Help.
pub(super) fn top_rank(name: &str) -> u8 {
    match name {
        "File" => 1,
        "Edit" => 2,
        "Window" => 4,
        "Help" => 5,
        _ => 3,
    }
}

/// Groups `Location::Named` descriptions into top-level menus ranked by [`top_rank`], omitting
/// macOS-only `Location::App` and `Location::Dock` entries.
pub(super) fn group_named_menus<'a>(
    descriptions: &'a [Description],
) -> Vec<(&'a str, Vec<&'a Description>)> {
    let mut groups: Vec<(&'a str, Vec<&'a Description>)> = Vec::new();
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
    groups
}

/// Orders entries within a single menu according to `MenuItem::after`, matching macOS's
/// `anchor_index` semantics: items naming the same anchor chain in the order given, and an anchor
/// not present in this menu appends at the end.
pub(super) fn order_entries<'a>(entries: &'a [&'a Description]) -> Vec<&'a Description> {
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