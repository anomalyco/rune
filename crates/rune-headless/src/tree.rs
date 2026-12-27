//! Headless tree primitives: visible-row flattening with sibling `set_size` / `pos_in_set`,
//! expand/collapse/filter/selection/typeahead state ([`TreeState`]), roving keyboard navigation
//! (`ArrowRight` expand or move to first child, `ArrowLeft` collapse or move to parent,
//! `Home`/`End`/`PageUp`/`PageDown`), and WAI-ARIA `tree` / `treeitem` wiring.

mod aria;
mod builder;
mod edit;
mod nav;

pub use aria::{TreeItemAria, TreeItemAriaExt, aria_tree, aria_tree_item, aria_tree_item_extra};

#[cfg(test)]
#[path = "tree/tests.rs"]
mod builder_tests;

pub use builder::{
    DEFAULT_TREE_DROP_EDGE_FRACTION, Tree, TreeDropPosition, TreeDropTarget, TreeRowRender,
    TreeRowRenderState, TreeStateRef, TreeToggleHandler, can_drop_tree_node, resolve_tree_drop,
    resolve_tree_reparent, tree_item_key,
};
pub use nav::{TreeNavAction, TreeNodeState, VisibleTreeRow, decode_tree_key, flatten_visible};

use std::cell::{Ref, RefCell};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

use rune::{KeyEvent, Mods, Tx};

use crate::list_nav::{self, TypeAhead, page_size};

/// What a key did to a [`TreeState`] (or `rune_kit::TreeModel`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TreeKey {
    /// Not a tree key; propagate to enclosing handlers.
    Ignored,
    /// Moved the cursor, selection, or toggled a branch.
    Handled,
    /// `Enter` or `Space` on a leaf row: open this node ID.
    Open(String),
}

/// A visible row's state snapshot for rendering a tree item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TreeRow<'a> {
    pub id: &'a str,
    /// 0 at the top level (maps to 1-based ARIA `aria-level = depth + 1`).
    pub depth: u32,
    /// `Some(open)` for a branch (a node marked as a branch or with children; under a filter,
    /// one with shown children), `None` for a leaf.
    pub expanded: Option<bool>,
    pub selected: bool,
    /// The keyboard cursor is on this row.
    pub cursor: bool,
    /// A filter matched this row (`false` when no filter is active).
    pub matched: bool,
    multi: bool,
    editing: bool,
    disabled: bool,
    branch: bool,
}

impl<'a> TreeRow<'a> {
    /// Creates a row state snapshot for drawing a tree item outside a [`TreeState`].
    pub fn new(id: &'a str, depth: u32) -> TreeRow<'a> {
        TreeRow { id, depth, expanded: None, selected: false, cursor: false, matched: false, multi: false, editing: false, disabled: false, branch: false }
    }
    /// Sets the branch disclosure state (`Some(open)` for a branch, `None` for a leaf).
    pub fn expanded(mut self, open: Option<bool>) -> Self { self.expanded = open; self.branch = open.is_some(); self }
    /// Sets whether the row is selected.
    pub fn selected(mut self, on: bool) -> Self { self.selected = on; self }
    /// Sets whether this row belongs to a multi-select tree.
    pub fn multi(mut self, on: bool) -> Self { self.multi = on; self }
    /// Whether this row belongs to a multi-select tree (e.g. for drawing a separate cursor ring).
    pub const fn is_multi(&self) -> bool { self.multi }
    /// Sets whether this row is currently being renamed inline.
    pub fn editing(mut self, on: bool) -> Self { self.editing = on; self }
    /// Whether this row is currently being renamed inline.
    pub const fn is_editing(&self) -> bool { self.editing }
    /// Sets whether this row is disabled.
    pub fn disabled(mut self, on: bool) -> Self { self.disabled = on; self }
    /// Whether this row is disabled.
    pub const fn is_disabled(&self) -> bool { self.disabled }
    /// Whether the underlying node is a branch (even when a filter hides all of its children).
    #[doc(hidden)]
    pub const fn is_branch(&self) -> bool { self.branch || self.expanded.is_some() }
}

struct NodeMeta {
    id: Arc<str>,
    parent: Option<usize>,
    children: Vec<usize>,
    depth: u32,
    branch: bool,
    open: bool,
    selected_gen: u32,
    disabled: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Shown { Hidden, Path, Match }

struct Filter { shown: Vec<Shown>, closed: Vec<bool> }

struct Visible { rows: Vec<usize>, row_of: Vec<usize>, stack: Vec<usize>, version: u64, dirty: bool }

impl Visible {
    fn new() -> Self { Self { rows: Vec::new(), row_of: Vec::new(), stack: Vec::new(), version: 0, dirty: true } }
}

/// Data-agnostic tree topology, expand/collapse state, filter, multi-selection, type-ahead
/// buffer, and keyboard cursor shared by `rune_kit::TreeModel` and custom headless trees.
pub struct TreeState {
    nodes: Vec<NodeMeta>,
    index: HashMap<Arc<str>, usize>,
    roots: Vec<usize>,
    cursor: Option<usize>,
    anchor: Option<usize>,
    sel_gen: u32,
    multi: bool,
    filter: Option<Filter>,
    visible: RefCell<Visible>,
    type_ahead: TypeAhead,
    edit: Option<edit::TreeEdit>,
    key: String,
    viewport: f32,
    row_height: f32,
    rtl: bool,
}

impl Default for TreeState {
    fn default() -> Self { Self::new() }
}

impl TreeState {
    /// Creates an empty tree state keyed `"tree"`.
    pub fn new() -> Self { Self::with_capacity(0) }

