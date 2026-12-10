//! Headless tree primitives: visible-row flattening with sibling `set_size` / `pos_in_set`,
//! expand/collapse/filter/selection/typeahead state ([`TreeState`]), roving keyboard navigation
//! (`ArrowRight` expand or move to first child, `ArrowLeft` collapse or move to parent,
//! `Home`/`End`/`PageUp`/`PageDown`), and WAI-ARIA `tree` / `treeitem` wiring.

mod builder;

#[cfg(test)]
#[path = "tree/tests.rs"]
mod builder_tests;

pub use builder::{
    DEFAULT_TREE_DROP_EDGE_FRACTION, Tree, TreeDropPosition, TreeDropTarget, TreeRowRender,
    TreeRowRenderState, TreeStateRef, TreeToggleHandler, can_drop_tree_node, resolve_tree_drop,
    resolve_tree_reparent, tree_item_key,
};

use std::cell::{Ref, RefCell};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::collections::hash_map::Entry;

use rune::{El, Key, KeyEvent, Mods, Tx};

use crate::list_nav::{self, NavAction, NavPolicy, TypeAhead, allows_list_mods, page_size};
use crate::nonblank;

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
}

impl<'a> TreeRow<'a> {
    /// Creates a row state snapshot for drawing a tree item outside a [`TreeState`].
    pub fn new(id: &'a str, depth: u32) -> TreeRow<'a> {
        TreeRow { id, depth, expanded: None, selected: false, cursor: false, matched: false, multi: false }
    }
    /// Sets the branch disclosure state (`Some(open)` for a branch, `None` for a leaf).
    pub fn expanded(mut self, open: Option<bool>) -> Self { self.expanded = open; self }
    /// Sets whether the row is selected.
    pub fn selected(mut self, on: bool) -> Self { self.selected = on; self }
    /// Sets whether this row belongs to a multi-select tree.
    pub fn multi(mut self, on: bool) -> Self { self.multi = on; self }
    /// Whether this row belongs to a multi-select tree (e.g. for drawing a separate cursor ring).
    pub const fn is_multi(&self) -> bool { self.multi }
}

/// One flattened visible entry produced by [`flatten_visible`], carrying WAI-ARIA hierarchy and
/// 1-based sibling position metadata (`aria-level = depth + 1`, `aria-posinset`, `aria-setsize`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VisibleTreeRow {
    pub node: usize,
    pub depth: u32,
    pub pos_in_set: usize,
    pub set_size: usize,
}

/// Flattens a tree into depth-first visible rows with 1-based sibling `pos_in_set` / `set_size`.
pub fn flatten_visible<'a>(
    roots: &[usize],
    children_of: impl Fn(usize) -> &'a [usize],
    is_expanded: impl Fn(usize) -> bool,
    is_shown: impl Fn(usize) -> bool,
) -> Vec<VisibleTreeRow> {
    let mut out = Vec::new();
    let mut stack: Vec<(usize, u32, usize, usize)> = Vec::new();
    // Pushes the shown siblings straight onto `stack` (no per-group scratch `Vec`), then reverses
    // them in place so the first sibling pops first, and fills in their 1-based positions.
    let push_siblings = |stack: &mut Vec<(usize, u32, usize, usize)>, ids: &[usize], depth: u32| {
        let base = stack.len();
        stack.extend(ids.iter().copied().filter(|&id| is_shown(id)).map(|id| (id, depth, 0, 0)));
        let group = &mut stack[base..];
        let set_size = group.len();
        group.reverse();
        for (k, entry) in group.iter_mut().enumerate() {
            entry.2 = set_size - k;
            entry.3 = set_size;
        }
    };
    push_siblings(&mut stack, roots, 0);
    while let Some((node, depth, pos_in_set, set_size)) = stack.pop() {
        out.push(VisibleTreeRow { node, depth, pos_in_set, set_size });
        if is_expanded(node) {
            push_siblings(&mut stack, children_of(node), depth + 1);
        }
    }
    out
}

