//! Shared desktop menu bar planning and keyboard-accelerator matching reused by the Windows
//! (`win32`) and Linux (`linux`) menu bar backends.
//!
//! Pure Rust with no platform handles so grouping, `MenuItem::after` ordering, mnemonic matching,
//! and accelerator matching compile and test on every platform.

use super::{Description, EntryKind, Location};
use crate::{Key, KeyEvent, Mods, PhysicalKeyCode, Shortcut};

/// An enabled menu item's keyboard accelerator, active while the native menu bar is attached or
/// exported.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct AcceleratorEntry {
    pub shortcut: Shortcut,
    pub id: String,
    pub keys_first: bool,
}

/// Case-insensitive comparison of two Unicode scalar values for menu access keys.
#[doc(hidden)] pub fn chars_match_ci(a: char, b: char) -> bool {
    if a.is_ascii() && b.is_ascii() {
        a.eq_ignore_ascii_case(&b)
    } else {
        a.to_lowercase().eq(b.to_lowercase())
    }
}

/// Standard desktop menu bar ordering: File, Edit, custom app menus (in first-seen order),
/// Window, Help.
#[doc(hidden)] pub fn top_rank(name: &str) -> u8 {
    match name {
        "File" => 1,
        "Edit" => 2,
        "Window" => 4,
        "Help" => 5,
        _ => 3,
    }
}

/// Groups descriptions into top-level menus ranked by [`top_rank`], omitting `Location::Dock`
/// entries.
///
/// When `app_menu_title` is `Some` (non-empty after trimming), `Location::App` entries are
/// collected into slot 0 (ahead of `File` = rank 1) under that title; otherwise `Location::App`
/// entries are omitted to preserve default non-macOS menu bar ordering.
#[doc(hidden)] pub fn group_named_menus<'a>(
    descriptions: &'a [Description],
    app_menu_title: Option<&'a str>,
) -> Vec<(&'a str, Vec<&'a Description>)> {
    let app_title = super::normalize_app_menu_title(app_menu_title);
    let mut app_items: Vec<&'a Description> = Vec::new();
    let mut groups: Vec<(&'a str, Vec<&'a Description>)> = Vec::new();
    for d in descriptions {
        match &d.meta.location {
            Location::App => {
                if app_title.is_some() {
                    app_items.push(d);
                }
            }
            Location::Named(name) => {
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
            Location::Dock => {}
            _ => {}
        }
    }
    if let Some(title) = app_title
        && !app_items.is_empty()
    {
        if let Some(idx) = groups.iter().position(|(n, _)| *n == title) {
            let (_, mut named_items) = groups.remove(idx);
            app_items.append(&mut named_items);
        }
        groups.insert(0, (title, app_items));
    }
    groups
}

/// Orders entries within a single menu according to `MenuItem::after`, matching macOS's
/// `anchor_index` semantics: items naming the same anchor chain in the order given, and an anchor
/// not present in this menu appends at the end.
#[doc(hidden)] pub fn order_entries<'a>(entries: &'a [&'a Description]) -> Vec<&'a Description> {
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

/// Whether a key press matches a menu item's `shortcut`. Letter shortcuts follow the logical
/// character when mapped (matching `menu_keycaps` on alternate layouts like Dvorak). Digit
/// shortcuts also check the logical character first, and when a non-Shift modifier is held
/// without `AltGr` they fall back to the physical US digit row (`Digit0`–`Digit9`) unless
/// `logical` resolved to another ASCII digit or Windows `AltGr` (`Ctrl+Alt`) text.
/// Non-alphanumeric keys (F-keys, arrows, punctuation) and unmapped chords fall back to physical
/// key + modifiers.
#[doc(hidden)] pub fn matches_accelerator(
    shortcut: &Shortcut,
    physical: Option<PhysicalKeyCode>,
    logical: Option<&KeyEvent>,
    mods: Mods,
    alt_graph: bool,
) -> bool {
    if let Some(ev) = logical && shortcut.matches_key(ev) {
        return true;
    }
    if let Some(c) = crate::shortcuts::us_char(shortcut.physical_key()) {
        if c.is_ascii_digit() && alt_graph {
            return false;
        }
        if let Some(ev) = logical {
            if c.is_ascii_alphabetic() {
                return false;
            }
            if c.is_ascii_digit() {
                let logical_is_digit = match &ev.key {
                    Key::Command(ch) => ch.is_ascii_digit(),
                    Key::Text(t) => t.len() == 1 && t.as_bytes()[0].is_ascii_digit(),
                    _ => false,
                };
                let win_altgr_text = mods.ctrl && mods.alt && matches!(ev.key, Key::Text(_));
                let has_non_shift_mod = mods.ctrl || mods.alt || mods.logo || mods.cmd;
                if logical_is_digit || win_altgr_text || !has_non_shift_mod {
                    return false;
                }
            }
        }
    }
    physical.is_some_and(|code| Shortcut::from_physical_key(code, mods).ok().as_ref() == Some(shortcut))
}