    #[doc(hidden)]
    pub fn with_capacity(cap: usize) -> Self {
        Self {
            nodes: Vec::with_capacity(cap), index: HashMap::with_capacity(cap), roots: Vec::new(),
            cursor: None, anchor: None, sel_gen: 1, multi: false, filter: None,
            visible: RefCell::new(Visible::new()), type_ahead: TypeAhead::Idle, edit: None,
            key: "tree".into(), viewport: 0.0, row_height: 24.0, rtl: false,
        }
    }

    pub fn key_str(&self) -> &str { &self.key }
    pub fn set_key(&mut self, key: String) { self.key = key; }
    pub fn set_multi(&mut self, on: bool) { self.multi = on; }
    pub fn is_multi(&self) -> bool { self.multi }
    pub fn set_right_to_left(&mut self, rtl: bool) { self.rtl = rtl; }
    pub fn type_ahead_mut(&mut self) -> &mut TypeAhead { &mut self.type_ahead }
    pub fn len(&self) -> usize { self.nodes.len() }
    pub fn is_empty(&self) -> bool { self.nodes.is_empty() }
    pub fn contains(&self, id: &str) -> bool { self.index.contains_key(id) }
    pub fn index_of(&self, id: &str) -> Option<usize> { self.index.get(id).copied() }
    pub fn id_of(&self, index: usize) -> &str { &self.nodes[index].id }
    pub fn cursor_index(&self) -> Option<usize> { self.cursor }
    pub fn depth(&self, id: &str) -> Option<u32> { self.index.get(id).map(|&i| self.nodes[i].depth) }
    pub fn has_children(&self, id: &str) -> bool { self.index.get(id).is_some_and(|&i| !self.nodes[i].children.is_empty()) }
    pub fn is_branch(&self, id: &str) -> bool { self.index.get(id).is_some_and(|&i| self.nodes[i].branch || !self.nodes[i].children.is_empty()) }
    pub fn set_branch(&mut self, id: &str, branch: bool) { if let Some(&i) = self.index.get(id) { self.nodes[i].branch = branch; } }
    pub fn is_expanded(&self, id: &str) -> bool { self.index.get(id).is_some_and(|&i| self.open(i)) }
    pub fn is_selected(&self, id: &str) -> bool { self.index.get(id).is_some_and(|&i| self.nodes[i].selected_gen == self.sel_gen) }
    pub fn cursor(&self) -> Option<&str> { self.cursor.map(|c| self.id_of(c)) }
    pub fn clear_selection(&mut self) {
        if self.sel_gen == u32::MAX { self.nodes.iter_mut().for_each(|n| n.selected_gen = 0); self.sel_gen = 1; } else { self.sel_gen += 1; }
    }
    /// Marks `id` disabled or enabled, returning `true` when the node exists and changed.
    /// Disabling a selected node clears its selection.
    pub fn set_disabled(&mut self, id: &str, disabled: bool) -> bool {
        let Some(&i) = self.index.get(id) else { return false };
        if self.nodes[i].disabled == disabled { return false; }
        self.nodes[i].disabled = disabled;
        if disabled { self.nodes[i].selected_gen = 0; }
        true
    }