/// Minimal state of the currently focused row passed to [`decode_tree_key`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TreeNodeState {
    pub is_branch: bool,
    pub expanded: bool,
    pub has_visible_children: bool,
    pub parent_row: Option<usize>,
}

/// Pure keyboard action decoded by [`decode_tree_key`] for custom headless trees.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TreeNavAction {
    Ignored,
    Consume,
    SelectAll,
    Activate { row: usize },
    Move { row: usize, extend: bool },
    Expand { row: usize },
    Collapse { row: usize },
    TypeAhead(String),
}

/// Decodes a [`KeyEvent`] according to the WAI-ARIA Tree View keyboard pattern:
/// - `ArrowUp` / `ArrowDown` / `Home` / `End` / `PageUp` / `PageDown` (with optional `Shift` extend)
/// - `ArrowRight` (`ArrowLeft` in RTL): expand closed branch or move to first visible child
/// - `ArrowLeft` (`ArrowRight` in RTL): collapse open branch or move to parent row
/// - `Enter` / `Space`: activate current row
/// - `Cmd+A` (when `multi`): select all visible rows
/// - Printable text: type-ahead jump
pub fn decode_tree_key(
    ev: &KeyEvent,
    len: usize,
    cursor: Option<usize>,
    page: usize,
    multi: bool,
    rtl: bool,
    node_at: impl FnOnce(usize) -> TreeNodeState,
) -> TreeNavAction {
    let m = ev.mods;
    if len == 0 || !allows_list_mods(m) {
        return TreeNavAction::Ignored;
    }
    if let Some(action) = NavPolicy::list(multi).space_activates().decode(ev, page) {
        return match action {
            NavAction::SelectAll => TreeNavAction::SelectAll,
            NavAction::Activate => cursor.map_or(TreeNavAction::Ignored, |row| TreeNavAction::Activate { row }),
            NavAction::Escape => TreeNavAction::Ignored,
            NavAction::Move { step, extend } => step
                .target(cursor, len, false)
                .map_or(TreeNavAction::Ignored, |row| TreeNavAction::Move { row, extend }),
        };
    }
    if m.cmd {
        return TreeNavAction::Ignored;
    }
    let key = match (&ev.key, rtl) {
        (Key::Left, true) => Key::Right,
        (Key::Right, true) => Key::Left,
        (k, _) => k.clone(),
    };
    match key {
        Key::Right | Key::Left if m.shift => TreeNavAction::Ignored,
        Key::Right => {
            let Some(r) = cursor else { return TreeNavAction::Move { row: 0, extend: false } };
            let st = node_at(r);
            if !st.is_branch {
                TreeNavAction::Consume
            } else if !st.expanded {
                TreeNavAction::Expand { row: r }
            } else if !st.has_visible_children {
                TreeNavAction::Consume
            } else {
                TreeNavAction::Move { row: (r + 1).min(len - 1), extend: false }
            }
        }
        Key::Left => {
            let Some(r) = cursor else { return TreeNavAction::Move { row: 0, extend: false } };
            let st = node_at(r);
            if st.is_branch && st.expanded {
                TreeNavAction::Collapse { row: r }
            } else if let Some(parent_row) = st.parent_row {
                TreeNavAction::Move { row: parent_row, extend: false }
            } else {
                TreeNavAction::Consume
            }
        }
        Key::Text(t) if !t.trim().is_empty() => TreeNavAction::TypeAhead(t),
        _ => TreeNavAction::Ignored,
    }
}

