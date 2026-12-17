//! Pure cross-platform `com.canonical.dbusmenu` v3 tree model, 3-way structural/property differ,
//! and lock-free action dispatch helper for Linux global menu bars.

use std::sync::{Arc, Mutex};

use rune_core::fx::{FxHashMap, FxHashSet};

use super::{LinuxBarPlan, LinuxEntry, MAX_SUBMENU_DEPTH};
use crate::Shortcut;

#[doc(hidden)] pub const DBUSMENU_ROOT: i32 = 0;

#[doc(hidden)] pub type MenuSink = Arc<dyn Fn(&str) + Send + Sync>;

/// Typed value serialized into `com.canonical.dbusmenu` `a{sv}` property maps.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum DbusMenuValue {
    StaticStr(&'static str),
    Str(String),
    Bool(bool),
    Int(i32),
    Shortcut(Vec<Vec<String>>),
}

/// Property-only diff payload for `com.canonical.dbusmenu.ItemsPropertiesUpdated`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct PropUpdates {
    pub updated: Vec<(i32, Vec<(&'static str, DbusMenuValue)>)>,
    pub removed: Vec<(i32, Vec<&'static str>)>,
}

/// 3-way outcome of updating [`DbusMenu`] from a new [`LinuxBarPlan`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum DbusMenuUpdate {
    /// Identical tree and properties: emit no D-Bus signal and keep `revision`.
    Unchanged,
    /// Identical structure and IDs, property values changed: emit `ItemsPropertiesUpdated` and
    /// keep `revision`.
    PropertiesChanged(PropUpdates),
    /// Tree structure changed: `revision` incremented (wrapping, skipping 0); emit
    /// `LayoutUpdated(revision, parent)`.
    LayoutUpdated { revision: u32, parent: i32 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum NodeKind {
    Action,
    Check,
    Submenu,
    Separator,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct NodeKey {
    parent: i32,
    kind: NodeKind,
    name: String,
    occurrence: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum DbusMenuNode {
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
struct DbusMenuEntry {
    id: i32,
    key: NodeKey,
    node: DbusMenuNode,
    children: Vec<i32>,
}

fn node_properties(node: &DbusMenuNode) -> Vec<(&'static str, DbusMenuValue)> {
    match node {
        DbusMenuNode::Action { label, enabled, shortcut, .. } => {
            let mut props = vec![
                ("type", DbusMenuValue::StaticStr("standard")),
                ("label", DbusMenuValue::Str(label.clone())),
                ("enabled", DbusMenuValue::Bool(*enabled)),
            ];
            if let Some(shortcut) = shortcut {
                props.push((
                    "shortcut",
                    DbusMenuValue::Shortcut(crate::tray::dbusmenu_shortcut(shortcut)),
                ));
            }
            props
        }
        DbusMenuNode::Check { label, enabled, checked, shortcut, .. } => {
            let mut props = vec![
                ("type", DbusMenuValue::StaticStr("standard")),
                ("label", DbusMenuValue::Str(label.clone())),
                ("enabled", DbusMenuValue::Bool(*enabled)),
                ("toggle-type", DbusMenuValue::StaticStr("checkmark")),
                ("toggle-state", DbusMenuValue::Int(if *checked { 1 } else { 0 })),
            ];
            if let Some(shortcut) = shortcut {
                props.push((
                    "shortcut",
                    DbusMenuValue::Shortcut(crate::tray::dbusmenu_shortcut(shortcut)),
                ));
            }
            props
        }
        DbusMenuNode::Submenu { label, enabled } => vec![
            ("type", DbusMenuValue::StaticStr("standard")),
            ("label", DbusMenuValue::Str(label.clone())),
            ("enabled", DbusMenuValue::Bool(*enabled)),
            ("children-display", DbusMenuValue::StaticStr("submenu")),
        ],
        DbusMenuNode::Separator => vec![("type", DbusMenuValue::StaticStr("separator"))],
    }
}

fn diff_node_properties(
    old: &DbusMenuNode,
    new: &DbusMenuNode,
) -> (Vec<(&'static str, DbusMenuValue)>, Vec<&'static str>) {
    let old_props = node_properties(old);
    let new_props = node_properties(new);
    let mut updated = Vec::new();
    let mut removed = Vec::new();
    for (k, _) in &old_props {
        if !new_props.iter().any(|(nk, _)| nk == k) {
            removed.push(*k);
        }
    }
    for (k, new_val) in new_props {
        let same = old_props
            .iter()
            .find(|(ok, _)| *ok == k)
            .is_some_and(|(_, ov)| *ov == new_val);
        if !same {
            updated.push((k, new_val));
        }
    }
    (updated, removed)
}

/// Stable-ID `com.canonical.dbusmenu` v3 tree model for one window's menu bar.
#[doc(hidden)] pub struct DbusMenu {
    entries: Vec<DbusMenuEntry>,
    index_by_id: FxHashMap<i32, usize>,
    root_children: Vec<i32>,
    next_id: i32,
    revision: u32,
}

impl DbusMenu {
    #[doc(hidden)] pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            index_by_id: FxHashMap::default(),
            root_children: Vec::new(),
            next_id: 1,
            revision: 1,
        }
    }

    #[doc(hidden)] pub fn revision(&self) -> u32 {
        self.revision
    }

    #[doc(hidden)] pub fn contains_id(&self, id: i32) -> bool {
        id == DBUSMENU_ROOT || self.index_by_id.contains_key(&id)
    }

    /// Pre-order iterator over every non-root node ID.
    #[doc(hidden)] pub fn ids(&self) -> impl Iterator<Item = i32> + '_ {
        self.entries.iter().map(|e| e.id)
    }

    /// Direct child IDs of `parent_id` (`DBUSMENU_ROOT` for top-level menus, or a submenu ID).
    #[doc(hidden)] pub fn children_of(&self, parent_id: i32) -> &[i32] {
        if parent_id == DBUSMENU_ROOT {
            return &self.root_children;
        }
        self.entry(parent_id).map_or(&[], |e| e.children.as_slice())
    }

    /// Returns the logical Rune item ID when `id` refers to an effectively enabled leaf action or
    /// check item.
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

    /// Returns `id`'s dbusmenu properties, filtered to `property_names` when non-empty.
    #[doc(hidden)] pub fn properties(
        &self,
        id: i32,
        property_names: &[String],
    ) -> Vec<(&'static str, DbusMenuValue)> {
        let mut props = if id == DBUSMENU_ROOT {
            vec![("children-display", DbusMenuValue::StaticStr("submenu"))]
        } else if id < DBUSMENU_ROOT {
            Vec::new()
        } else {
            self.entry(id)
                .map(|e| node_properties(&e.node))
                .unwrap_or_default()
        };
        if !property_names.is_empty() {
            props.retain(|(k, _)| property_names.iter().any(|want| want == k));
        }
        props
    }

    /// Replaces the tree from `plan`, returning whether nothing changed, only properties changed
    /// (preserving `revision`), or layout structure changed (advancing `revision`, skipping 0).
    #[doc(hidden)] pub fn update(&mut self, plan: &LinuxBarPlan) -> DbusMenuUpdate {
        let old_len = self.entries.len();
        let mut previous: FxHashMap<NodeKey, i32> =
            FxHashMap::with_capacity_and_hasher(old_len, Default::default());
        let mut reserved: FxHashSet<i32> =
            FxHashSet::with_capacity_and_hasher(old_len, Default::default());
        for entry in &self.entries {
            previous.insert(entry.key.clone(), entry.id);
            reserved.insert(entry.id);
        }

        let mut entries = Vec::with_capacity(plan.tops.len() * 4);
        let mut index_by_id =
            FxHashMap::with_capacity_and_hasher(plan.tops.len() * 4, Default::default());
        let mut top_counts: FxHashMap<&str, usize> = FxHashMap::default();
        let mut root_children = Vec::with_capacity(plan.tops.len());

        for top in &plan.tops {
            let count = top_counts.entry(top.name.as_str()).or_insert(0);
            let key = NodeKey {
                parent: DBUSMENU_ROOT,
                kind: NodeKind::Submenu,
                name: top.name.clone(),
                occurrence: *count,
            };
            *count += 1;
            let id = match previous.remove(&key) {
                Some(existing) => existing,
                None => self.alloc_id(&mut reserved),
            };
            let entry_idx = entries.len();
            entries.push(DbusMenuEntry {
                id,
                key,
                node: DbusMenuNode::Submenu { label: top.label.clone(), enabled: true },
                children: Vec::new(),
            });
            index_by_id.insert(id, entry_idx);
            root_children.push(id);

            let child_ids = self.assign_entries(
                id,
                &top.entries,
                1,
                true,
                &mut previous,
                &mut reserved,
                &mut entries,
                &mut index_by_id,
            );
            entries[entry_idx].children = child_ids;
        }

        let same_structure = self.root_children == root_children
            && self.entries.len() == entries.len()
            && self.entries.iter().zip(entries.iter()).all(|(old, new)| {
                old.id == new.id && old.key == new.key && old.children == new.children
            });

        if same_structure {
            let mut updated = Vec::new();
            let mut removed = Vec::new();
            for (old, new) in self.entries.iter().zip(entries.iter()) {
                if old.node != new.node {
                    let (node_upd, node_rem) = diff_node_properties(&old.node, &new.node);
                    if !node_upd.is_empty() {
                        updated.push((new.id, node_upd));
                    }
                    if !node_rem.is_empty() {
                        removed.push((new.id, node_rem));
                    }
                }
            }
            if updated.is_empty() && removed.is_empty() {
                return DbusMenuUpdate::Unchanged;
            }
            self.entries = entries;
            self.index_by_id = index_by_id;
            self.root_children = root_children;
            return DbusMenuUpdate::PropertiesChanged(PropUpdates { updated, removed });
        }

        self.entries = entries;
        self.index_by_id = index_by_id;
        self.root_children = root_children;
        self.revision = self.revision.wrapping_add(1);
        if self.revision == 0 {
            self.revision = 1;
        }
        DbusMenuUpdate::LayoutUpdated { revision: self.revision, parent: DBUSMENU_ROOT }
    }

    #[allow(clippy::too_many_arguments)]
    fn assign_entries(
        &mut self,
        parent: i32,
        items: &[LinuxEntry],
        depth: usize,
        ancestors_enabled: bool,
        previous: &mut FxHashMap<NodeKey, i32>,
        reserved: &mut FxHashSet<i32>,
        entries: &mut Vec<DbusMenuEntry>,
        index_by_id: &mut FxHashMap<i32, usize>,
    ) -> Vec<i32> {
        let mut counts: FxHashMap<(NodeKind, &str), usize> = FxHashMap::default();
        let mut sibling_ids = Vec::with_capacity(items.len());

        for item in items {
            let (key, node, children, child_enabled) = match item {
                LinuxEntry::Action { id, label, enabled, checkable, checked, shortcut } => {
                    let kind = if *checkable { NodeKind::Check } else { NodeKind::Action };
                    let count = counts.entry((kind, id.as_str())).or_insert(0);
                    let key = NodeKey { parent, kind, name: id.clone(), occurrence: *count };
                    *count += 1;
                    let eff = ancestors_enabled && *enabled;
                    let node = if *checkable {
                        DbusMenuNode::Check {
                            id: id.clone(),
                            label: label.clone(),
                            enabled: eff,
                            checked: *checked,
                            shortcut: shortcut.clone(),
                        }
                    } else {
                        DbusMenuNode::Action {
                            id: id.clone(),
                            label: label.clone(),
                            enabled: eff,
                            shortcut: shortcut.clone(),
                        }
                    };
                    (key, node, None, false)
                }
                LinuxEntry::Submenu { id, label, enabled, children } => {
                    let count = counts.entry((NodeKind::Submenu, id.as_str())).or_insert(0);
                    let key = NodeKey {
                        parent,
                        kind: NodeKind::Submenu,
                        name: id.clone(),
                        occurrence: *count,
                    };
                    *count += 1;
                    let eff = ancestors_enabled && *enabled;
                    let node = DbusMenuNode::Submenu { label: label.clone(), enabled: eff };
                    let next = (depth < MAX_SUBMENU_DEPTH).then_some(children.as_slice());
                    (key, node, next, eff)
                }
                LinuxEntry::Separator => {
                    let count = counts.entry((NodeKind::Separator, "")).or_insert(0);
                    let key = NodeKey {
                        parent,
                        kind: NodeKind::Separator,
                        name: String::new(),
                        occurrence: *count,
                    };
                    *count += 1;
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

            if let Some(children) = children {
                let child_ids = self.assign_entries(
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

    fn entry(&self, id: i32) -> Option<&DbusMenuEntry> {
        let &idx = self.index_by_id.get(&id)?;
        self.entries.get(idx)
    }

    fn alloc_id(&mut self, reserved: &mut FxHashSet<i32>) -> i32 {
        loop {
            let id = self.next_id;
            self.next_id = if id == i32::MAX { 1 } else { id + 1 };
            if reserved.insert(id) {
                return id;
            }
        }
    }
}

/// Per-window shared model combining the [`DbusMenu`] tree with the current [`MenuSink`].
#[doc(hidden)] pub struct WindowMenuModel {
    menu: DbusMenu,
    sink: Option<MenuSink>,
}

impl WindowMenuModel {
    #[doc(hidden)] pub fn new() -> Self {
        Self { menu: DbusMenu::new(), sink: None }
    }

    /// Replaces the menu tree from `plan` and **unconditionally** overwrites `sink`, even when
    /// [`DbusMenuUpdate::Unchanged`] is returned, because `MenuGuard::drain` binds a fresh
    /// `HubCore` `Attempt` revision into every `make_sink()` closure.
    #[doc(hidden)] pub fn apply(&mut self, plan: &LinuxBarPlan, sink: MenuSink) -> DbusMenuUpdate {
        self.sink = Some(sink);
        self.menu.update(plan)
    }

    /// Clears the active sink on detach/drop so late D-Bus `Event` calls become no-ops.
    #[doc(hidden)] pub fn clear_sink(&mut self) {
        self.sink = None;
    }

    #[doc(hidden)] pub fn menu(&self) -> &DbusMenu {
        &self.menu
    }

    /// Resolves a `"clicked"` event into a cloned `(action_id, sink)` so callers can drop the
    /// mutex before invoking `sink`.
    #[doc(hidden)] pub fn resolve_click(&self, id: i32, event_id: &str) -> Option<(String, MenuSink)> {
        if event_id != "clicked" || id <= DBUSMENU_ROOT {
            return None;
        }
        let action_id = self.menu.action_id(id)?;
        let sink = self.sink.clone()?;
        Some((action_id.to_owned(), sink))
    }

    #[doc(hidden)] pub fn about_to_show(&self, _id: i32) -> bool {
        false
    }

    /// Returns `(updates_needed, id_errors)` per `com.canonical.dbusmenu` v3 `AboutToShowGroup`.
    #[doc(hidden)] pub fn about_to_show_group(&self, ids: &[i32]) -> (Vec<i32>, Vec<i32>) {
        let errors = ids
            .iter()
            .copied()
            .filter(|&id| !self.menu.contains_id(id))
            .collect();
        (Vec::new(), errors)
    }
}