    /// Whether `id` is currently marked disabled.
    pub fn is_disabled(&self, id: &str) -> bool {
        self.index.get(id).is_some_and(|&i| self.nodes[i].disabled)
    }

    fn skip_disabled_row(&self, from: Option<usize>, target: usize) -> Option<usize> {
        let vis = self.rows();
        let len = vis.rows.len();
        if target >= len { return None; }
        if !self.nodes[vis.rows[target]].disabled { return Some(target); }
        let forward = if target == 0 {
            true
        } else if target + 1 == len {
            false
        } else {
            from.is_none_or(|at| target >= at)
        };
        if forward {
            (target + 1..len).find(|&r| !self.nodes[vis.rows[r]].disabled)
        } else {
            (0..target).rev().find(|&r| !self.nodes[vis.rows[r]].disabled)
        }
    }
    pub fn is_filtering(&self) -> bool { self.filter.is_some() }
    pub fn visible_len(&self) -> usize { self.rows().rows.len() }

    /// Process-unique identity of the cached visible row order.
    ///
    /// Stays unchanged across selection, cursor, and inline edit updates that leave the flattened
    /// rows intact, and changes whenever the visible list is rebuilt (including across `clear` and
    /// fresh `TreeState` replacements). Any future in-place node ID mutation must call `dirty()`.
    pub fn visible_version(&self) -> u64 { self.rows().version }

    /// Updates cached viewport height and row height used for `PageUp` / `PageDown`.
    pub fn update_viewport(&mut self, height: f32, row_height: f32, tx: &mut Tx) {
        if self.viewport == height && self.row_height == row_height {
            tx.live_only();
        }
        self.viewport = height;
        self.row_height = row_height;
    }

    fn dirty(&mut self) { self.visible.get_mut().dirty = true; }

    /// Inserts `id` under `parent` (`None` for top level). Returns `false` if `id` already exists
    /// or `parent` is missing.
    pub fn insert(&mut self, parent: Option<&str>, id: String, branch: bool) -> bool {
        let parent = match parent {
            Some(p) => match self.index.get(p) { Some(&p) => Some(p), None => return false },
            None => None,
        };
        self.insert_under_index(parent, &id, branch, 0).is_some()
    }

    #[doc(hidden)]
    pub fn insert_under_index(&mut self, parent: Option<usize>, id: &str, branch: bool, child_cap: usize) -> Option<usize> {
        let depth = match parent { Some(p) => self.nodes.get(p)?.depth + 1, None => 0 };
        let i = self.nodes.len();
        // One probe: a vacant slot both proves `id` is new and records its index.
        let Entry::Vacant(slot) = self.index.entry(Arc::from(id)) else {
            return None;
        };
        let id = Arc::clone(slot.key());
        slot.insert(i);
        match parent { Some(p) => self.nodes[p].children.push(i), None => self.roots.push(i) }
        self.nodes.push(NodeMeta { id, parent, children: Vec::with_capacity(child_cap), depth, branch, open: false, selected_gen: 0, disabled: false });
        if let Some(f) = &mut self.filter {
            f.shown.push(Shown::Hidden);
            f.closed.push(false);
        }
        self.dirty();
        Some(i)
    }

    /// Removes all nodes, selection, cursor, filter, and inline edit state while keeping key, multi, viewport metrics, and `rtl`.
    pub fn clear(&mut self) {
        *self = Self {
            key: std::mem::take(&mut self.key), multi: self.multi,
            viewport: self.viewport, row_height: self.row_height, rtl: self.rtl, ..Self::new()
        };
    }

