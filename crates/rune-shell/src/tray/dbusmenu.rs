//! Pure `com.canonical.dbusmenu` v3 tree model, label escaping, shortcut serialization, and
//! stable per-parent ID assignment for the Linux StatusNotifierItem backend (`sni.rs`).
//!
//! Kept free of D-Bus handles so layout, nesting depth bounds, disabled-submenu propagation, and
//! shortcut formatting compile and run under unit tests on every platform.

use rune_core::fx::{FxHashMap, FxHashSet};

use super::{MAX_SUBMENU_DEPTH, ResolvedTrayItem, TrayItem};
use crate::{PhysicalKeyCode, Shortcut};

#[doc(hidden)] pub const DBUSMENU_ROOT: i32 = 0;

/// Escapes a tray menu label so `com.canonical.dbusmenu` shows it literally: a single `_` marks
/// a keyboard mnemonic and is stripped by tray hosts unless doubled.
#[doc(hidden)] pub fn dbusmenu_label(label: &str) -> String {
    let mut out = String::with_capacity(label.len());
    for c in label.chars() {
        match c {
            '_' => out.push_str("__"),
            '\0' => {}
            _ => out.push(c),
        }
    }
    out
}

/// Formats `shortcut` as a `com.canonical.dbusmenu` v3 `shortcut` property value (`aas`): one
/// keystroke array listing standard modifier tokens (`"Control"`, `"Alt"`, `"Shift"`, `"Super"`)
/// followed by the X11 keysym name (for example `[["Control", "q"]]`).
#[doc(hidden)] pub fn dbusmenu_shortcut(shortcut: &Shortcut) -> Vec<Vec<String>> {
    let mods = shortcut.modifiers();
    let mut chord = Vec::with_capacity(5);
    if mods.ctrl {
        chord.push("Control".to_owned());
    }
    if mods.alt {
        chord.push("Alt".to_owned());
    }
    if mods.shift {
        chord.push("Shift".to_owned());
    }
    if mods.logo {
        chord.push("Super".to_owned());
    }
    chord.push(dbusmenu_keysym(shortcut));
    vec![chord]
}

#[doc(hidden)] pub fn dbusmenu_keysym(shortcut: &Shortcut) -> String {
    use PhysicalKeyCode::*;
    let static_name = match shortcut.physical_key() {
        KeyA => "a",
        KeyB => "b",
        KeyC => "c",
        KeyD => "d",
        KeyE => "e",
        KeyF => "f",
        KeyG => "g",
        KeyH => "h",
        KeyI => "i",
        KeyJ => "j",
        KeyK => "k",
        KeyL => "l",
        KeyM => "m",
        KeyN => "n",
        KeyO => "o",
        KeyP => "p",
        KeyQ => "q",
        KeyR => "r",
        KeyS => "s",
        KeyT => "t",
        KeyU => "u",
        KeyV => "v",
        KeyW => "w",
        KeyX => "x",
        KeyY => "y",
        KeyZ => "z",
        Digit0 => "0",
        Digit1 => "1",
        Digit2 => "2",
        Digit3 => "3",
        Digit4 => "4",
        Digit5 => "5",
        Digit6 => "6",
        Digit7 => "7",
        Digit8 => "8",
        Digit9 => "9",
        Escape => "Escape",
        Enter => "Return",
        Space => "space",
        Tab => "Tab",
        Backspace => "BackSpace",
        Delete => "Delete",
        Insert => "Insert",
        Home => "Home",
        End => "End",
        PageUp => "Prior",
        PageDown => "Next",
        ArrowLeft => "Left",
        ArrowRight => "Right",
        ArrowUp => "Up",
        ArrowDown => "Down",
        PrintScreen => "Print",
        Minus => "minus",
        Equal => "equal",
        Comma => "comma",
        Period => "period",
        Slash => "slash",
        Semicolon => "semicolon",
        Quote => "apostrophe",
        BracketLeft => "bracketleft",
        BracketRight => "bracketright",
        Backslash => "backslash",
        Backquote => "grave",
        key if (F1..=F24).contains(&key) => {
            return format!("F{}", (key as u32) - (F1 as u32) + 1);
        }
        _ => {
            // Lower an ASCII keycap in place; only a non-ASCII one needs `str::to_lowercase`'s copy.
            let mut cap = shortcut.menu_keycaps().pop().unwrap_or_default();
            if !cap.is_ascii() {
                return cap.to_lowercase();
            }
            cap.make_ascii_lowercase();
            return cap;
        }
    };
    static_name.to_owned()
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum DbusMenuValue {
    StaticStr(&'static str),
    Str(String),
    Bool(bool),
    Int(i32),
    Shortcut(Vec<Vec<String>>),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[doc(hidden)] pub enum DbusMenuKey {
    Action { parent: i32, id: String, occurrence: usize },
    Check { parent: i32, id: String, occurrence: usize },
    Submenu { parent: i32, label: String, occurrence: usize },
    Separator { parent: i32, occurrence: usize },
}

#[derive(Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum DbusMenuNode {
    Action {
        id: String,
        label: String,
        enabled: bool,
        shortcut: Option<Shortcut>,
    },
    Check {
        id: String,
        label: String,
        enabled: bool,
        checked: bool,
        shortcut: Option<Shortcut>,
    },
    Submenu {
        label: String,
        enabled: bool,
    },
    Separator,
}

#[derive(Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct DbusMenuEntry {
    #[doc(hidden)] pub id: i32,
    #[doc(hidden)] pub key: DbusMenuKey,
    #[doc(hidden)] pub node: DbusMenuNode,
    #[doc(hidden)] pub children: Vec<i32>,
}

