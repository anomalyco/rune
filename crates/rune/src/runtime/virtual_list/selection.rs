//! Virtual-row text selection: pinned ends, identity-based endpoints, and pruning.
#[path = "selection_collect.rs"]
mod collect;
#[path = "document_copy.rs"]
mod document_copy;
#[path = "incremental_copy.rs"]
pub(crate) mod incremental_copy;

use std::hash::{Hash, Hasher};
use std::ops::Range;

use taffy::style::{Display, FlexDirection};

use super::phase::{self, Far, Selection};
use super::{SelectedText, kept, same_keyed_path, trim_uncopied};
use crate::el::{El, SelectionCopy, TextSpec};
use crate::runtime::RuntimeCore;

#[path = "pins.rs"]
pub(crate) mod pins;
pub(crate) use pins::{OffscreenText, PinnedSelection, Pins, PinsEvent, Scope, Source};

/// Maximum number of unbuilt virtual rows built on demand when copying or reading a selection.
/// Past this cap, collection stops building further unbuilt rows and returns the prefix collected
/// so far.
pub(crate) const MAX_VIRTUAL_COPY_ROWS: usize = 10_000;

/// Maximum number of UTF-8 bytes collected when copying or reading a selection across unbuilt
/// virtual rows (4 MiB). Past this cap, collection stops and truncates on a character boundary.
pub(crate) const MAX_VIRTUAL_COPY_BYTES: usize = 4 * 1024 * 1024;

/// Identity of a selection endpoint inside a virtual list: `(row key/index, element path within
/// the row, text offset)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct VirtualEnd {
    pub list_path: String,
    pub row_key: String,
    pub row_index: usize,
    pub rel_path: String,
    pub offset: usize,
}

impl VirtualEnd {
    pub fn full_path(&self) -> String {
        let row = crate::runtime::flatten::node_path(&self.list_path, Some(&self.row_key), 0);
        if self.rel_path.is_empty() {
            row
        } else {
            format!("{row}/{}", self.rel_path)
        }
    }
}

/// A resolved selection endpoint: either a mounted node index in `Runtime::nodes` or an offscreen
/// text `(virtual_list_iter_index, text_index)` in `PinnedSelection::texts`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EndRef {
    Mounted(usize),
    Offscreen(usize, usize),
}

/// Collects selectable texts and `selection_copy` providers from an offscreen row `row_el`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn collect_virtual_row_selection(
    row_el: &El,
    list_path: &str,
    row_key: &str,
    row_index: usize,
    list_group: Option<&str>,
    list_inert: bool,
    list_selection_off: bool,
    texts: &mut Vec<OffscreenText>,
    copy_providers: &mut Vec<(String, SelectionCopy)>,
) {
    let mut order_in_row = 0usize;
    let row_path = crate::runtime::flatten::node_path(list_path, Some(row_key), 0);
    walk_row_el(
        row_el, list_path, row_key, row_index, &row_path, "",
        list_group, list_inert, list_selection_off, &mut order_in_row, texts, copy_providers,
    );
}