    pub fn parent(&self, id: &str) -> Option<&str> {
        let p = self.nodes[*self.index.get(id)?].parent?;
        Some(&self.nodes[p].id)
    }

    /// Returns `true` when `candidate_id` is a strict descendant of `ancestor_id`.
    pub fn is_descendant(&self, ancestor_id: &str, candidate_id: &str) -> bool {
        let Some(&anc) = self.index.get(ancestor_id) else { return false };
        let mut cur = match self.index.get(candidate_id) {
            Some(&idx) => self.nodes[idx].parent,
            None => return false,
        };
        while let Some(p) = cur {
            if p == anc {
                return true;
            }
            cur = self.nodes[p].parent;
        }
        false
    }

    pub fn children(&self, id: Option<&str>) -> impl Iterator<Item = &str> {
        let list = match id {
            Some(id) => self.index.get(id).map_or(&[][..], |&i| &self.nodes[i].children[..]),
            None => &self.roots[..],
        };
        list.iter().map(|&c| self.id_of(c))
    }

    pub fn subtree_indices(&self, id: &str) -> impl Iterator<Item = usize> + '_ {
        let mut stack: Vec<usize> = self.index.get(id).copied().into_iter().collect();
        std::iter::from_fn(move || {
            let i = stack.pop()?;
            stack.extend(self.nodes[i].children.iter().rev());
            Some(i)
        })
    }

    pub fn sort_by(&mut self, cmp: &mut dyn FnMut(usize, usize) -> Ordering) {
        let mut scratch = Vec::new();
        for n in &mut self.nodes {
            sort_indices_stable(&mut n.children, &mut scratch, cmp);
        }
        sort_indices_stable(&mut self.roots, &mut scratch, cmp);
        self.dirty();
    }

    pub fn open(&self, i: usize) -> bool {
        match &self.filter { Some(f) => !f.closed[i], None => self.nodes[i].open }
    }

    fn set_open(&mut self, i: usize, open: bool) {
        let changed = self.open(i) != open;
        if changed {
            match &mut self.filter {
                Some(f) => f.closed[i] = !open,
                None => self.nodes[i].open = open,
            }
        }
        if !open {
            if let Some(c) = self.cursor && self.is_under(c, i) {
                if !self.multi && self.nodes[c].selected_gen == self.sel_gen { self.select_only(i); } else { self.cursor = Some(i); }
            }
            if let Some(a) = self.anchor && self.is_under(a, i) { self.anchor = Some(i); }
            if self.edit.as_ref().is_some_and(|e| self.index.get(e.id.as_str()).is_some_and(|&ei| self.is_under(ei, i))) {
                self.edit = None;
            }
        }
        if changed {
            self.dirty();
        }
    }

    fn is_under(&self, mut node: usize, ancestor: usize) -> bool {
        while let Some(p) = self.nodes[node].parent {
            if p == ancestor { return true; }
            node = p;
        }
        false
    }

    pub fn set_expanded(&mut self, id: &str, open: bool) { if let Some(&i) = self.index.get(id) { self.set_open(i, open); } }
    pub fn toggle(&mut self, id: &str) { if let Some(&i) = self.index.get(id) { self.set_open(i, !self.open(i)); } }
    pub fn expand_all(&mut self) {
        for i in 0..self.nodes.len() {
            if self.nodes[i].branch || !self.nodes[i].children.is_empty() { self.set_open(i, true); }
        }
    }
    fn root_of(&self, mut i: usize) -> usize {
        while let Some(p) = self.nodes[i].parent {
            i = p;
        }
        i
    }