struct NodeMeta {
    id: String,
    parent: Option<usize>,
    children: Vec<usize>,
    depth: u32,
    branch: bool,
    open: bool,
    selected: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Shown { Hidden, Path, Match }

struct Filter { shown: Vec<Shown>, closed: Vec<bool> }

#[derive(Default)]
struct Visible { rows: Vec<usize>, row_of: Vec<usize> }

/// Data-agnostic tree topology, expand/collapse state, filter, multi-selection, type-ahead
/// buffer, and keyboard cursor shared by `rune_kit::TreeModel` and custom headless trees.
pub struct TreeState {
    nodes: Vec<NodeMeta>,
    index: HashMap<String, usize>,
    roots: Vec<usize>,
    cursor: Option<usize>,
    anchor: Option<usize>,
    multi: bool,
    filter: Option<Filter>,
    visible: RefCell<Option<Visible>>,
    type_ahead: TypeAhead,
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
    pub fn new() -> Self {
        Self {
            nodes: Vec::new(), index: HashMap::new(), roots: Vec::new(),
            cursor: None, anchor: None, multi: false, filter: None,
            visible: RefCell::new(None), type_ahead: TypeAhead::Idle,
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
    pub fn is_selected(&self, id: &str) -> bool { self.index.get(id).is_some_and(|&i| self.nodes[i].selected) }
    pub fn cursor(&self) -> Option<&str> { self.cursor.map(|c| self.nodes[c].id.as_str()) }
    pub fn clear_selection(&mut self) { self.nodes.iter_mut().for_each(|n| n.selected = false); }
    pub fn is_filtering(&self) -> bool { self.filter.is_some() }
    pub fn visible_len(&self) -> usize { self.rows().rows.len() }

    /// Updates cached viewport height and row height used for `PageUp` / `PageDown`.
    pub fn update_viewport(&mut self, height: f32, row_height: f32, tx: &mut Tx) {
        if self.viewport == height && self.row_height == row_height {
            tx.live_only();
        }
        self.viewport = height;
        self.row_height = row_height;
    }

    fn dirty(&mut self) { *self.visible.get_mut() = None; }

    /// Inserts `id` under `parent` (`None` for top level). Returns `false` if `id` already exists
    /// or `parent` is missing.
    pub fn insert(&mut self, parent: Option<&str>, id: String, branch: bool) -> bool {
        let parent = match parent {
            Some(p) => match self.index.get(p) { Some(&p) => Some(p), None => return false },
            None => None,
        };
        let i = self.nodes.len();
        // One probe: a vacant slot both proves `id` is new and records its index.
        let Entry::Vacant(slot) = self.index.entry(id) else {
            return false;
        };
        let id = slot.key().clone();
        slot.insert(i);
        let depth = parent.map_or(0, |p| self.nodes[p].depth + 1);
        match parent { Some(p) => self.nodes[p].children.push(i), None => self.roots.push(i) }
        self.nodes.push(NodeMeta { id, parent, children: Vec::new(), depth, branch, open: false, selected: false });
        if let Some(f) = &mut self.filter {
            f.shown.push(Shown::Hidden);
            f.closed.push(false);
        }
        self.dirty();
        true
    }

    /// Removes all nodes, selection, cursor, and filter while keeping key, multi, and viewport metrics.
    pub fn clear(&mut self) {
        *self = Self {
            key: std::mem::take(&mut self.key), multi: self.multi,
            viewport: self.viewport, row_height: self.row_height, ..Self::new()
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
        list.iter().map(|&c| self.nodes[c].id.as_str())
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
        for n in &mut self.nodes { n.children.sort_by(|&a, &b| cmp(a, b)); }
        self.roots.sort_by(|&a, &b| cmp(a, b));
        self.dirty();
    }

    pub fn open(&self, i: usize) -> bool {
        match &self.filter { Some(f) => !f.closed[i], None => self.nodes[i].open }
    }

    fn set_open(&mut self, i: usize, open: bool) {
        match &mut self.filter { Some(f) => f.closed[i] = !open, None => self.nodes[i].open = open }
        if !open {
            if let Some(c) = self.cursor && self.is_under(c, i) {
                if !self.multi && self.nodes[c].selected { self.select_only(i); } else { self.cursor = Some(i); }
            }
            if let Some(a) = self.anchor && self.is_under(a, i) { self.anchor = Some(i); }
        }
        self.dirty();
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
    pub fn collapse_all(&mut self) {
        for i in 0..self.nodes.len() { self.set_open(i, false); }
    }
    pub fn expand_to(&mut self, id: &str) {
        let Some(&i) = self.index.get(id) else { return };
        if let Some(f) = &mut self.filter {
            if f.shown[i] == Shown::Hidden { f.shown[i] = Shown::Match; }
            let mut p = self.nodes[i].parent;
            while let Some(j) = p {
                if f.shown[j] == Shown::Hidden { f.shown[j] = Shown::Path; }
                p = self.nodes[j].parent;
            }
            self.dirty();
        }
        let mut p = self.nodes[i].parent;
        while let Some(j) = p {
            self.nodes[j].open = true;
            self.set_open(j, true);
            p = self.nodes[j].parent;
        }
    }

    pub fn selected(&self) -> impl Iterator<Item = &str> {
        let mut out = Vec::new();
        let mut stack: Vec<usize> = self.roots.iter().rev().copied().collect();
        while let Some(i) = stack.pop() {
            if self.nodes[i].selected { out.push(self.nodes[i].id.as_str()); }
            stack.extend(self.nodes[i].children.iter().rev());
        }
        out.into_iter()
    }

    pub fn select(&mut self, id: &str) { if let Some(&i) = self.index.get(id) { self.select_only(i); } }

    fn select_only(&mut self, i: usize) {
        self.clear_selection();
        self.nodes[i].selected = true;
        self.cursor = Some(i);
        self.anchor = Some(i);
    }

    pub fn set_selected(&mut self, id: &str, on: bool) {
        let Some(&i) = self.index.get(id) else { return };
        if !self.multi { self.clear_selection(); }
        self.nodes[i].selected = on;
        self.cursor = Some(i);
        self.anchor = Some(i);
    }

    pub fn select_range(&mut self, id: &str) {
        let Some(&i) = self.index.get(id) else { return };
        if !self.multi { return self.select_only(i); }
        let anchor = self.anchor.unwrap_or(i);
        let (a, b) = { let v = self.rows(); (v.row_of[anchor], v.row_of[i]) };
        if a == usize::MAX || b == usize::MAX { return self.select_only(i); }
        let range: Vec<usize> = self.rows().rows[a.min(b)..=a.max(b)].to_vec();
        self.clear_selection();
        for j in range { self.nodes[j].selected = true; }
        self.cursor = Some(i);
    }

    pub fn click(&mut self, id: &str, mods: Mods) -> bool {
        let Some(&i) = self.index.get(id) else { return false };
        if self.multi && mods.shift { self.select_range(id); return false; }
        if self.multi && mods.cmd {
            self.nodes[i].selected = !self.nodes[i].selected;
            self.cursor = Some(i);
            self.anchor = Some(i);
            return false;
        }
        self.select_only(i);
        true
    }

    pub fn click_row(&mut self, id: &str, openable: bool, mods: Mods) -> Option<bool> {
        let plain = self.click(id, mods);
        if openable && plain {
            self.toggle(id);
            return Some(self.is_expanded(id));
        }
        None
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
        let (hide_cursor, hide_anchor) = {
            let vis = self.rows();
            (
                self.cursor.is_some_and(|c| vis.row_of[c] == usize::MAX),
                self.anchor.is_some_and(|a| vis.row_of[a] == usize::MAX),
            )
        };
        if hide_cursor { self.cursor = None; }
        if hide_anchor { self.anchor = self.cursor; }
    }

    pub fn clear_filter(&mut self) { if self.filter.take().is_some() { self.dirty(); } }

    pub fn is_match(&self, id: &str) -> bool {
        self.index.get(id).is_some_and(|&i| self.filter.as_ref().is_none_or(|f| f.shown[i] == Shown::Match))
    }

    fn rows(&self) -> Ref<'_, Visible> {
        if self.visible.borrow().is_none() {
            let mut v = Visible { rows: Vec::new(), row_of: vec![usize::MAX; self.nodes.len()] };
            let mut stack: Vec<usize> = self.roots.iter().rev().copied().collect();
            while let Some(i) = stack.pop() {
                if !self.shown(i) { continue; }
                v.row_of[i] = v.rows.len();
                v.rows.push(i);
                if self.open(i) { stack.extend(self.nodes[i].children.iter().rev()); }
            }
            *self.visible.borrow_mut() = Some(v);
        }
        Ref::map(self.visible.borrow(), |v| match v.as_ref() { Some(vis) => vis, None => unreachable!() })
    }

    fn shown(&self, i: usize) -> bool { self.filter.as_ref().is_none_or(|f| f.shown[i] != Shown::Hidden) }
    fn has_shown_child(&self, i: usize) -> bool { self.nodes[i].children.iter().any(|&c| self.shown(c)) }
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
        let node = *self.rows().rows.get(row)?;
        let siblings = match self.nodes[node].parent {
            Some(p) => &self.nodes[p].children[..],
            None => &self.roots[..],
        };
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
            selected: n.selected, cursor: self.cursor == Some(i),
            matched: self.filter.as_ref().is_some_and(|f| f.shown[i] == Shown::Match),
            multi: self.multi,
        }))
    }