/// Assigns `com.canonical.dbusmenu` item ids that stay stable for items kept across updates and
/// never reuse an id for another item, parent, or kind (KDE Plasma's `libdbusmenu-qt` keeps an
/// existing id's separator/action/submenu type across `LayoutUpdated`).
#[doc(hidden)] pub struct DbusMenu {
    #[doc(hidden)] pub entries: Vec<DbusMenuEntry>,
    #[doc(hidden)] pub index_by_id: FxHashMap<i32, usize>,
    #[doc(hidden)] pub root_children: Vec<i32>,
    #[doc(hidden)] pub next_id: i32,
    #[doc(hidden)] pub revision: u32,
}

impl DbusMenu {
    #[doc(hidden)] pub fn new(items: Vec<TrayItem>) -> Self {
        let mut menu = Self {
            entries: Vec::new(),
            index_by_id: FxHashMap::default(),
            root_children: Vec::new(),
            next_id: 1,
            revision: 1,
        };
        menu.assign(&items);
        menu
    }

    /// Replaces the menu items and advances `revision` only when the resolved menu tree or item
    /// properties changed. Returns `true` when `revision` advanced and callers should emit
    /// `com.canonical.dbusmenu.LayoutUpdated`.
    #[doc(hidden)] pub fn update(&mut self, items: Vec<TrayItem>) -> bool {
        if !self.assign(&items) {
            return false;
        }
        self.revision = self.revision.wrapping_add(1);
        if self.revision == 0 {
            self.revision = 1;
        }
        true
    }

    #[doc(hidden)] pub fn revision(&self) -> u32 {
        self.revision
    }

    #[doc(hidden)] pub fn is_empty(&self) -> bool {
        self.root_children.is_empty()
    }

    /// Pre-order iterator over every assigned item id (root children and submenu descendants).
    #[doc(hidden)] pub fn ids(&self) -> impl Iterator<Item = i32> + '_ {
        self.entries.iter().map(|entry| entry.id)
    }

    /// Direct child ids of `parent_id` (`DBUSMENU_ROOT` for top-level entries, or a submenu id).
    #[doc(hidden)] pub fn children_of(&self, parent_id: i32) -> &[i32] {
        if parent_id == DBUSMENU_ROOT {
            return &self.root_children;
        }
        self.entry(parent_id).map_or(&[], |entry| entry.children.as_slice())
    }

    /// Returns the app-defined action id when `id` names an effectively enabled `Action` or
    /// `Check` (both the item itself and every enclosing submenu are enabled).
    #[doc(hidden)] pub fn action_id(&self, id: i32) -> Option<&str> {
        if id <= DBUSMENU_ROOT {
            return None;
        }
        match &self.entry(id)?.node {
            DbusMenuNode::Action { id, enabled: true, .. }
            | DbusMenuNode::Check { id, enabled: true, .. } => Some(id.as_str()),
            _ => None,
        }
    }

    #[doc(hidden)] pub fn properties(&self, id: i32) -> Vec<(&'static str, DbusMenuValue)> {
        if id == DBUSMENU_ROOT {
            return vec![("children-display", DbusMenuValue::StaticStr("submenu"))];
        }
        if id < DBUSMENU_ROOT {
            return Vec::new();
        }
        match self.entry(id).map(|entry| &entry.node) {
            Some(DbusMenuNode::Action { label, enabled, shortcut, .. }) => {
                let mut props = vec![
                    ("type", DbusMenuValue::StaticStr("standard")),
                    ("label", DbusMenuValue::Str(dbusmenu_label(label))),
                    ("enabled", DbusMenuValue::Bool(*enabled)),
                ];
                if let Some(shortcut) = shortcut {
                    props.push(("shortcut", DbusMenuValue::Shortcut(dbusmenu_shortcut(shortcut))));
                }
                props
            }
            Some(DbusMenuNode::Check { label, enabled, checked, shortcut, .. }) => {
                let mut props = vec![
                    ("type", DbusMenuValue::StaticStr("standard")),
                    ("label", DbusMenuValue::Str(dbusmenu_label(label))),
                    ("enabled", DbusMenuValue::Bool(*enabled)),
                    ("toggle-type", DbusMenuValue::StaticStr("checkmark")),
                    ("toggle-state", DbusMenuValue::Int(if *checked { 1 } else { 0 })),
                ];
                if let Some(shortcut) = shortcut {
                    props.push(("shortcut", DbusMenuValue::Shortcut(dbusmenu_shortcut(shortcut))));
                }
                props
            }
            Some(DbusMenuNode::Submenu { label, enabled }) => vec![
                ("type", DbusMenuValue::StaticStr("standard")),
                ("label", DbusMenuValue::Str(dbusmenu_label(label))),
                ("enabled", DbusMenuValue::Bool(*enabled)),
                ("children-display", DbusMenuValue::StaticStr("submenu")),
            ],
            Some(DbusMenuNode::Separator) => {
                vec![("type", DbusMenuValue::StaticStr("separator"))]
            }
            None => Vec::new(),
        }
    }

    #[doc(hidden)] pub fn entry(&self, id: i32) -> Option<&DbusMenuEntry> {
        let &idx = self.index_by_id.get(&id)?;
        self.entries.get(idx)
    }

    #[doc(hidden)] pub fn assign(&mut self, items: &[TrayItem]) -> bool {
        // Keys and ids are app-defined menu items and ids this menu assigned (trusted internal
        // keys), so the maps hash with Fx and are presized; none is iterated, so order is moot.
        let old = self.entries.len();
        let mut previous: FxHashMap<DbusMenuKey, i32> =
            FxHashMap::with_capacity_and_hasher(old, Default::default());
        let mut reserved: FxHashSet<i32> =
            FxHashSet::with_capacity_and_hasher(old, Default::default());
        for entry in &self.entries {
            previous.insert(entry.key.clone(), entry.id);
            reserved.insert(entry.id);
        }
        let mut entries = Vec::with_capacity(items.len());
        let mut index_by_id = FxHashMap::with_capacity_and_hasher(items.len(), Default::default());
        let root_children = self.assign_level(
            DBUSMENU_ROOT,
            items,
            0,
            true,
            &mut previous,
            &mut reserved,
            &mut entries,
            &mut index_by_id,
        );
        if self.entries == entries && self.root_children == root_children {
            return false;
        }
        self.entries = entries;
        self.index_by_id = index_by_id;
        self.root_children = root_children;
        true
    }

    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn assign_level(
        &mut self,
        parent: i32,
        items: &[TrayItem],
        depth: usize,
        ancestors_enabled: bool,
        previous: &mut FxHashMap<DbusMenuKey, i32>,
        reserved: &mut FxHashSet<i32>,
        entries: &mut Vec<DbusMenuEntry>,
        index_by_id: &mut FxHashMap<i32, usize>,
    ) -> Vec<i32> {
        let mut action_counts: FxHashMap<&str, usize> = FxHashMap::default();
        let mut check_counts: FxHashMap<&str, usize> = FxHashMap::default();
        let mut submenu_counts: FxHashMap<&str, usize> = FxHashMap::default();
        let mut separators = 0usize;
        let mut sibling_ids = Vec::with_capacity(items.len());

        for item in items {
            let resolved = item.resolve();
            let (key, node, child_items, child_enabled) = match resolved {
                ResolvedTrayItem::Action { id, label, enabled, shortcut } => {
                    let count = action_counts.entry(id).or_insert(0);
                    let key = DbusMenuKey::Action { parent, id: id.to_owned(), occurrence: *count };
                    *count += 1;
                    let node = DbusMenuNode::Action {
                        id: id.to_owned(),
                        label: label.to_owned(),
                        enabled: ancestors_enabled && enabled,
                        shortcut: shortcut.cloned(),
                    };
                    (key, node, None, false)
                }
                ResolvedTrayItem::Check { id, label, enabled, checked, shortcut } => {
                    let count = check_counts.entry(id).or_insert(0);
                    let key = DbusMenuKey::Check { parent, id: id.to_owned(), occurrence: *count };
                    *count += 1;
                    let node = DbusMenuNode::Check {
                        id: id.to_owned(),
                        label: label.to_owned(),
                        enabled: ancestors_enabled && enabled,
                        checked,
                        shortcut: shortcut.cloned(),
                    };
                    (key, node, None, false)
                }
                ResolvedTrayItem::Submenu { label, enabled, items: children } => {
                    let count = submenu_counts.entry(label).or_insert(0);
                    let key =
                        DbusMenuKey::Submenu { parent, label: label.to_owned(), occurrence: *count };
                    *count += 1;
                    let effective = ancestors_enabled && enabled;
                    let node = DbusMenuNode::Submenu { label: label.to_owned(), enabled: effective };
                    let next = (depth < MAX_SUBMENU_DEPTH).then_some(children);
                    (key, node, next, effective)
                }
                ResolvedTrayItem::Separator => {
                    let key = DbusMenuKey::Separator { parent, occurrence: separators };
                    separators += 1;
                    (key, DbusMenuNode::Separator, None, false)
                }
            };
            let id = match previous.remove(&key) {
                Some(existing) => existing,
                None => self.alloc_id(reserved),
            };
            let entry_idx = entries.len();
            entries.push(DbusMenuEntry { id, key, node, children: Vec::new() });
            index_by_id.insert(id, entry_idx);
            sibling_ids.push(id);

            if let Some(children) = child_items {
                let child_ids = self.assign_level(
                    id,
                    children,
                    depth + 1,
                    child_enabled,
                    previous,
                    reserved,
                    entries,
                    index_by_id,
                );
                entries[entry_idx].children = child_ids;
            }
        }

        sibling_ids
    }

    #[doc(hidden)] pub fn alloc_id(&mut self, reserved: &mut FxHashSet<i32>) -> i32 {
        loop {
            let id = self.next_id;
            self.next_id = if id == i32::MAX { 1 } else { id + 1 };
            if reserved.insert(id) {
                return id;
            }
        }
    }
}