    pub fn collapse_all(&mut self) {
        let mut changed = false;
        match &mut self.filter {
            Some(f) => {
                for closed in &mut f.closed {
                    if !*closed {
                        *closed = true;
                        changed = true;
                    }
                }
            }
            None => {
                for n in &mut self.nodes {
                    if n.open {
                        n.open = false;
                        changed = true;
                    }
                }
            }
        }
        if let Some(c) = self.cursor {
            let root = self.root_of(c);
            if root != c {
                if !self.multi && self.nodes[c].selected_gen == self.sel_gen {
                    self.select_only(root);
                } else {
                    self.cursor = Some(root);
                }
                changed = true;
            }
        }
        if let Some(a) = self.anchor {
            let root = self.root_of(a);
            if root != a {
                self.anchor = Some(root);
                changed = true;
            }
        }
        if self.edit.as_ref().is_some_and(|e| {
            self.index.get(e.id.as_str()).is_some_and(|&ei| self.nodes[ei].parent.is_some())
        }) {
            self.edit = None;
            changed = true;
        }
        if changed {
            self.dirty();
        }
    }
    pub fn expand_to(&mut self, id: &str) {
        let Some(&i) = self.index.get(id) else { return };
        let mut changed = false;
        match &mut self.filter {
            Some(f) => {
                if f.shown[i] == Shown::Hidden {
                    f.shown[i] = Shown::Match;
                    changed = true;
                }
                let mut p = self.nodes[i].parent;
                while let Some(j) = p {
                    if f.shown[j] == Shown::Hidden {
                        f.shown[j] = Shown::Path;
                        changed = true;
                    }
                    // Persist underlying expansion so `id` stays open after `clear_filter()`.
                    self.nodes[j].open = true;
                    if f.closed[j] {
                        f.closed[j] = false;
                        changed = true;
                    }
                    p = self.nodes[j].parent;
                }
            }
            None => {
                let mut p = self.nodes[i].parent;
                while let Some(j) = p {
                    if !self.nodes[j].open {
                        self.nodes[j].open = true;
                        changed = true;
                    }
                    p = self.nodes[j].parent;
                }
            }
        }
        if changed {
            self.dirty();
        }
    }

    pub fn selected(&self) -> impl Iterator<Item = &str> {
        let mut out = Vec::new();
        let mut stack: Vec<usize> = self.roots.iter().rev().copied().collect();
        while let Some(i) = stack.pop() {
            if self.nodes[i].selected_gen == self.sel_gen { out.push(self.id_of(i)); }
            stack.extend(self.nodes[i].children.iter().rev());
        }
        out.into_iter()
    }

    pub fn select(&mut self, id: &str) { if let Some(&i) = self.index.get(id) { self.select_only(i); } }

    fn select_only(&mut self, i: usize) {
        if self.nodes[i].disabled { return; }
        self.clear_selection();
        self.nodes[i].selected_gen = self.sel_gen;
        self.cursor = Some(i);
        self.anchor = Some(i);
    }

    pub fn set_selected(&mut self, id: &str, on: bool) {
        let Some(&i) = self.index.get(id) else { return };
        if on && self.nodes[i].disabled { return; }
        if !self.multi { self.clear_selection(); }
        self.nodes[i].selected_gen = if on { self.sel_gen } else { 0 };
        self.cursor = Some(i);
        self.anchor = Some(i);
    }

    pub fn select_range(&mut self, id: &str) {
        if let Some(&i) = self.index.get(id) { self.select_range_index(i); }
    }

    fn select_range_index(&mut self, i: usize) {
        if !self.multi { return self.select_only(i); }
        let anchor = self.anchor.unwrap_or(i);
        drop(self.rows());
        let (a, b) = { let vis = self.visible.get_mut(); (vis.row_of[anchor], vis.row_of[i]) };
        if a == usize::MAX || b == usize::MAX { return self.select_only(i); }
        self.clear_selection();
        let sel_gen = self.sel_gen;
        for &j in &self.visible.get_mut().rows[a.min(b)..=a.max(b)] {
            if !self.nodes[j].disabled { self.nodes[j].selected_gen = sel_gen; }
        }
        self.cursor = Some(i);
    }

    pub fn click(&mut self, id: &str, mods: Mods) -> bool {
        let Some(&i) = self.index.get(id) else { return false };
        if self.nodes[i].disabled { return false; }
        if self.multi && mods.shift { self.select_range_index(i); return false; }
        if self.multi && mods.cmd {
            self.nodes[i].selected_gen = if self.nodes[i].selected_gen == self.sel_gen { 0 } else { self.sel_gen };
            self.cursor = Some(i);
            self.anchor = Some(i);
            return false;
        }
        self.select_only(i);
        true
    }