    fn move_to(&mut self, i: usize, extend: bool) {
        if extend && self.multi {
            let id = self.nodes[i].id.clone();
            self.select_range(&id);
        } else {
            self.select_only(i);
        }
    }

    pub fn handle_key<'a>(&mut self, ev: &KeyEvent, label: &dyn Fn(usize) -> &'a str, tx: &mut Tx) -> TreeKey {
        let len = self.visible_len();
        let at = self.cursor.map(|c| self.rows().row_of[c]).filter(|&r| r != usize::MAX);
        let page = page_size(self.viewport, self.row_height);
        let action = decode_tree_key(ev, len, at, page, self.multi, self.rtl, |r| {
            let vis = self.rows();
            let i = vis.rows[r];
            let parent_row = self.nodes[i].parent.map(|p| vis.row_of[p]).filter(|&pr| pr != usize::MAX);
            TreeNodeState {
                is_branch: self.openable(i),
                expanded: self.open(i),
                has_visible_children: self.has_shown_child(i),
                parent_row,
            }
        });
        match action {
            TreeNavAction::Ignored => TreeKey::Ignored,
            TreeNavAction::Consume => TreeKey::Handled,
            TreeNavAction::SelectAll => {
                let rows = self.rows().rows.clone();
                for i in rows { self.nodes[i].selected = true; }
                TreeKey::Handled
            }
            TreeNavAction::Activate { row } => self.activate(row, tx),
            TreeNavAction::Move { row, extend } => self.go(row, extend, tx),
            TreeNavAction::Expand { row } => { let i = self.rows().rows[row]; self.set_open(i, true); TreeKey::Handled }
            TreeNavAction::Collapse { row } => { let i = self.rows().rows[row]; self.set_open(i, false); TreeKey::Handled }
            TreeNavAction::TypeAhead(t) => {
                let prefix = self.type_ahead.step(&t, tx.clock());
                match self.type_select(&prefix, label) {
                    Some(r) => self.go(r, false, tx),
                    None => TreeKey::Handled,
                }
            }
        }
    }

    fn activate(&mut self, row: usize, tx: &Tx) -> TreeKey {
        if tx.key_repeat() { return TreeKey::Handled; }
        let i = self.rows().rows[row];
        if self.openable(i) {
            self.set_open(i, !self.open(i));
            return TreeKey::Handled;
        }
        TreeKey::Open(self.nodes[i].id.clone())
    }

    fn go(&mut self, row: usize, extend: bool, tx: &mut Tx) -> TreeKey {
        let i = self.rows().rows[row];
        self.move_to(i, extend);
        tx.scroll_into_view_in(self.key.clone(), self.nodes[i].id.clone());
        TreeKey::Handled
    }

    pub fn type_select<'a>(&self, prefix: &str, label: &dyn Fn(usize) -> &'a str) -> Option<usize> {
        let v = self.rows();
        let at = self.cursor.map(|c| v.row_of[c]).filter(|&r| r != usize::MAX);
        list_nav::type_select(prefix, at, v.rows.len(), |r| label(v.rows[r]))
    }
}