/// Collects one built row's selectable texts into `pins`. A row builder that panics before this
/// leaves everything collected before it in the state, as dev wrote straight into its list did.
#[allow(clippy::too_many_arguments)]
pub(crate) fn collect_row_into_pins(
    pins: &mut Pins,
    row_el: &El,
    list_path: &str,
    row_key: &str,
    row_index: usize,
    list_group: Option<&str>,
    list_inert: bool,
    list_selection_off: bool,
) {
    if let Some((texts, providers)) = pins.text_buffers() {
        collect_virtual_row_selection(
            row_el, list_path, row_key, row_index, list_group, list_inert, list_selection_off, texts, providers,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn walk_row_el<'a>(
    el: &'a El,
    list_path: &str,
    row_key: &str,
    row_index: usize,
    path: &'a str,
    rel_path: &str,
    parent_group: Option<&'a str>,
    parent_inert: bool,
    parent_selection_off: bool,
    order_in_row: &mut usize,
    texts: &mut Vec<OffscreenText>,
    copy_providers: &mut Vec<(String, SelectionCopy)>,
) {
    if el.vis.opacity <= 0.001
        || el.vis.cold.get().is_some_and(|c| c.layer_opacity <= 0.001)
        || el.cold.live.iter().any(|b| {
            b.property == crate::live::Property::Opacity
                && b.peek_f32().is_some_and(|v| v <= 0.001)
        })
    {
        return;
    }
    let inert = parent_inert || el.flags.has(crate::el::ElFlags::INERT);
    let selection_off = crate::el::selection_off(el.cold.selection_enabled, parent_selection_off);
    let group = if el.flags.has(crate::el::ElFlags::SELECTION_GROUP) { Some(path) } else { parent_group };
    if !inert && let Some(f) = el.handlers.get().and_then(|h| h.selection_copy.as_ref()) {
        copy_providers.push((path.to_owned(), f.clone()));
    }
    let is_row = el.style.display() == Display::Flex
        && matches!(el.style.flex_direction(), FlexDirection::Row | FlexDirection::RowReverse);
    let mut had_child_text = false;
    if !inert && !selection_off && el.cold.input.is_none() && let Some(t) = &el.text && t.selectable && !t.redacted {
        let mut spec = TextSpec::clone(t);
        if spec.positioned().is_none() {
            spec.apply_isolates();
            spec.apply_case();
        }
        texts.push(OffscreenText {
            list_path: list_path.to_owned(),
            row_key: row_key.to_owned(),
            row_index,
            order_in_row: *order_in_row,
            rel_path: rel_path.to_owned(),
            path: path.to_owned(),
            key: el.key.to_string_opt(),
            group_path: group.map(str::to_owned),
            spec,
            tab_before: false,
        });
        *order_in_row += 1;
        had_child_text = true;
    }
    for (i, child) in el.all_children().enumerate() {
        let child_path = crate::runtime::flatten::node_path(path, child.key.as_deref(), i);
        let child_rel = crate::runtime::flatten::node_path(rel_path, child.key.as_deref(), i);
        let before_len = texts.len();
        walk_row_el(
            child, list_path, row_key, row_index, &child_path, &child_rel,
            group, inert, selection_off, order_in_row, texts, copy_providers,
        );
        if texts.len() > before_len {
            if had_child_text {
                texts[before_len].tab_before = is_row;
            }
            had_child_text = true;
        }
    }
}

pub(in crate::runtime::selection) fn offscreen_piece(t: &OffscreenText, range: Range<usize>, base: Option<&str>) -> SelectedText {
    let path = match base {
        Some(b) if b == t.path => String::new(),
        Some(b) => t.path.strip_prefix(b).and_then(|p| p.strip_prefix('/')).unwrap_or(&t.path).to_owned(),
        None => t.path.clone(),
    };
    let raw = t.spec.content_str();
    let len = raw.len();
    let (full_a, full_b) = if t.spec.cold.uncopied.is_empty() {
        (0, len)
    } else {
        trim_uncopied(&t.spec.cold.uncopied, (0, len))
    };
    let whole = !range.is_empty() && len > 0 && range.start <= full_a && range.end >= full_b;
    let text = t.spec.copy_slice(range.start as u32, range.end as u32).unwrap_or_default();
    let content = raw.get(range.clone()).unwrap_or_default().to_owned();
    SelectedText { path, key: t.key.clone(), range, len, whole, text, content }
}

impl RuntimeCore {
    /// The live node at `path` for the text selection: as `live`, and also behind an open menu
    /// (`role("menu")` on the active modal or its child). A context menu opened over the
    /// selection leaves it, as a browser's does: drawn, read and copied while the menu's open,
    /// for its items to act on. A dialog's modal still takes it.
    pub(crate) fn selection_live(&self, path: &str) -> Option<usize> {
        self.tree.find_path(path, |i| !self.subtree_exiting(i) && self.selection_allowed(i))
    }

    /// Node `i` takes part in the text selection: `allowed`, or only behind an open menu (as
    /// `selection_live`), so a selection across a group's texts is drawn, read and copied whole.
    pub(crate) fn selection_allowed(&self, i: usize) -> bool {
        self.allowed(i) || (self.tree.nodes.get(i).is_some_and(|n| !n.inert()) && self.blocked_only_by_menu_modal(i))
    }

    pub(crate) fn virtual_list_allowed(&self, list_path: &str) -> bool {
        self.selection_live(list_path).is_some()
            && !self.commit.virtuals.get(list_path).is_some_and(|v| v.selection.scope.inert)
    }

    #[track_caller]
    pub(crate) fn offscreen_text(&self, vi: usize, ti: usize) -> &OffscreenText {
        &self.commit.virtuals.iter().nth(vi).unwrap().1.selection.pins.texts()[ti]
    }

    #[track_caller]
    pub(crate) fn end_path(&self, end: EndRef) -> &str {
        match end {
            EndRef::Mounted(i) => &self.tree.nodes[i].path,
            EndRef::Offscreen(vi, ti) => &self.offscreen_text(vi, ti).path,
        }
    }

    #[track_caller]
    pub(crate) fn end_content(&self, end: EndRef) -> &str {
        match end {
            EndRef::Mounted(i) => self.content_of(i),
            EndRef::Offscreen(vi, ti) => self.offscreen_text(vi, ti).spec.content_str(),
        }
    }

    #[track_caller]
    pub(crate) fn end_group_path(&self, end: EndRef) -> Option<&str> {
        match end {
            EndRef::Mounted(i) => self.group_of(i).map(|g| self.tree.nodes[g].path.as_str()),
            EndRef::Offscreen(vi, ti) => self.offscreen_text(vi, ti).group_path.as_deref(),
        }
    }

    pub(crate) fn end_same_group(&self, a: EndRef, b: EndRef) -> bool {
        self.end_group_path(a).is_some_and(|ga| self.end_group_path(b) == Some(ga))
    }

    /// Canonical pre-order key `(list_or_node_slot, row_index, in_row_order)` for any mounted or
    /// offscreen selectable text.
    pub(crate) fn tree_order(&self, end: EndRef) -> (usize, usize, usize) {
        match end {
            EndRef::Offscreen(vi, ti) => {
                let t = self.offscreen_text(vi, ti);
                let list_node = self.selection_live(&t.list_path).unwrap_or(0);
                let row_index = self.commit.virtuals.get(&t.list_path)
                    .and_then(|v| v.index_of(&t.row_key))
                    .unwrap_or(t.row_index);
                (list_node * 2 + 1, row_index, t.order_in_row)
            }
            EndRef::Mounted(i) => {
                let mut cur = i;
                while let Some(p) = self.tree.nodes[cur].parent() {
                    if let Some(v) = self.commit.virtuals.get(self.tree.nodes[p].path.as_str()) {
                        let row_index = self.tree.nodes[cur].key.as_deref()
                            .and_then(|k| v.index_of(k))
                            .unwrap_or(0);
                        return (p * 2 + 1, row_index, i);
                    }
                    cur = p;
                }
                (i * 2, 0, 0)
            }
        }
    }

    /// Virtual-list row identity of `end`, if `end` lies inside a virtual list.
    pub(crate) fn virtual_end_of(&self, end: EndRef, offset: usize) -> Option<VirtualEnd> {
        match end {
            EndRef::Offscreen(vi, ti) => {
                let t = self.offscreen_text(vi, ti);
                let row_index = self.commit.virtuals.get(&t.list_path)
                    .and_then(|v| v.index_of(&t.row_key))
                    .unwrap_or(t.row_index);
                Some(VirtualEnd {
                    list_path: t.list_path.clone(),
                    row_key: t.row_key.clone(),
                    row_index,
                    rel_path: t.rel_path.clone(),
                    offset,
                })
            }
            EndRef::Mounted(i) => {
                let mut cur = i;
                while let Some(p) = self.tree.nodes[cur].parent() {
                    if let Some(v) = self.commit.virtuals.get(self.tree.nodes[p].path.as_str()) {
                        let row_key = self.tree.nodes[cur].key.clone()?;
                        let row_index = v.index_of(&row_key)?;
                        let row_path = &self.tree.nodes[cur].path;
                        let rel_path = if i == cur {
                            String::new()
                        } else {
                            self.tree.nodes[i].path.strip_prefix(row_path.as_str())?.strip_prefix('/')?.to_owned()
                        };
                        return Some(VirtualEnd {
                            list_path: self.tree.nodes[p].path.to_string(),
                            row_key: row_key.to_string(),
                            row_index,
                            rel_path,
                            offset,
                        });
                    }
                    cur = p;
                }
                None
            }
        }
    }

    pub(crate) fn resolve_end(&self, path: &str, v_end: Option<&VirtualEnd>) -> Option<EndRef> {
        if let Some(end) = v_end && let Some(r) = self.resolve_virtual_end(end) {
            return Some(r);
        }
        if let Some(i) = self.selection_live(path).filter(|&i| self.is_selectable(i)) {
            return Some(EndRef::Mounted(i));
        }
        for (vi, (list_path, v)) in self.commit.virtuals.iter().enumerate() {
            if !self.virtual_list_allowed(list_path) {
                continue;
            }
            for (ti, t) in v.selection.pins.texts().iter().enumerate() {
                if t.path == path && v.index_of(&t.row_key).is_some_and(|r| !v.is_mounted(r)) {
                    return Some(EndRef::Offscreen(vi, ti));
                }
            }
        }
        None
    }

    fn resolve_virtual_end(&self, end: &VirtualEnd) -> Option<EndRef> {
        for (vi, (list_path, v)) in self.commit.virtuals.iter().enumerate() {
            if list_path != &end.list_path || !self.virtual_list_allowed(list_path) {
                continue;
            }
            let row_idx = v.index_of(&end.row_key)?;
            if v.is_mounted(row_idx) {
                let full = end.full_path();
                return self.selection_live(&full).filter(|&i| self.is_selectable(i)).map(EndRef::Mounted);
            }
            for (ti, t) in v.selection.pins.texts().iter().enumerate() {
                if t.row_key == end.row_key && t.rel_path == end.rel_path {
                    return Some(EndRef::Offscreen(vi, ti));
                }
            }
        }
        None
    }

    pub(crate) fn selection_holder_end(&self) -> Option<EndRef> {
        let sel = self.edit.selectable.phase.selection()?;
        let h = self.resolve_end(&sel.path, sel.anchor_end.as_ref())?;
        let upto = match &sel.far {
            None => sel.anchor.max(sel.focus).max(sel.origin.1),
            Some(far)
                if self.resolve_end(&far.path, far.end.as_ref())
                    .is_some_and(|f| self.tree_order(f) > self.tree_order(h)) =>
            {
                sel.content.len()
            }
            Some(_) => sel.anchor.max(sel.origin.1),
        };
        kept(&sel.content, self.end_content(h), upto).then_some(h)
    }

    pub(crate) fn focus_holder_end(&self, holder: EndRef) -> Option<EndRef> {
        let sel = self.edit.selectable.phase.selection()?;
        let Some(far) = &sel.far else { return Some(holder) };
        let f = self.resolve_end(&far.path, far.end.as_ref())?;
        let upto = if self.tree_order(f) > self.tree_order(holder) { sel.focus } else { far.content.len() };
        (self.end_same_group(f, holder) && kept(&far.content, self.end_content(f), upto)).then_some(f)
    }

    /// Updates the selection's `anchor_end` and far `end`, and each list's pins.
    pub(crate) fn sync_selection_pins(&mut self) {
        let Some(sel) = self.edit.selectable.phase.selection().filter(|s| !s.host_owned) else {
            // Empty or host-owned (symbolic unmounted endpoints are never pinned per commit).
            self.edit.selectable.mounted_between.clear();
            for v in self.commit.virtuals.values_mut() {
                v.selection.pins.sync(PinsEvent::Clear);
                v.retain_row_reads();
            }
            return;
        };
        let (anchor, focus, far) = (sel.anchor, sel.focus, sel.far.is_some());
        let ends = self.selection_holder_end().map(|h| {
            let focus_end = if far { self.focus_holder_end(h).and_then(|f| self.virtual_end_of(f, focus)) } else { None };
            (self.virtual_end_of(h, anchor), focus_end)
        });
        let Some(sel) = self.edit.selectable.phase.selection_mut() else { return };
        if let Some((anchor_end, focus_end)) = ends {
            sel.anchor_end = anchor_end;
            if let Some(far) = &mut sel.far { far.end = focus_end; }
        }
        let a_end = sel.anchor_end.clone();
        let f_end = sel.far.as_ref().and_then(|f| f.end.clone());
        for (list_path, v) in &mut self.commit.virtuals {
            let anchor = a_end.as_ref().filter(|a| &a.list_path == list_path).map(|a| a.row_key.as_str());
            let focus = f_end.as_ref().filter(|f| &f.list_path == list_path).map(|f| f.row_key.as_str());
            v.selection.pins.sync(PinsEvent::Select { anchor, focus });
            v.retain_row_reads();
        }
    }

    /// Whether `h` and `f` span across virtual rows (either between different rows of a virtual
    /// list, or between an element outside the virtual list and a row inside or past it).
    fn is_cross_row_virtual(&self, h: EndRef, f: EndRef) -> Option<(String, usize, usize)> {
        let (first, last) = if self.tree_order(h) <= self.tree_order(f) { (h, f) } else { (f, h) };
        let va = self.virtual_end_of(first, 0);
        let vb = self.virtual_end_of(last, 0);
        match (va, vb) {
            (Some(a), Some(b)) => {
                (a.list_path == b.list_path && a.row_index != b.row_index)
                    .then(|| (a.list_path, a.row_index.min(b.row_index), a.row_index.max(b.row_index)))
            }
            (Some(a), None) => {
                let v = self.commit.virtuals.get(&a.list_path)?;
                (!v.keys.is_empty()).then(|| (a.list_path, a.row_index, v.keys.len() - 1))
            }
            (None, Some(b)) => Some((b.list_path, 0, b.row_index)),
            (None, None) => {
                let (first_ord, last_ord) = (self.tree_order(first), self.tree_order(last));
                self.commit.virtuals.iter().find_map(|(lp, v)| {
                    if v.keys.is_empty() { return None; }
                    let ln = self.live(lp)?;
                    let list_ord = (ln * 2 + 1, 0, 0);
                    (first_ord < list_ord && last_ord > list_ord)
                        .then(|| (lp.clone(), 0, v.keys.len() - 1))
                })
            }
        }
    }

    fn mounted_row_hash(&self, list_path: &str, row_key: &str, g_path: &str) -> Option<u64> {
        let list_node = self.live(list_path)?;
        let row_path = crate::runtime::flatten::node_path(list_path, Some(row_key), 0);
        let row_node = self.tree.direct_child_by_path(list_node, self.tree.nodes.len(), &row_path)?;
        let mut hasher = rustc_hash::FxHasher::default();
        for j in (row_node..self.tree.nodes.len()).take_while(|&j| self.tree.is_descendant(j, row_node)) {
            if self.is_selectable(j)
                && !self.subtree_exiting(j)
                && self.allowed(j)
                && self.group_of(j).is_some_and(|g| self.tree.nodes[g].path == g_path)
            {
                (&self.tree.nodes[j].path, self.content_of(j)).hash(&mut hasher);
            }
        }
        Some(hasher.finish())
    }

    pub(crate) fn between_hash_ends(&self, h: EndRef, f: EndRef) -> u64 {
        let mut hasher = rustc_hash::FxHasher::default();
        let Some(g_path) = self.end_group_path(h).filter(|_| h != f) else {
            return hasher.finish();
        };
        let (first, last) = if self.tree_order(h) < self.tree_order(f) { (h, f) } else { (f, h) };
        if let Some((list_path, r0, r1)) = self.is_cross_row_virtual(first, last) {
            if let Some(g) = self.live(g_path) && let Some(ln) = self.live(&list_path) {
                let (first_ord, last_ord) = (self.tree_order(first), self.tree_order(last));
                for j in (g + 1..self.tree.nodes.len()).filter(|&j| !self.tree.is_descendant(j, ln) && self.member(j, g)) {
                    let ord = self.tree_order(EndRef::Mounted(j));
                    if ord > first_ord && ord < last_ord {
                        (&self.tree.nodes[j].path, self.content_of(j)).hash(&mut hasher);
                    }
                }
            }
            if let Some(v) = self.commit.virtuals.get(&list_path) && r1 < v.keys.len() {
                v.keys[r0..=r1].hash(&mut hasher);
            }
            if let Some(rev) = self.virtual_document_copy_revision_for(first, last) {
                (true, rev).hash(&mut hasher);
            }
            return hasher.finish();
        }
        match (first, last) {
            (EndRef::Mounted(i0), EndRef::Mounted(i1)) => {
                if let Some(g) = self.group_of(i0) {
                    for j in (i0 + 1..i1).filter(|&j| self.member(j, g)) {
                        (&self.tree.nodes[j].path, self.content_of(j)).hash(&mut hasher);
                    }
                }
            }
            (EndRef::Offscreen(vi0, ti0), EndRef::Offscreen(vi1, ti1)) if vi0 == vi1 => {
                let (_, v) = self.commit.virtuals.iter().nth(vi0).unwrap();
                let texts = v.selection.pins.texts();
                let row_key = &texts[ti0].row_key;
                let (o0, o1) = (texts[ti0].order_in_row, texts[ti1].order_in_row);
                for t in texts {
                    if &t.row_key == row_key && t.order_in_row > o0 && t.order_in_row < o1 && t.group_path.as_deref() == Some(g_path) {
                        (&t.path, t.spec.content_str()).hash(&mut hasher);
                    }
                }
            }
            _ => {}
        }
        hasher.finish()
    }

    pub(crate) fn seal_between(&mut self) {
        self.sync_selection_pins();
        self.edit.selectable.mounted_between.clear();
        let Some((h, f)) = self.selection_holder_end().and_then(|h| Some((h, self.focus_holder_end(h)?))) else {
            if let Some(sel) = self.edit.selectable.phase.selection_mut() { sel.between = 0; }
            self.remember_pick();
            return;
        };
        let between = self.between_hash_ends(h, f);
        if let Some(sel) = self.edit.selectable.phase.selection_mut() { sel.between = between; }
        if let Some(g_path) = self.end_group_path(h).map(str::to_owned)
            && let Some((list_path, r0, r1)) = self.is_cross_row_virtual(h, f)
            && let Some(v) = self.commit.virtuals.get(&list_path)
        {
            let range = v.range.clone();
            let start = r0.saturating_add(1).max(range.start);
            let end = r1.min(range.end);
            let keys: Vec<String> = (start..end)
                .filter_map(|r| v.keys.get(r).map(|k| k.as_str().to_owned()))
                .collect();
            for key in keys {
                if let Some(hash) = self.mounted_row_hash(&list_path, &key, &g_path) {
                    self.edit.selectable.mounted_between.insert(key, hash);
                }
            }
        }
        self.sync_frozen_selection();
        self.remember_pick();
    }

    pub(crate) fn between_matches(&mut self, h: EndRef, f: EndRef) -> bool {
        let Some(sealed) = self.edit.selectable.phase.selection().filter(|s| s.far.is_some()).map(|s| s.between) else {
            return true;
        };
        if self.between_hash_ends(h, f) != sealed {
            return false;
        }
        if let Some(g_path) = self.end_group_path(h).map(str::to_owned)
            && let Some((list_path, r0, r1)) = self.is_cross_row_virtual(h, f)
            && let Some(v) = self.commit.virtuals.get(&list_path)
        {
            let range = v.range.clone();
            let start = r0.saturating_add(1).max(range.start);
            let end = r1.min(range.end);
            let keys: Vec<String> = (start..end)
                .filter_map(|r| v.keys.get(r).map(|k| k.as_str().to_owned()))
                .collect();
            for key in keys {
                if let Some(hash) = self.mounted_row_hash(&list_path, &key, &g_path) {
                    if let Some(&prev) = self.edit.selectable.mounted_between.get(&key) {
                        if prev != hash {
                            return false;
                        }
                    } else {
                        self.edit.selectable.mounted_between.insert(key, hash);
                    }
                }
            }
        }
        true
    }

    /// True when the current selection is non-empty (mounted or offscreen).
    pub(crate) fn has_nonempty_selection(&self) -> bool {
        if self.is_host_selection() { return self.has_nonempty_host_selection(); }
        let Some(h) = self.selection_holder_end() else { return false };
        let Some(f) = self.focus_holder_end(h) else { return false };
        if h == f {
            let Some(sel) = self.edit.selectable.phase.selection() else { return false };
            let (a, b) = (sel.anchor.min(sel.focus), sel.anchor.max(sel.focus));
            a < b && b <= self.end_content(h).len()
        } else {
            true
        }
    }

    /// True when the selection touches any offscreen/unbuilt virtual row.
    pub(crate) fn selection_spans_unmounted(&self) -> bool {
        if self.is_host_selection() { return self.host_selection_spans_unmounted(); }
        let Some(h) = self.selection_holder_end() else { return false };
        let Some(f) = self.focus_holder_end(h) else { return false };
        if matches!(h, EndRef::Offscreen(..)) || matches!(f, EndRef::Offscreen(..)) {
            return true;
        }
        let (EndRef::Mounted(i0), EndRef::Mounted(i1)) = (h, f) else { return true };
        if i0 == i1 {
            return false;
        }
        let (first_ord, last_ord) = (self.tree_order(EndRef::Mounted(i0.min(i1))), self.tree_order(EndRef::Mounted(i0.max(i1))));
        self.commit.virtuals.iter().any(|(list_path, v)| {
            if v.keys.is_empty() || (v.range.start == 0 && v.range.end >= v.keys.len()) {
                return false;
            }
            let Some(ln) = self.live(list_path) else { return false };
            let head_unmounted = v.range.start > 0
                && (ln * 2 + 1, 0, usize::MAX) >= first_ord
                && (ln * 2 + 1, 0, 0) <= last_ord;
            let last_r = v.keys.len() - 1;
            let tail_unmounted = v.range.end < v.keys.len()
                && (ln * 2 + 1, last_r, usize::MAX) >= first_ord
                && (ln * 2 + 1, last_r, 0) <= last_ord;
            head_unmounted || tail_unmounted
        })
    }

    /// True when any non-empty selectable group text (mounted, pinned offscreen, or inside an
    /// unmounted unpinned virtual row) lies strictly between `first` and `last` in tree order.
    /// Never builds unmounted virtual rows.
    pub(crate) fn has_selectable_text_between(
        &self,
        group: Option<usize>,
        first: EndRef,
        last: EndRef,
    ) -> bool {
        let (first_ord, last_ord) = (self.tree_order(first), self.tree_order(last));
        if first_ord >= last_ord {
            return false;
        }
        let Some(g_path) = self.end_group_path(first) else {
            return false;
        };
        if let Some(g) = group.or_else(|| self.selection_live(g_path)) {
            let g_end = self.tree.subtree_end(g);
            for j in (g + 1)..=g_end {
                if self.member(j, g) && !self.content_of(j).is_empty() {
                    let ord = self.tree_order(EndRef::Mounted(j));
                    if ord > first_ord && ord < last_ord {
                        return true;
                    }
                }
            }
        }
        for (vi, (list_path, v)) in self.commit.virtuals.iter().enumerate() {
            if !self.virtual_list_allowed(list_path) {
                continue;
            }
            for (ti, t) in v.selection.pins.texts().iter().enumerate() {
                if t.group_path.as_deref() == Some(g_path)
                    && !t.spec.content_str().is_empty()
                    && v.index_of(&t.row_key).is_some_and(|r| !v.is_mounted(r))
                {
                    let ord = self.tree_order(EndRef::Offscreen(vi, ti));
                    if ord > first_ord && ord < last_ord {
                        return true;
                    }
                }
            }
            if v.keys.is_empty()
                || v.selection.scope.selection_off
                || v.selection.scope.group_path.as_deref() != Some(g_path)
            {
                continue;
            }
            let Some(ln) = self.selection_live(list_path) else {
                continue;
            };
            let slot = ln * 2 + 1;
            if first_ord.0 > slot || last_ord.0 < slot {
                continue;
            }
            let start_r = if first_ord.0 == slot { first_ord.1.saturating_add(1) } else { 0 };
            let end_r = if last_ord.0 == slot { last_ord.1 } else { v.keys.len() }.min(v.keys.len());
            if start_r >= end_r {
                continue;
            }
            let head = start_r..end_r.min(v.range.start);
            let tail = start_r.max(v.range.end)..end_r;
            if head.chain(tail).any(|r| !v.is_mounted(r) && !v.selection.pins.has_text_row(&v.keys[r])) {
                return true;
            }
        }
        false
    }

    /// True when the active selection spans unmounted rows of at least one virtual list that opted
    /// into `El::virtual_selection_skip_eager(true)`.
    pub(crate) fn selection_skips_eager_collection(&self) -> bool {
        if !self.selection_spans_unmounted() { return false; }
        if self.is_host_selection() { return true; }
        let Some(h) = self.selection_holder_end() else { return false };
        let Some(f) = self.focus_holder_end(h) else { return false };
        for end in [h, f] {
            if let EndRef::Offscreen(vi, ti) = end
                && self.commit.virtuals.get(&self.offscreen_text(vi, ti).list_path).is_some_and(|v| v.selection.skip_eager_selection)
            {
                return true;
            }
        }
        let (o0, o1) = (self.tree_order(h), self.tree_order(f));
        let (first_ord, last_ord) = if o0 <= o1 { (o0, o1) } else { (o1, o0) };
        self.commit.virtuals.iter().any(|(list_path, v)| {
            if !v.selection.skip_eager_selection
                || v.keys.is_empty()
                || (v.range.start == 0 && v.range.end >= v.keys.len())
            {
                return false;
            }
            let Some(ln) = self.selection_live(list_path) else { return false };
            let slot = ln * 2 + 1;
            let head_unmounted = v.range.start > 0
                && (slot, 0, usize::MAX) >= first_ord
                && (slot, 0, 0) <= last_ord;
            let last_r = v.keys.len() - 1;
            let tail_unmounted = v.range.end < v.keys.len()
                && (slot, last_r, usize::MAX) >= first_ord
                && (slot, last_r, 0) <= last_ord;
            head_unmounted || tail_unmounted
        })
    }

    /// A unique live selectable node at `path`'s keyed identity when an unkeyed ancestor moved.
    fn rebound(&self, path: &str, content: &str, upto: usize) -> Option<usize> {
        let mut hits = (0..self.tree.nodes.len()).filter(|&i| {
            self.is_selectable(i) && !self.subtree_exiting(i) && self.allowed(i)
                && same_keyed_path(path, &self.tree.nodes[i].path) && kept(content, self.content_of(i), upto)
        });
        let first = hits.next()?;
        hits.next().is_none().then_some(first)
    }

    /// After a commit: drop a selection whose texts went away, stopped being selectable or
    /// changed what it selected, or whose texts between its ends changed.
    pub(crate) fn prune_text_selection(&mut self) {
        if self.is_host_selection() { self.prune_host_selection(); return; }
        if self.edit.selectable.phase.selection().is_none() { self.sync_frozen_selection(); return; }
        let mut rebind = false;
        if self.selection_holder_end().is_none()
            && let Some(sel) = self.edit.selectable.phase.selection().filter(|s| s.anchor_end.is_none())
        {
            let old_path = sel.path.clone();
            let upto = sel.anchor.max(sel.focus).max(sel.origin.1);
            if let Some(i) = self.rebound(&old_path, &sel.content, upto) {
                let old_ancs: Vec<&str> = std::iter::successors(Some(old_path.as_str()), |p| p.rsplit_once('/').map(|(a, _)| a)).collect();
                let new_ancs: Vec<usize> = std::iter::successors(Some(i), |&p| self.tree.nodes[p].parent()).collect();
                for (&old_anc, &new_anc) in old_ancs.iter().zip(&new_ancs) {
                    if let Some(v) = self.edit.sel_heard.by_path.remove(old_anc) {
                        self.edit.sel_heard.by_path.insert(self.tree.nodes[new_anc].path.to_string(), v);
                    }
                }
                if let Some(sel) = self.edit.selectable.phase.selection_mut() { sel.path = self.tree.nodes[i].path.to_string(); }
                rebind = true;
            }
        }
        if let Some(h) = self.selection_holder_end()
            && self.focus_holder_end(h).is_none()
            && let Some(sel) = self.edit.selectable.phase.selection()
            && let Some(far) = sel.far.as_ref().filter(|f| f.end.is_none())
            && let Some(j) = self.rebound(&far.path, &far.content, sel.focus)
        {
            if let Some(far) = self.edit.selectable.phase.selection_mut().and_then(|s| s.far.as_mut()) { far.path = self.tree.nodes[j].path.to_string(); }
            rebind = true;
        }
        if rebind && let Some((h, f)) = self.selection_holder_end().and_then(|h| Some((h, self.focus_holder_end(h)?))) {
            let between = self.between_hash_ends(h, f);
            if let Some(sel) = self.edit.selectable.phase.selection_mut() { sel.between = between; }
        }
        let Some((h, f)) = self.selection_holder_end().and_then(|h| Some((h, self.focus_holder_end(h)?))) else {
            self.clear_text_selection();
            return;
        };
        if !self.between_matches(h, f) {
            self.clear_text_selection();
            return;
        }
        let (h_path, h_content) = (self.end_path(h).to_owned(), self.end_content(h).to_owned());
        let far = (f != h).then(|| (self.end_path(f).to_owned(), self.end_content(f).to_owned()));
        if let Some(sel) = self.edit.selectable.phase.selection_mut() {
            if sel.path != h_path { sel.path = h_path; }
            if sel.content != h_content { sel.content = h_content; }
            if let Some((f_path, f_content)) = far && let Some(far) = &mut sel.far {
                if far.path != f_path { far.path = f_path; }
                if far.content != f_content { far.content = f_content; }
            }
        }
        self.sync_selection_pins();
        self.sync_frozen_selection();
    }

    /// Selects from the start of `first` to the end of `last` (mounted or offscreen).
    pub(crate) fn select_span_ends(&mut self, first: EndRef, last: EndRef) {
        let head = self.end_path(first).to_owned();
        let content = self.end_content(first).to_owned();
        let far = (first != last).then(|| Far::new(self.end_path(last).to_owned(), self.end_content(last).to_owned()));
        let end = far.as_ref().map_or(content.len(), |f| f.content.len());
        let origin = if far.is_some() { (0, 0) } else { (0, end) };
        let anchor_end = self.virtual_end_of(first, 0);
        let focus_end = (first != last).then(|| self.virtual_end_of(last, end)).flatten();
        let mut sel = Selection::new(head, content, (0, end), origin);
        sel.anchor_end = anchor_end;
        sel.far = far.map(|far| Far { end: focus_end, ..far });
        self.select_step(phase::Event::Select(sel));
    }
}

#[cfg(test)]
#[path = "dependency_tests.rs"]
mod dependency_tests;