    /// Applies a click on `id` with `mods` held and returns `(plain_click, toggled_expanded)`.
    /// `plain_click` is `true` for an unmodified click on an existing node (neither Shift-range nor
    /// Cmd-toggle in a multi-select tree); `toggled_expanded` is `Some(new_open)` when an
    /// `openable` branch toggled.
    pub fn click_row_outcome(&mut self, id: &str, openable: bool, mods: Mods) -> (bool, Option<bool>) {
        let plain = self.click(id, mods);
        let toggled = if openable && plain {
            self.toggle(id);
            Some(self.is_expanded(id))
        } else {
            None
        };
        (plain, toggled)
    }

    pub fn click_row(&mut self, id: &str, openable: bool, mods: Mods) -> Option<bool> {
        self.click_row_outcome(id, openable, mods).1
    }

    pub fn reveal(&mut self, id: &str, tx: &mut Tx) -> bool {
        if !self.contains(id) { return false; }
        self.expand_to(id);
        self.select(id);
        tx.scroll_into_view_in(self.key.clone(), id);
        true
    }

    pub fn filter(&mut self, keep: &dyn Fn(usize) -> bool) {
        let n = self.nodes.len();
        let mut shown = vec![Shown::Hidden; n];
        for i in 0..n {
            if keep(i) {
                shown[i] = Shown::Match;
                let mut p = self.nodes[i].parent;
                while let Some(j) = p {
                    if shown[j] != Shown::Hidden { break; }
                    shown[j] = Shown::Path;
                    p = self.nodes[j].parent;
                }
            }
        }
        self.filter = Some(Filter { shown, closed: vec![false; n] });
        self.dirty();
        let (hide_cursor, hide_anchor, hide_edit) = {
            let vis = self.rows();
            (
                self.cursor.is_some_and(|c| vis.row_of[c] == usize::MAX),
                self.anchor.is_some_and(|a| vis.row_of[a] == usize::MAX),
                self.edit.as_ref().is_some_and(|e| self.index.get(e.id.as_str()).is_none_or(|&i| vis.row_of[i] == usize::MAX)),
            )
        };
        if hide_cursor { self.cursor = None; }
        if hide_anchor { self.anchor = self.cursor; }
        if hide_edit { self.edit = None; }
    }

    pub fn clear_filter(&mut self) {
        if self.filter.take().is_some() {
            self.dirty();
            if self.edit.as_ref().is_some_and(|e| self.visible_row(&e.id).is_none()) {
                self.edit = None;
            }
        }
    }

    pub fn is_match(&self, id: &str) -> bool {
        self.index.get(id).is_some_and(|&i| self.filter.as_ref().is_none_or(|f| f.shown[i] == Shown::Match))
    }

    fn rows(&self) -> Ref<'_, Visible> {
        if self.visible.borrow().dirty {
            static NEXT_VISIBLE_VERSION: AtomicU64 = AtomicU64::new(1);
            let mut v = self.visible.borrow_mut();
            let Visible { rows, row_of, stack, version, dirty } = &mut *v;
            row_of.truncate(self.nodes.len());
            for &idx in rows.iter() {
                if let Some(slot) = row_of.get_mut(idx) { *slot = usize::MAX; }
            }
            rows.clear();
            row_of.resize(self.nodes.len(), usize::MAX);
            stack.clear();
            stack.extend(self.roots.iter().rev());
            while let Some(i) = stack.pop() {
                if !self.shown(i) { continue; }
                row_of[i] = rows.len();
                rows.push(i);
                if self.open(i) { stack.extend(self.nodes[i].children.iter().rev()); }
            }
            *version = NEXT_VISIBLE_VERSION.fetch_add(1, AtomicOrdering::Relaxed);
            *dirty = false;
        }
        self.visible.borrow()
    }