/// Returns the first enabled accelerator matching the key press: `(item_id, keys_first)`.
#[doc(hidden)] pub fn find_accelerator<'a>(
    accelerators: &'a [AcceleratorEntry],
    physical: Option<PhysicalKeyCode>,
    logical: Option<&KeyEvent>,
    mods: Mods,
    alt_graph: bool,
) -> Option<(&'a str, bool)> {
    accelerators
        .iter()
        .find(|entry| matches_accelerator(&entry.shortcut, physical, logical, mods, alt_graph))
        .map(|entry| (entry.id.as_str(), entry.keys_first))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MenuItem;

    fn split_items(items: Vec<MenuItem<()>>) -> Vec<Description> {
        let mut actions = Vec::new();
        items.into_iter().map(|i| i.split(&mut actions)).collect()
    }

    #[test]
    fn group_named_menus_places_app_items_at_slot_zero_only_when_titled() {
        let descriptions = split_items(vec![
            MenuItem::new("Docs", |_, _| {}).id("help-docs").menu("Help"),
            MenuItem::new("Undo", |_, _| {}).id("edit-undo").menu("Edit"),
            MenuItem::new("Dock Action", |_, _| {}).id("dock").dock(),
            MenuItem::about("About App", |_, _| {}).id("about"),
            MenuItem::new("Settings", |_, _| {}).id("settings"),
            MenuItem::new("Open", |_, _| {}).id("file-open").menu("File"),
            MenuItem::new("Zoom", |_, _| {}).id("win-zoom").menu("Window"),
            MenuItem::new("Sidebar", |_, _| {}).id("view-sidebar").menu("View"),
        ]);

        // Default `None` and blank titles omit `Location::App` and preserve standard desktop order.
        for title in [None, Some(""), Some("   \t\n ")] {
            let groups = group_named_menus(&descriptions, title);
            let names: Vec<&str> = groups.iter().map(|(name, _)| *name).collect();
            assert_eq!(names, ["File", "Edit", "View", "Window", "Help"]);
        }

        // Non-empty `app_menu_title` collects `Location::App` into slot 0 ahead of File/Edit.
        for title in [Some("App"), Some("  App  ")] {
            let groups = group_named_menus(&descriptions, title);
            let names: Vec<&str> = groups.iter().map(|(name, _)| *name).collect();
            assert_eq!(names, ["App", "File", "Edit", "View", "Window", "Help"]);
            let app_ids: Vec<&str> = groups[0].1.iter().map(|d| d.meta.id.as_str()).collect();
            assert_eq!(app_ids, ["about", "settings"]);
        }
    }

    #[test]
    fn group_named_menus_omits_empty_app_slot_and_merges_matching_named_menu() {
        let no_app = split_items(vec![
            MenuItem::new("Undo", |_, _| {}).id("undo").menu("Edit"),
            MenuItem::new("Open", |_, _| {}).id("open").menu("File"),
        ]);
        let groups = group_named_menus(&no_app, Some("App"));
        let names: Vec<&str> = groups.iter().map(|(name, _)| *name).collect();
        assert_eq!(names, ["File", "Edit"], "no empty slot-0 menu without Location::App items");

        let colliding = split_items(vec![
            MenuItem::new("Extra", |_, _| {}).id("extra").menu("App"),
            MenuItem::new("Open", |_, _| {}).id("open").menu("File"),
            MenuItem::about("About App", |_, _| {}).id("about"),
        ]);
        let groups = group_named_menus(&colliding, Some("App"));
        let names: Vec<&str> = groups.iter().map(|(name, _)| *name).collect();
        assert_eq!(names, ["App", "File"]);
        let app_ids: Vec<&str> = groups[0].1.iter().map(|d| d.meta.id.as_str()).collect();
        assert_eq!(app_ids, ["about", "extra"]);
    }

    #[test]
    fn matches_accelerator_falls_back_to_physical_digit_row_without_breaking_letters_or_altgr() {
        use crate::KeyPlatform;

        let sc = |spec: &str| Shortcut::parse_on(spec, KeyPlatform::Windows).unwrap();
        let ctrl = Mods { ctrl: true, cmd: !cfg!(any(target_os = "macos", target_os = "ios")), ..Mods::default() };
        let ctrl_alt = Mods { alt: true, ..ctrl };
        let ctrl_shift = Mods { shift: true, ..ctrl };

        // AZERTY Digit1 ('&') matches Ctrl+1 via physical fallback.
        let azerty_1 = KeyEvent { key: Key::Command('&'), mods: ctrl };
        assert!(matches_accelerator(&sc("ctrl+1"), Some(PhysicalKeyCode::Digit1), Some(&azerty_1), ctrl, false));
        assert!(!matches_accelerator(&sc("ctrl+2"), Some(PhysicalKeyCode::Digit1), Some(&azerty_1), ctrl, false));

        // AZERTY Digit6 ('-') matches Ctrl+6 via physical fallback. `Shortcut::matches_key` is
        // letter-and-digit-only, so punctuation `Ctrl+-` matches only physical `Minus`.
        let azerty_6 = KeyEvent { key: Key::Command('-'), mods: ctrl };
        assert!(matches_accelerator(&sc("ctrl+6"), Some(PhysicalKeyCode::Digit6), Some(&azerty_6), ctrl, false));
        assert!(!matches_accelerator(&sc("ctrl+-"), Some(PhysicalKeyCode::Digit6), Some(&azerty_6), ctrl, false));
        assert!(matches_accelerator(&sc("ctrl+-"), Some(PhysicalKeyCode::Minus), Some(&azerty_6), ctrl, false));

        // Dvorak KeyB typing 'x' must NOT match Ctrl+B.
        let dvorak_x = KeyEvent { key: Key::Command('x'), mods: ctrl };
        assert!(!matches_accelerator(&sc("ctrl+b"), Some(PhysicalKeyCode::KeyB), Some(&dvorak_x), ctrl, false));

        // Relocated digit (Digit1 typing '7') matches Ctrl+7, not Ctrl+1.
        for key in [Key::Command('7'), Key::Text("7".into())] {
            let reloc = KeyEvent { key, mods: ctrl };
            assert!(!matches_accelerator(&sc("ctrl+1"), Some(PhysicalKeyCode::Digit1), Some(&reloc), ctrl, false));
            assert!(matches_accelerator(&sc("ctrl+7"), Some(PhysicalKeyCode::Digit1), Some(&reloc), ctrl, false));
        }

        // Windows AltGr (Ctrl+Alt) text on Digit4 ('{') must NOT match Ctrl+Alt+4 or Ctrl+4.
        let altgr_4 = KeyEvent { key: Key::Text("{".into()), mods: ctrl_alt };
        assert!(!matches_accelerator(&sc("ctrl+alt+4"), Some(PhysicalKeyCode::Digit4), Some(&altgr_4), ctrl_alt, false));
        assert!(!matches_accelerator(&sc("ctrl+4"), Some(PhysicalKeyCode::Digit4), Some(&altgr_4), ctrl_alt, false));

        // Linux AltGr (ISO_Level3_Shift / Mod5): Ctrl+AltGr+Digit4 produces Key::Command('{') with
        // ctrl=true, alt=false, alt_graph=true and must NOT match Ctrl+4; plain Ctrl+Digit4 and
        // intentional Ctrl+Alt+Digit1 (alt_graph=false) still match.
        let linux_altgr_4 = KeyEvent { key: Key::Command('{'), mods: ctrl };
        assert!(!matches_accelerator(&sc("ctrl+4"), Some(PhysicalKeyCode::Digit4), Some(&linux_altgr_4), ctrl, true));
        assert!(!matches_accelerator(&sc("ctrl+4"), Some(PhysicalKeyCode::Digit4), None, ctrl, true));
        let azerty_4 = KeyEvent { key: Key::Command('\''), mods: ctrl };
        assert!(matches_accelerator(&sc("ctrl+4"), Some(PhysicalKeyCode::Digit4), Some(&azerty_4), ctrl, false));
        let ctrl_alt_1 = KeyEvent { key: Key::Command('&'), mods: ctrl_alt };
        assert!(matches_accelerator(&sc("ctrl+alt+1"), Some(PhysicalKeyCode::Digit1), Some(&ctrl_alt_1), ctrl_alt, false));

        // Extra Shift and bare/unmodified digit punctuation do not spuriously fall back.
        let shift_1 = KeyEvent { key: Key::Command('1'), mods: ctrl_shift };
        assert!(!matches_accelerator(&sc("ctrl+1"), Some(PhysicalKeyCode::Digit1), Some(&shift_1), ctrl_shift, false));
        assert!(matches_accelerator(&sc("ctrl+shift+1"), Some(PhysicalKeyCode::Digit1), Some(&shift_1), ctrl_shift, false));
        let bare_quote = KeyEvent { key: Key::Text("'".into()), mods: Mods::default() };
        assert!(!matches_accelerator(&sc("4"), Some(PhysicalKeyCode::Digit4), Some(&bare_quote), Mods::default(), false));
    }
}
