//! Virtual-row text selection: pinned ends, identity-based endpoints, and pruning.
#[path = "selection_collect.rs"]
#[doc(hidden)] pub mod collect;
#[path = "document_copy.rs"]
#[doc(hidden)] pub mod document_copy;
#[path = "incremental_copy.rs"]
#[doc(hidden)] pub mod incremental_copy;
#[path = "selection/order.rs"]
#[doc(hidden)] pub mod order;
#[path = "selection/row_walk.rs"]
#[doc(hidden)] pub mod row_walk;

use std::hash::{Hash, Hasher};
use std::ops::Range;

use super::phase::{self, Far, Selection};
use super::{SelectedText, kept, same_keyed_path, trim_uncopied};
use crate::runtime::RuntimeCore;

#[doc(hidden)] pub use order::{OrderStep, TreeOrder};
#[path = "pins.rs"]
#[doc(hidden)] pub mod pins;
#[doc(hidden)] pub use pins::{OffscreenText, Pins, PinsEvent, Scope, Source};
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub use row_walk::{collect_row_into_pins, collect_virtual_row_selection};
#[doc(hidden)] pub use row_walk::{collect_row_into_pins_with_state, collect_virtual_row_selection_with_state};

/// Maximum number of unbuilt virtual rows built on demand when copying or reading a selection.
/// Past this cap, collection stops building further unbuilt rows and returns the prefix collected
/// so far.
#[doc(hidden)] pub const MAX_VIRTUAL_COPY_ROWS: usize = 10_000;

/// Maximum number of UTF-8 bytes collected when copying or reading a selection across unbuilt
/// virtual rows (4 MiB). Past this cap, collection stops and truncates on a character boundary.
#[doc(hidden)] pub const MAX_VIRTUAL_COPY_BYTES: usize = 4 * 1024 * 1024;

#[doc(hidden)] pub use rune_el::runtime::virtual_selection_host::VirtualEnd;

/// A resolved selection endpoint: either a mounted node index in `Runtime::nodes` or an offscreen
/// text `(virtual_list_iter_index, text_index)` in `PinnedSelection::texts`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum EndRef {
    Mounted(usize),
    Offscreen(usize, usize),
}