/// Invokes a menu action sink outside any lock, catching panics so a panicking callback never
/// unwinds across the D-Bus worker thread or event loop.
#[doc(hidden)] pub fn invoke_sink(action_id: &str, sink: &MenuSink) -> bool {
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| sink(action_id))).is_err() {
        eprintln!("rune: native menu callback panicked");
        false
    } else {
        true
    }
}

/// Handles one `com.canonical.dbusmenu.Event`, cloning `(action_id, sink)` under `model`'s lock
/// and invoking `sink` outside the lock inside `catch_unwind`.
#[doc(hidden)] pub fn dispatch_event(model: &Mutex<WindowMenuModel>, id: i32, event_id: &str) {
    let resolved = crate::sync::lock_unpoisoned(model).resolve_click(id, event_id);
    if let Some((action_id, sink)) = resolved {
        invoke_sink(&action_id, &sink);
    }
}

/// Handles `com.canonical.dbusmenu.EventGroup`, returning unknown IDs in `idErrors` and invoking
/// every enabled `"clicked"` action outside `model`'s lock inside `catch_unwind`.
#[doc(hidden)] pub fn dispatch_event_group(
    model: &Mutex<WindowMenuModel>,
    events: &[(i32, &str)],
) -> Vec<i32> {
    let mut id_errors = Vec::new();
    for &(id, event_id) in events {
        let resolved = {
            let guard = crate::sync::lock_unpoisoned(model);
            if !guard.menu().contains_id(id) {
                id_errors.push(id);
                None
            } else {
                guard.resolve_click(id, event_id)
            }
        };
        if let Some((action_id, sink)) = resolved {
            invoke_sink(&action_id, &sink);
        }
    }
    id_errors
}