/// WAI-ARIA `treeitem` attribute descriptor (`level`, `expanded`, `selected`, `set_size`, `pos_in_set`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TreeItemAria<'a> {
    pub label: Option<&'a str>,
    /// 1-based ARIA `aria-level` (`depth + 1`).
    pub level: u32,
    /// `Some(open)` for a branch (`aria-expanded`), `None` for a leaf.
    pub expanded: Option<bool>,
    pub selected: bool,
    /// Optional explicit 1-based `(pos_in_set, set_size)`.
    pub pos_in_set: Option<(usize, usize)>,
}

impl<'a> TreeItemAria<'a> {
    /// Builds an ARIA descriptor from a [`TreeRow`] snapshot (`level = row.depth + 1`).
    pub fn from_row(row: &TreeRow<'_>) -> Self {
        Self { label: None, level: row.depth.saturating_add(1), expanded: row.expanded, selected: row.selected, pos_in_set: None }
    }
    /// Sets `aria-label`.
    pub fn label(mut self, label: &'a str) -> Self { self.label = Some(label); self }
    /// Sets explicit 1-based `aria-posinset` and `aria-setsize`.
    pub fn position(mut self, pos_in_set: usize, set_size: usize) -> Self { self.pos_in_set = Some((pos_in_set, set_size)); self }
    /// Applies these WAI-ARIA attributes onto `el`.
    pub fn apply(self, el: El) -> El { aria_tree_item(el, self) }
}

/// Decorates `el` as a focusable WAI-ARIA `tree` container with optional `label`,
/// `multiselectable`, and `aria-activedescendant`.
pub fn aria_tree(el: El, label: Option<&str>, multiselectable: bool, active_descendant: Option<&str>) -> El {
    let mut e = el.role("tree").focusable(true);
    if let Some(lbl) = label.and_then(nonblank) { e = e.label(lbl); }
    if multiselectable { e = e.multiselectable(true); }
    if let Some(id) = active_descendant.filter(|s| !s.is_empty()) { e = e.active_descendant(id); }
    e
}

/// Decorates `el` as a WAI-ARIA `treeitem` with `level`, `focus_selected`, optional `label`,
/// optional `expanded`, and optional `(pos_in_set, set_size)`.
pub fn aria_tree_item(el: El, item: TreeItemAria<'_>) -> El {
    let mut e = el.role("treeitem");
    if let Some(lbl) = item.label { e = e.label(lbl); }
    e = e.level(item.level).focus_selected(item.selected);
    if let Some(open) = item.expanded { e = e.expanded(open); }
    if let Some((pos, size)) = item.pos_in_set { e = e.position_in_set(pos, size); }
    e
}

#[cfg(test)]
mod tests {
    use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, Tx, col, row, text};