#[doc(hidden)] pub fn offscreen_piece(t: &OffscreenText, range: Range<usize>, base: Option<&str>) -> SelectedText {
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
    #[doc(hidden)] pub fn selection_live(&self, path: &str) -> Option<usize> {
        self.tree.find_path(path, |i| !self.subtree_exiting(i) && self.selection_allowed(i))
    }

    /// Node `i` takes part in the text selection: `allowed`, or only behind an open menu (as
    /// `selection_live`), so a selection across a group's texts is drawn, read and copied whole.
    #[doc(hidden)] pub fn selection_allowed(&self, i: usize) -> bool {
        self.allowed(i) || (self.tree.get_node(i).is_some_and(|n| !n.inert()) && self.blocked_only_by_menu_modal(i))
    }

    #[doc(hidden)] pub fn virtual_list_allowed(&self, list_path: &str) -> bool {
        self.selection_live(list_path).is_some()
            && !self.commit.virtuals.get(list_path).is_some_and(|v| v.selection.scope.inert)
    }

    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    #[doc(hidden)] pub fn offscreen_text(&self, vi: usize, ti: usize) -> &OffscreenText {
        &self.commit.virtuals.iter().nth(vi).unwrap().1.selection.pins.texts()[ti]
    }

    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    #[doc(hidden)] pub fn end_path(&self, end: EndRef) -> &str {
        match end {
            EndRef::Mounted(i) => &self.tree.node(i).path,
            EndRef::Offscreen(vi, ti) => &self.offscreen_text(vi, ti).path,
        }
    }

    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    #[doc(hidden)] pub fn end_content(&self, end: EndRef) -> &str {
        match end {
            EndRef::Mounted(i) => self.content_of(i),
            EndRef::Offscreen(vi, ti) => self.offscreen_text(vi, ti).spec.content_str(),
        }
    }

    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    #[doc(hidden)] pub fn end_group_path(&self, end: EndRef) -> Option<&str> {
        match end {
            EndRef::Mounted(i) => self.group_of(i).map(|g| self.tree.node(g).path.as_str()),
            EndRef::Offscreen(vi, ti) => self.offscreen_text(vi, ti).group_path.as_deref(),
        }
    }

    #[doc(hidden)] pub fn end_same_group(&self, a: EndRef, b: EndRef) -> bool {
        self.end_group_path(a).is_some_and(|ga| self.end_group_path(b) == Some(ga))
    }

    /// Virtual-list row identity of `end`, if `end` lies inside a virtual list.
    #[doc(hidden)] pub fn virtual_end_of(&self, end: EndRef, offset: usize) -> Option<VirtualEnd> {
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
                while let Some(p) = self.tree.node(cur).parent() {
                    if let Some(v) = self.commit.virtuals.get(self.tree.node(p).path.as_str()) {
                        let row_key = self.tree.node(cur).key.as_deref()?;
                        let row_index = v.index_of(row_key)?;
                        let row_path = &self.tree.node(cur).path;
                        let rel_path = if i == cur {
                            String::new()
                        } else {
                            self.tree.node(i).path.strip_prefix(row_path.as_str())?.strip_prefix('/')?.to_owned()
                        };
                        return Some(VirtualEnd {
                            list_path: self.tree.node(p).path.to_string(),
                            row_key: row_key.to_owned(),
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

    #[doc(hidden)] pub fn resolve_end(&self, path: &str, v_end: Option<&VirtualEnd>) -> Option<EndRef> {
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

    #[doc(hidden)] pub fn selection_holder_end(&self) -> Option<EndRef> {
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

    #[doc(hidden)] pub fn focus_holder_end(&self, holder: EndRef) -> Option<EndRef> {
        let sel = self.edit.selectable.phase.selection()?;
        let Some(far) = &sel.far else { return Some(holder) };
        let f = self.resolve_end(&far.path, far.end.as_ref())?;
        let upto = if self.tree_order(f) > self.tree_order(holder) { sel.focus } else { far.content.len() };
        (self.end_same_group(f, holder) && kept(&far.content, self.end_content(f), upto)).then_some(f)
    }

    /// Updates the selection's `anchor_end` and far `end`, and each list's pins.
    #[doc(hidden)] pub fn sync_selection_pins(&mut self) {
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
            let anchor = a_end.as_ref().and_then(|a| pin_row_key(a, list_path, v)).map(str::to_owned);
            let focus = f_end.as_ref().and_then(|f| pin_row_key(f, list_path, v)).map(str::to_owned);
            v.selection.pins.sync(PinsEvent::Select {
                anchor: anchor.as_deref(),
                focus: focus.as_deref(),
            });
            v.retain_row_reads();
        }
    }

    fn mounted_row_hash(&self, list_path: &str, row_key: &str, g_path: &str) -> Option<u64> {
        let list_node = self.live(list_path)?;
        let row_path = crate::runtime::flatten::node_path(list_path, Some(row_key), 0);
        let row_node = self.tree.children(list_node).find(|&c| self.tree.node(c).path == row_path && !self.subtree_exiting(c))?;
        let mut hasher = rune_core::fx::FxHasher::default();
        for j in self.tree.walk_preorder(row_node) {
            if self.is_selectable(j)
                && !self.subtree_exiting(j)
                && self.allowed(j)
                && self.group_of(j).is_some_and(|g| self.tree.node(g).path == g_path)
            {
                (&self.tree.node(j).path, self.content_of(j)).hash(&mut hasher);
            }
        }
        Some(hasher.finish())
    }

    #[doc(hidden)] pub fn seal_between(&mut self) {
        self.sync_selection_pins();
        self.edit.selectable.mounted_between.clear();
        let Some((h, f)) = self.selection_holder_end().and_then(|h| Some((h, self.focus_holder_end(h)?))) else {
            if let Some(sel) = self.edit.selectable.phase.selection_mut() { sel.between = 0; }
            self.remember_pick();
            return;
        };
        let between = self.between_hash_ends(h, f);
        if let Some(sel) = self.edit.selectable.phase.selection_mut() { sel.between = between; }
        if let Some(g_path) = self.end_group_path(h).map(str::to_owned) {
            let (oh, of) = (self.tree_order(h), self.tree_order(f));
            let (first_ord, last_ord) = if oh <= of { (oh, of) } else { (of, oh) };
            let crossed = self.top_level_crossed_virtuals(&first_ord, &last_ord);
            let multi = crossed.len() > 1;
            for (list_path, _, r0, r1) in crossed {
                let Some(v) = self.commit.virtuals.get(&list_path) else { continue };
                let range = v.range.clone();
                let start = r0.saturating_add(1).max(range.start);
                let end = r1.min(range.end);
                let keys: Vec<String> = (start..end)
                    .filter(|&r| v.is_mounted(r))
                    .filter_map(|r| v.keys.get(r).map(|k| k.as_str().to_owned()))
                    .collect();
                for key in keys {
                    if let Some(hash) = self.mounted_row_hash(&list_path, &key, &g_path) {
                        let map_key = if multi { format!("{list_path}/{key}") } else { key };
                        self.edit.selectable.mounted_between.insert(map_key, hash);
                    }
                }
            }
        }
        self.sync_frozen_selection();
        self.remember_pick();
    }

    #[doc(hidden)] pub fn between_matches(&mut self, h: EndRef, f: EndRef) -> bool {
        let Some(sealed) = self.edit.selectable.phase.selection().filter(|s| s.far.is_some()).map(|s| s.between) else {
            return true;
        };
        if self.between_hash_ends(h, f) != sealed {
            return false;
        }
        if let Some(g_path) = self.end_group_path(h).map(str::to_owned) {
            let (oh, of) = (self.tree_order(h), self.tree_order(f));
            let (first_ord, last_ord) = if oh <= of { (oh, of) } else { (of, oh) };
            let crossed = self.top_level_crossed_virtuals(&first_ord, &last_ord);
            let multi = crossed.len() > 1;
            for (list_path, _, r0, r1) in crossed {
                let Some(v) = self.commit.virtuals.get(&list_path) else { continue };
                let range = v.range.clone();
                let start = r0.saturating_add(1).max(range.start);
                let end = r1.min(range.end);
                let keys: Vec<String> = (start..end)
                    .filter(|&r| v.is_mounted(r))
                    .filter_map(|r| v.keys.get(r).map(|k| k.as_str().to_owned()))
                    .collect();
                for key in keys {
                    if let Some(hash) = self.mounted_row_hash(&list_path, &key, &g_path) {
                        let map_key = if multi { format!("{list_path}/{key}") } else { key };
                        if let Some(&prev) = self.edit.selectable.mounted_between.get(&map_key) {
                            if prev != hash {
                                return false;
                            }
                        } else {
                            self.edit.selectable.mounted_between.insert(map_key, hash);
                        }
                    }
                }
            }
        }
        true
    }

    /// True when the current selection is non-empty (mounted or offscreen).
    #[doc(hidden)] pub fn has_nonempty_selection(&self) -> bool {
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
    #[doc(hidden)] pub fn selection_spans_unmounted(&self) -> bool {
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
        let (o0, o1) = (self.tree_order(EndRef::Mounted(i0)), self.tree_order(EndRef::Mounted(i1)));
        let (first_ord, last_ord) = if o0 <= o1 { (o0, o1) } else { (o1, o0) };
        self.commit.virtuals.iter().any(|(list_path, v)| {
            if v.logical_item_count() == 0 || (v.range.start == 0 && v.range.end >= v.logical_item_count() && !v.is_col_windowed()) {
                return false;
            }
            let Some(ln) = self.selection_live(list_path) else { return false };
            let Some((r0, r1)) = self.list_row_span_in_range(ln, v, &first_ord, &last_ord) else {
                return false;
            };
            span_has_unmounted(v, r0, r1)
        })
    }

    /// True when any non-empty selectable group text (mounted, pinned offscreen, or inside an
    /// unmounted unpinned virtual row) lies strictly between `first` and `last` in tree order.
    /// Never builds unmounted virtual rows.
    #[doc(hidden)] pub fn has_selectable_text_between(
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
            for j in self.tree.walk_preorder(g).skip(1) {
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
            if v.logical_item_count() == 0
                || v.selection.scope.selection_off
                || v.selection.scope.group_path.as_deref() != Some(g_path)
            {
                continue;
            }
            let Some(ln) = self.selection_live(list_path) else {
                continue;
            };
            let Some((r0, r1)) = self.list_row_span_in_range(ln, v, &first_ord, &last_ord) else {
                continue;
            };
            let start_r = if self.ord_in_list(&first_ord, ln) { r0.saturating_add(1) } else { r0 };
            let raw_end_r = if self.ord_in_list(&last_ord, ln) { r1 } else { r1.saturating_add(1) };
            if raw_end_r > v.keys.len() && start_r < raw_end_r {
                return true;
            }
            let end_r = raw_end_r.min(v.keys.len());
            if start_r >= end_r {
                continue;
            }
            let has_unmounted = if v.is_col_windowed() {
                (start_r..end_r).any(|r| !v.is_mounted(r) && !v.selection.pins.has_text_row(&v.keys[r]))
            } else {
                let head = start_r..end_r.min(v.range.start);
                let tail = start_r.max(v.range.end)..end_r;
                head.chain(tail).any(|r| !v.is_mounted(r) && !v.selection.pins.has_text_row(&v.keys[r]))
            };
            if has_unmounted {
                return true;
            }
        }
        false
    }

    /// True when the active selection spans unmounted rows of at least one virtual list that opted
    /// into `El::virtual_selection_skip_eager(true)`.
    #[doc(hidden)] pub fn selection_skips_eager_collection(&self) -> bool {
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
                || v.logical_item_count() == 0
                || (v.range.start == 0 && v.range.end >= v.logical_item_count() && !v.is_col_windowed())
            {
                return false;
            }
            let Some(ln) = self.selection_live(list_path) else { return false };
            let Some((r0, r1)) = self.list_row_span_in_range(ln, v, &first_ord, &last_ord) else {
                return false;
            };
            span_has_unmounted(v, r0, r1)
        })
    }

    /// A unique live selectable node at `path`'s keyed identity when an unkeyed ancestor moved.
    fn rebound(&self, path: &str, content: &str, upto: usize) -> Option<usize> {
        let mut hits = self.tree.walk_present().filter(|&i| {
            self.is_selectable(i) && !self.subtree_exiting(i) && self.allowed(i)
                && same_keyed_path(path, &self.tree.node(i).path) && kept(content, self.content_of(i), upto)
        });
        let first = hits.next()?;
        hits.next().is_none().then_some(first)
    }

    /// After a commit: drop a selection whose texts went away, stopped being selectable or
    /// changed what it selected, or whose texts between its ends changed.
    #[doc(hidden)] pub fn prune_text_selection_impl(&mut self) {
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
                let new_ancs: Vec<usize> = std::iter::successors(Some(i), |&p| self.tree.node(p).parent()).collect();
                for (&old_anc, &new_anc) in old_ancs.iter().zip(&new_ancs) {
                    if let Some(v) = self.edit.sel_heard.by_path.remove(old_anc) {
                        self.edit.sel_heard.by_path.insert(self.tree.node(new_anc).path.to_string(), v);
                    }
                }
                if let Some(sel) = self.edit.selectable.phase.selection_mut() { sel.path = self.tree.node(i).path.to_string(); }
                rebind = true;
            }
        }
        if let Some(h) = self.selection_holder_end()
            && self.focus_holder_end(h).is_none()
            && let Some(sel) = self.edit.selectable.phase.selection()
            && let Some(far) = sel.far.as_ref().filter(|f| f.end.is_none())
            && let Some(j) = self.rebound(&far.path, &far.content, sel.focus)
        {
            if let Some(far) = self.edit.selectable.phase.selection_mut().and_then(|s| s.far.as_mut()) { far.path = self.tree.node(j).path.to_string(); }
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
    #[doc(hidden)] pub fn select_span_ends(&mut self, first: EndRef, last: EndRef) {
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

#[inline]
fn span_has_unmounted(v: &crate::el::virtual_list::VirtualList, r0: usize, r1: usize) -> bool {
    if r0 == r1 {
        return !v.is_mounted(r0);
    }
    if v.is_col_windowed() {
        return r0 / v.grid_cols != r1 / v.grid_cols || !v.is_mounted(r0) || !v.is_mounted(r1);
    }
    if r1 >= v.range.end {
        return true;
    }
    if r0 >= v.range.start {
        return false;
    }
    let need_hi = r1.min(v.range.start - 1);
    let need_len = need_hi - r0 + 1;
    v.pinned_headers.len() < need_len || (r0..=need_hi).any(|r| !v.pinned_headers.contains(r))
}

/// Returns the row key of `end` inside `list_path` — either directly when `end.list_path == list_path`,
/// or the enclosing outer row key when `end` lives inside a nested virtual list under `list_path`.
fn pin_row_key<'a>(
    end: &'a VirtualEnd,
    list_path: &str,
    v: &'a crate::el::virtual_list::VirtualList,
) -> Option<&'a str> {
    if end.list_path == list_path {
        return Some(end.row_key.as_str());
    }
    let rest = end.list_path.strip_prefix(list_path)?.strip_prefix('/')?;
    let seg = rest.split_once('/').map_or(rest, |(head, _)| head);
    if let Some(i) = v.index_of(seg) {
        return Some(v.keys[i].as_str());
    }
    let decoded = crate::runtime::commit::path::decode_key_segment(seg)?;
    let i = v.index_of(&decoded)?;
    Some(v.keys[i].as_str())
}