    fn shown(&self, i: usize) -> bool { self.filter.as_ref().is_none_or(|f| f.shown[i] != Shown::Hidden) }
    fn has_shown_child(&self, i: usize) -> bool { self.nodes[i].children.iter().any(|&c| self.shown(c)) }
    fn has_enabled_visible_descendant(&self, vis: &Visible, row: usize) -> bool {
        let depth = self.nodes[vis.rows[row]].depth;
        for &idx in &vis.rows[row + 1..] {
            if self.nodes[idx].depth <= depth { break; }
            if !self.nodes[idx].disabled { return true; }
        }
        false
    }
    fn enabled_ancestor_row(&self, vis: &Visible, mut i: usize) -> Option<usize> {
        while let Some(p) = self.nodes[i].parent {
            if !self.nodes[p].disabled {
                let pr = vis.row_of[p];
                if pr != usize::MAX { return Some(pr); }
            }
            i = p;
        }
        None
    }
    fn openable(&self, i: usize) -> bool {
        match &self.filter {
            Some(_) => self.has_shown_child(i),
            None => self.nodes[i].branch || !self.nodes[i].children.is_empty(),
        }
    }

    pub fn visible_id(&self, row: usize) -> Option<&str> { let i = *self.rows().rows.get(row)?; Some(&self.nodes[i].id) }
    pub fn visible_row(&self, id: &str) -> Option<usize> {
        let i = *self.index.get(id)?;
        Some(self.rows().row_of[i]).filter(|&r| r != usize::MAX)
    }

    /// Computes 1-based `(pos_in_set, set_size)` for visible row `row` among its visible siblings.
    pub fn sibling_position(&self, row: usize) -> Option<(usize, usize)> {
        let vis = self.rows();
        let node = *vis.rows.get(row)?;
        let siblings = match self.nodes[node].parent {
            Some(p) => &self.nodes[p].children[..],
            None => &self.roots[..],
        };
        if self.filter.is_none() {
            // Without a filter, every sibling of a visible node is visited in slice order, so
            // `vis.row_of` is strictly increasing across `siblings` despite intervening subtrees.
            let idx = siblings.partition_point(|&s| vis.row_of[s] < row);
            return (siblings.get(idx) == Some(&node)).then_some((idx + 1, siblings.len()));
        }
        let (mut pos, mut count) = (0, 0);
        for &s in siblings {
            if self.shown(s) {
                count += 1;
                if s == node { pos = count; }
            }
        }
        (pos > 0).then_some((pos, count))
    }

    pub fn row(&self, row: usize) -> Option<(usize, TreeRow<'_>)> {
        let i = *self.rows().rows.get(row)?;
        let n = &self.nodes[i];
        Some((i, TreeRow {
            id: &n.id, depth: n.depth, expanded: self.openable(i).then(|| self.open(i)),
            selected: n.selected_gen == self.sel_gen, cursor: self.cursor == Some(i),
            matched: self.filter.as_ref().is_some_and(|f| f.shown[i] == Shown::Match),
            multi: self.multi,
            editing: self.is_editing(&n.id),
            disabled: n.disabled,
            branch: n.branch || !n.children.is_empty(),
        }))
    }

    fn move_to(&mut self, i: usize, extend: bool) {
        if extend && self.multi { self.select_range_index(i); } else { self.select_only(i); }
    }