    use super::*;

    fn find_a11y<'a>(v: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
        if v["key"] == key { return Some(v); }
        v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
    }

    #[test]
    fn flatten_visible_computes_depth_and_sibling_positions() {
        let children: [&[usize]; 5] = [&[1, 2, 3], &[], &[], &[], &[]];
        let flat = flatten_visible(&[0, 4], |n| children[n], |n| n == 0, |n| n != 2);
        assert_eq!(
            flat,
            vec![
                VisibleTreeRow { node: 0, depth: 0, pos_in_set: 1, set_size: 2 },
                VisibleTreeRow { node: 1, depth: 1, pos_in_set: 1, set_size: 2 },
                VisibleTreeRow { node: 3, depth: 1, pos_in_set: 2, set_size: 2 },
                VisibleTreeRow { node: 4, depth: 0, pos_in_set: 2, set_size: 2 },
            ]
        );
    }

    #[test]
    fn tree_state_keyboard_expand_child_collapse_parent_home_end_and_typeahead() {
        let mut st = TreeState::new();
        assert!(st.insert(None, "src".into(), true));
        assert!(st.insert(Some("src"), "alpha.rs".into(), false));
        assert!(st.insert(Some("src"), "beta.rs".into(), false));
        assert!(st.insert(None, "readme".into(), false));
        let labels = ["src", "alpha.rs", "beta.rs", "readme"];
        let mut tx = Tx::default();
        let key = |k: Key| KeyEvent { key: k, mods: Mods::default() };

        assert_eq!(st.handle_key(&key(Key::Home), &|i| labels[i], &mut tx), TreeKey::Handled);
        assert_eq!(st.cursor(), Some("src"));
        assert_eq!(st.visible_len(), 2);

        assert_eq!(st.handle_key(&key(Key::Right), &|i| labels[i], &mut tx), TreeKey::Handled);
        assert!(st.is_expanded("src"));
        assert_eq!(st.visible_len(), 4);
        assert_eq!(st.sibling_position(1), Some((1, 2)));
        assert_eq!(st.sibling_position(2), Some((2, 2)));

        assert_eq!(st.handle_key(&key(Key::Right), &|i| labels[i], &mut tx), TreeKey::Handled);
        assert_eq!(st.cursor(), Some("alpha.rs"));

        assert_eq!(st.handle_key(&key(Key::Text("b".into())), &|i| labels[i], &mut tx), TreeKey::Handled);
        assert_eq!(st.cursor(), Some("beta.rs"));

        assert_eq!(
            st.handle_key(&key(Key::Enter), &|i| labels[i], &mut tx),
            TreeKey::Open("beta.rs".into())
        );

        assert_eq!(st.handle_key(&key(Key::Left), &|i| labels[i], &mut tx), TreeKey::Handled);
        assert_eq!(st.cursor(), Some("src"));
        assert_eq!(st.handle_key(&key(Key::Left), &|i| labels[i], &mut tx), TreeKey::Handled);
        assert!(!st.is_expanded("src"));

        assert_eq!(st.handle_key(&key(Key::End), &|i| labels[i], &mut tx), TreeKey::Handled);
        assert_eq!(st.cursor(), Some("readme"));
    }

    #[test]
    fn aria_tree_and_tree_item_wire_level_expanded_selected_and_set_pos() {
        fn view(_: &(), _: &mut Cx<()>) -> El {
            let folder = TreeRow::new("src", 0).expanded(Some(true)).selected(false);
            let file = TreeRow::new("lib", 1).selected(true);
            aria_tree(col().key("files"), Some("Files"), true, Some("lib"))
                .child(TreeItemAria::from_row(&folder).label("src").position(1, 2).apply(row().key("src").size(100.0, 20.0).child(text("src"))))
                .child(TreeItemAria::from_row(&file).label("lib.rs").position(1, 1).apply(row().key("lib").size(100.0, 20.0).child(text("lib.rs"))))
        }

        let mut rt = Runtime::new((), view, (200.0, 80.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let tree = rt.accessibility_json();
        let root = find_a11y(&tree, "files").expect("tree root");
        assert_eq!(root["role"], "tree");
        assert_eq!(root["activeDescendant"], "lib");
        let src = find_a11y(&tree, "src").expect("src item");
        assert_eq!(src["role"], "tree-item");
        assert_eq!(src["level"], 1);
        assert_eq!(src["position"], 1);
        let lib = find_a11y(&tree, "lib").expect("lib item");
        assert_eq!(lib["level"], 2);
    }
}