    pub fn handle_key<'a>(
        &mut self,
        ev: &KeyEvent,
        label: &dyn Fn(usize) -> &'a str,
        tx: &mut Tx,
    ) -> TreeKey {
        self.handle_key_inner(ev, Some(label), tx)
    }

    /// Like [`Self::handle_key`], resolving type-ahead labels directly from each node's ID without
    /// allocating an upfront label snapshot.
    fn handle_key_with_default_labels(&mut self, ev: &KeyEvent, tx: &mut Tx) -> TreeKey {
        self.handle_key_inner(ev, None, tx)
    }

    fn handle_key_inner<'a>(
        &mut self,
        ev: &KeyEvent,
        label: Option<&dyn Fn(usize) -> &'a str>,
        tx: &mut Tx,
    ) -> TreeKey {
        let len = self.visible_len();
        let at = self.cursor.map(|c| self.rows().row_of[c]).filter(|&r| r != usize::MAX);
        let page = page_size(self.viewport, self.row_height);
        let action = decode_tree_key(ev, len, at, page, self.multi, self.rtl, |r| {
            let vis = self.rows();
            let i = vis.rows[r];
            TreeNodeState {
                is_branch: self.openable(i),
                expanded: self.open(i),
                has_visible_children: self.has_enabled_visible_descendant(&vis, r),
                parent_row: self.enabled_ancestor_row(&vis, i),
            }
        });
        match action {
            TreeNavAction::Ignored => TreeKey::Ignored,
            TreeNavAction::Consume => TreeKey::Handled,
            TreeNavAction::SelectAll => {
                drop(self.rows());
                let sel_gen = self.sel_gen;
                for &i in &self.visible.get_mut().rows {
                    if !self.nodes[i].disabled { self.nodes[i].selected_gen = sel_gen; }
                }
                TreeKey::Handled
            }
            TreeNavAction::Activate { row } => self.activate(row, tx),
            TreeNavAction::Move { row, extend } => match self.skip_disabled_row(at, row) {
                Some(r) => self.go(r, extend, tx),
                None => TreeKey::Handled,
            },
            TreeNavAction::Expand { row } => { let i = self.rows().rows[row]; if !self.nodes[i].disabled { self.set_open(i, true); } TreeKey::Handled }
            TreeNavAction::Collapse { row } => { let i = self.rows().rows[row]; if !self.nodes[i].disabled { self.set_open(i, false); } TreeKey::Handled }
            TreeNavAction::TypeAhead(t) => {
                let prefix = self.type_ahead.step(&t, tx.clock());
                let matched = match label {
                    Some(label) => self.type_select(&prefix, label),
                    None => self.type_select(&prefix, &|i| self.id_of(i)),
                };
                match matched {
                    Some(r) => self.go(r, false, tx),
                    None => TreeKey::Handled,
                }
            }
        }
    }

    fn activate(&mut self, row: usize, tx: &Tx) -> TreeKey {
        if tx.key_repeat() { return TreeKey::Handled; }
        let i = self.rows().rows[row];
        if self.nodes[i].disabled { return TreeKey::Handled; }
        if self.openable(i) {
            self.set_open(i, !self.open(i));
            return TreeKey::Handled;
        }
        if self.nodes[i].branch || !self.nodes[i].children.is_empty() {
            return TreeKey::Handled;
        }
        TreeKey::Open(self.id_of(i).to_owned())
    }

    fn go(&mut self, row: usize, extend: bool, tx: &mut Tx) -> TreeKey {
        let i = self.rows().rows[row];
        self.move_to(i, extend);
        tx.scroll_into_view_in(self.key.clone(), self.id_of(i));
        TreeKey::Handled
    }

    pub fn type_select<'a>(&self, prefix: &str, label: &dyn Fn(usize) -> &'a str) -> Option<usize> {
        let v = self.rows();
        let at = self.cursor.map(|c| v.row_of[c]).filter(|&r| r != usize::MAX);
        list_nav::type_select(prefix, at, v.rows.len(), |r| { let i = v.rows[r]; if self.nodes[i].disabled { "" } else { label(i) } })
    }
}

fn sort_indices_stable(
    slice: &mut [usize],
    scratch: &mut Vec<(usize, usize)>,
    cmp: &mut dyn FnMut(usize, usize) -> Ordering,
) {
    if slice.is_sorted_by(|&a, &b| cmp(a, b).is_le()) {
        return;
    }
    scratch.clear();
    scratch.extend(slice.iter().enumerate().map(|(pos, &id)| (id, pos)));
    scratch.sort_unstable_by(|&(a, pa), &(b, pb)| cmp(a, b).then_with(|| pa.cmp(&pb)));
    for (dst, &(id, _)) in slice.iter_mut().zip(scratch.iter()) {
        *dst = id;
    }
}

#[cfg(test)]
#[path = "tree/state_tests.rs"]
mod tests;
