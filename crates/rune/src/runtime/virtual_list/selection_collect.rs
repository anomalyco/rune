//! On-demand unbuilt virtual-row building, copy collection, ⌘A span resolution, and programmatic
//! selection requests on unbuilt rows.
use super::{
    EndRef, MAX_VIRTUAL_COPY_BYTES, MAX_VIRTUAL_COPY_ROWS, OffscreenText, PinsEvent, Source,
    collect_virtual_row_selection, offscreen_piece,
};
use crate::el::{SelectRequest, SelectionCopy};
use crate::runtime::selectable::phase::{self, Selection};
use crate::runtime::selectable::{CopyJoin, SelectedText, TextSelection, floor_boundary};
use crate::runtime::types::TreeState;
use crate::runtime::{RuntimeCore, ViewDriver};

impl TreeState {
    /// Nearest `selection_copy` provider ancestor covering both `n0` and `n1`.
    pub(in crate::runtime::selection) fn selection_copy_provider(&self, n0: usize, n1: usize) -> Option<(usize, SelectionCopy)> {
        let p = std::iter::successors(Some(n0), |&p| self.nodes[p].parent())
            .find(|&p| self.nodes[p].handlers.selection_copy.is_some() && self.is_descendant(n1, p))?;
        Some((p, self.nodes[p].handlers.selection_copy.clone()?))
    }
}

impl RuntimeCore {
    /// [`RuntimeCore::copy_content`] for a selection reaching unbuilt rows: its provider's text and
    /// its HTML when it has `selection_copy_html`, else the drawn HTML as before.
    pub(crate) fn copy_virtual_content(&self, app: &dyn ViewDriver) -> Option<(String, Option<String>)> {
        let h = self.selection_holder_end()?;
        let f = self.focus_holder_end(h)?;
        let node_for = |e: EndRef| match e {
            EndRef::Mounted(i) => Some(i),
            EndRef::Offscreen(vi, ti) => self.selection_live(&self.offscreen_text(vi, ti).list_path),
        };
        let (n0, n1) = (node_for(h)?, node_for(f)?);
        if let Some((p, copy_fn)) = self.tree.selection_copy_provider(n0, n1) {
            let sel = self.collect_virtual_selection(app, Some(p))?;
            if let Some(text) = copy_fn(&sel) {
                let html = match self.tree.nodes[p].handlers.selection_copy_html.clone() {
                    Some(h) => h(&sel),
                    None => self.copy_html(),
                };
                return Some((text, html));
            }
            return Some((sel.text, self.copy_html()));
        }
        self.collect_virtual_selection(app, None).map(|s| (s.text, self.copy_html()))
    }

    /// Builds an unmounted row `r` of `list_path` on demand (view only, no layout/mount/GPU) and
    /// collects its selectable texts.
    pub(in crate::runtime::selection) fn build_unmounted_row(
        &self,
        app: &dyn ViewDriver,
        list_path: &str,
        r: usize,
        texts: &mut Vec<OffscreenText>,
        providers: &mut Vec<(String, SelectionCopy)>,
    ) {
        let Some(v) = self.commit.virtuals.get(list_path) else { return };
        let Some(key) = v.keys.get(r) else { return };
        let (group_path, inert, off, freeze, in_secure) = (
            v.selection.scope.group_path.as_deref(),
            v.selection.scope.inert,
            v.selection.scope.selection_off,
            v.selection.scope.freeze_while_selected,
            v.selection.scope.in_secure,
        );
        let before = texts.len();
        match v.selection.pins.source() {
            Some(Source::Rebuild(rows)) => {
                let state = app.states_ref();
                let mut row = rows.build_row_unrecorded(state, r).key(key.as_str());
                if !crate::input::key_diagnostics::clean(&row) {
                    let _ = crate::input::key_diagnostics::repair_at(&mut row, &[list_path, "/", key.as_str()].concat());
                }
                collect_virtual_row_selection(&row, list_path, key, r, group_path, inert, off, texts, providers);
                crate::runtime::selectable::freeze::apply_frozen_offscreen(&row, list_path, key, freeze, in_secure, &self.edit.selectable.frozen_texts, &mut texts[before..]);
            }
            Some(Source::Stored) => {
                if let Some(row) = v.selection.stored.get(&r) {
                    collect_virtual_row_selection(row, list_path, key, r, group_path, inert, off, texts, providers);
                    crate::runtime::selectable::freeze::apply_frozen_offscreen(row, list_path, key, freeze, in_secure, &self.edit.selectable.frozen_texts, &mut texts[before..]);
                }
            }
            // Before the list's first commit there is nothing to build a row from, as dev's
            // default `Source::Stored` with an empty map had.
            None => {}
        }
    }

    /// Pins row `r` of `list_path` and ensures its offscreen texts are kept.
    pub(crate) fn pin_offscreen_row(&mut self, app: &dyn ViewDriver, list_path: &str, r: usize) {
        let Some(v) = self.commit.virtuals.get(list_path) else { return };
        if v.range.contains(&r) || r >= v.keys.len() {
            return;
        }
        let row_key = v.keys[r].as_str().to_owned();
        let already = v.selection.pins.has_text_row(&row_key);
        let (mut texts, mut providers) = (Vec::new(), Vec::new());
        if !already {
            let mut build = || self.build_unmounted_row(app, list_path, r, &mut texts, &mut providers);
            match v.selection.pins.source().and_then(|s| s.rebuild()) {
                Some(rows) => rows.record_row(r, build),
                None => build(),
            }
        }
        if let Some(v) = self.commit.virtuals.get_mut(list_path) {
            v.selection.pins.sync(PinsEvent::Pin { key: row_key, texts, providers });
        }
    }

    /// Collects the full [`TextSelection`] when the selection touches offscreen or unbuilt rows,
    /// bounded by [`MAX_VIRTUAL_COPY_ROWS`] and [`MAX_VIRTUAL_COPY_BYTES`].
    pub(crate) fn collect_virtual_selection(&self, app: &dyn ViewDriver, base: Option<usize>) -> Option<TextSelection> {
        let h = self.selection_holder_end()?;
        let f = self.focus_holder_end(h)?;
        let sel = self.edit.selectable.phase.selection()?;
        let base_path = base.map(|b| self.tree.nodes[b].path.as_str());

        if h == f {
            let (a, b) = (sel.anchor.min(sel.focus), sel.anchor.max(sel.focus));
            return match h {
                EndRef::Mounted(i) => {
                    if a >= b || b > self.content_of(i).len() { return None; }
                    let piece = self.selected_piece(i, a..b, base);
                    let text = piece.text().to_owned();
                    Some(TextSelection { texts: vec![piece], text, backward: self.selection_backward(), truncated: false })
                }
                EndRef::Offscreen(vi, ti) => {
                    let t = self.offscreen_text(vi, ti);
                    if a >= b || b > t.spec.content_str().len() { return None; }
                    let piece = offscreen_piece(t, a..b, base_path);
                    let text = piece.text().to_owned();
                    Some(TextSelection { texts: vec![piece], text, backward: self.selection_backward(), truncated: false })
                }
            };
        }

        let ((first_end, first_byte), (last_end, last_byte)) = if self.tree_order(h) < self.tree_order(f) {
            ((h, sel.anchor), (f, sel.focus))
        } else {
            ((f, sel.focus), (h, sel.anchor))
        };
        let (first_ord, last_ord) = (self.tree_order(first_end), self.tree_order(last_end));
        let g_path = self.end_group_path(h)?;

        // Both ends in the same offscreen row (e.g. a row with its own `selection_group`).
        if let (EndRef::Offscreen(vi0, ti0), EndRef::Offscreen(vi1, ti1)) = (first_end, last_end)
            && vi0 == vi1
        {
            let (_, v) = self.commit.virtuals.iter().nth(vi0)?;
            let kept = v.selection.pins.texts();
            let row_key = &kept[ti0].row_key;
            if self.offscreen_text(vi1, ti1).row_key == *row_key {
                let (mut texts, mut out, mut hit_cap) = (Vec::new(), CopyJoin::default(), false);
                for (ti, t) in kept.iter().enumerate() {
                    if &t.row_key != row_key || t.group_path.as_deref() != Some(g_path) { continue; }
                    let end_ref = EndRef::Offscreen(vi0, ti);
                    let ord = self.tree_order(end_ref);
                    if ord < first_ord || ord > last_ord { continue; }
                    let len = t.spec.content_str().len();
                    let a = if end_ref == first_end { first_byte.min(len) } else { 0 };
                    let b = if end_ref == last_end { last_byte.min(len) } else { len };
                    if a >= b { continue; }
                    let piece = offscreen_piece(t, a..b, base_path);
                    let capped = out.push(&t.spec, a..b, piece.text(), t.tab_before, MAX_VIRTUAL_COPY_BYTES);
                    texts.push(piece);
                    if capped {
                        hit_cap = true;
                        break;
                    }
                }
                let text = out.finish();
                return (!text.is_empty()).then_some(TextSelection { texts, text, backward: self.selection_backward(), truncated: hit_cap });
            }
        }

        // General group selection spanning a virtual list.
        let list_path = self.virtual_end_of(first_end, 0)
            .or_else(|| self.virtual_end_of(last_end, 0))
            .map(|e| e.list_path)
            .or_else(|| {
                let g = self.live(g_path)?;
                (g..self.tree.nodes.len())
                    .take_while(|&j| self.tree.is_descendant(j, g))
                    .find_map(|j| self.commit.virtuals.contains_key(self.tree.nodes[j].path.as_str()).then(|| self.tree.nodes[j].path.to_string()))
            })?;
        let list_node = self.live(&list_path)?;
        let v = self.commit.virtuals.get(&list_path)?;
        let g = self.live(g_path)?;

        let (mut texts, mut out) = (Vec::new(), CopyJoin::default());
        let (mut unbuilt_rows, mut prev_mounted, mut hit_cap) = (0usize, None, false);

        let append_mounted = |j: usize, out: &mut CopyJoin, texts: &mut Vec<SelectedText>, prev_mounted: &mut Option<usize>| -> bool {
            let end_ref = EndRef::Mounted(j);
            let ord = self.tree_order(end_ref);
            if ord < first_ord || ord > last_ord { return false; }
            let len = self.content_of(j).len();
            let a = if end_ref == first_end { first_byte.min(len) } else { 0 };
            let b = if end_ref == last_end { last_byte.min(len) } else { len };
            if a >= b { return false; }
            let piece = self.selected_piece(j, a..b, base);
            let Some(spec) = self.tree.nodes[j].text() else { return false };
            let beside = prev_mounted.is_some_and(|p| self.beside(p, j));
            let capped = out.push(spec, a..b, piece.text(), beside, MAX_VIRTUAL_COPY_BYTES);
            texts.push(piece);
            *prev_mounted = Some(j);
            capped
        };

        // 1. Mounted group members before `list_node`.
        for j in (g + 1..list_node).filter(|&j| self.tree.is_descendant(j, g) && self.member(j, g)) {
            if append_mounted(j, &mut out, &mut texts, &mut prev_mounted) {
                hit_cap = true;
                break;
            }
        }

        // 2. Rows of the virtual list in `[row_start..=row_end]`.
        if !hit_cap && !v.keys.is_empty() {
            let row_start = self.virtual_end_of(first_end, 0)
                .filter(|e| e.list_path == list_path)
                .map_or(0, |e| e.row_index);
            let row_end = self.virtual_end_of(last_end, 0)
                .filter(|e| e.list_path == list_path)
                .map_or(v.keys.len() - 1, |e| e.row_index.min(v.keys.len() - 1));

            let list_end = self.tree.subtree_end(list_node);

            let mut built_texts = Vec::new();
            let mut ignored = Vec::new();
            let append_offscreen = |t: &OffscreenText,
                                    r: usize,
                                    first_in_row: &mut bool,
                                    out: &mut CopyJoin,
                                    texts: &mut Vec<SelectedText>|
             -> bool {
                if t.group_path.as_deref() != Some(g_path) { return false; }
                let ord = (list_node * 2 + 1, r, t.order_in_row);
                if ord < first_ord || ord > last_ord { return false; }
                let len = t.spec.content_str().len();
                let a = if ord == first_ord { first_byte.min(len) } else { 0 };
                let b = if ord == last_ord { last_byte.min(len) } else { len };
                if a >= b { return false; }
                let piece = offscreen_piece(t, a..b, base_path);
                let capped = out.push(&t.spec, a..b, piece.text(), !*first_in_row && t.tab_before, MAX_VIRTUAL_COPY_BYTES);
                texts.push(piece);
                *first_in_row = false;
                capped
            };

            for r in row_start..=row_end {
                if v.is_mounted(r) {
                    let row_path = crate::runtime::flatten::node_path(&list_path, Some(&v.keys[r]), 0);
                    let Some(row_node) = self.tree.direct_child_by_path(list_node, list_end + 1, &row_path)
                    else { continue };
                    for j in (row_node..=list_end).take_while(|&j| self.tree.is_descendant(j, row_node)).filter(|&j| self.member(j, g)) {
                        if append_mounted(j, &mut out, &mut texts, &mut prev_mounted) {
                            hit_cap = true;
                            break;
                        }
                    }
                    if hit_cap { break; }
                } else {
                    prev_mounted = None;
                    let row_key = &v.keys[r];
                    let mut first_in_row = true;
                    if v.selection.pins.has_text_row(row_key) {
                        for t in v.selection.pins.texts().iter().filter(|t| &t.row_key == row_key) {
                            if append_offscreen(t, r, &mut first_in_row, &mut out, &mut texts) {
                                hit_cap = true;
                                break;
                            }
                        }
                    } else {
                        if unbuilt_rows >= MAX_VIRTUAL_COPY_ROWS || out.text().len() >= MAX_VIRTUAL_COPY_BYTES {
                            hit_cap = true;
                            break;
                        }
                        unbuilt_rows += 1;
                        built_texts.clear();
                        ignored.clear();
                        self.build_unmounted_row(app, &list_path, r, &mut built_texts, &mut ignored);
                        for t in &built_texts {
                            if append_offscreen(t, r, &mut first_in_row, &mut out, &mut texts) {
                                hit_cap = true;
                                break;
                            }
                        }
                    }
                    if hit_cap { break; }
                }
            }

            // 3. Mounted group members after the virtual list's subtree.
            if !hit_cap {
                for j in (list_end + 1..self.tree.nodes.len()).take_while(|&j| self.tree.is_descendant(j, g)).filter(|&j| self.member(j, g)) {
                    if append_mounted(j, &mut out, &mut texts, &mut prev_mounted) {
                        hit_cap = true;
                        break;
                    }
                }
            }
        }

        let text = out.finish();
        (!text.is_empty()).then_some(TextSelection { texts, text, backward: self.selection_backward(), truncated: hit_cap })
    }

    /// Collects only already-mounted and pinned offscreen pieces of the active virtual selection
    /// without building any unmounted rows (for `El::virtual_selection_skip_eager(true)`).
    ///
    /// Runs in O(mounted + pinned) time even on huge virtual lists and sets `truncated: true`
    /// when any unmounted, unpinned row inside the selected span was skipped (or when the 4 MiB
    /// byte cap was reached).
    pub(crate) fn collect_virtual_selection_mounted_pinned(&self, base: Option<usize>) -> Option<TextSelection> {
        let h = self.selection_holder_end()?;
        let f = self.focus_holder_end(h)?;
        let sel = self.edit.selectable.phase.selection()?;
        let base_path = base.map(|b| self.tree.nodes[b].path.as_str());

        if h == f {
            let (a, b) = (sel.anchor.min(sel.focus), sel.anchor.max(sel.focus));
            return match h {
                EndRef::Mounted(i) => {
                    if a >= b || b > self.content_of(i).len() { return None; }
                    let piece = self.selected_piece(i, a..b, base);
                    let text = piece.text().to_owned();
                    Some(TextSelection { texts: vec![piece], text, backward: self.selection_backward(), truncated: false })
                }
                EndRef::Offscreen(vi, ti) => {
                    let t = self.offscreen_text(vi, ti);
                    if a >= b || b > t.spec.content_str().len() { return None; }
                    let piece = offscreen_piece(t, a..b, base_path);
                    let text = piece.text().to_owned();
                    Some(TextSelection { texts: vec![piece], text, backward: self.selection_backward(), truncated: false })
                }
            };
        }

        let ((first_end, first_byte), (last_end, last_byte)) = if self.tree_order(h) < self.tree_order(f) {
            ((h, sel.anchor), (f, sel.focus))
        } else {
            ((f, sel.focus), (h, sel.anchor))
        };
        let (first_ord, last_ord) = (self.tree_order(first_end), self.tree_order(last_end));
        let g_path = self.end_group_path(h)?;

        if let (EndRef::Offscreen(vi0, ti0), EndRef::Offscreen(vi1, ti1)) = (first_end, last_end)
            && vi0 == vi1
        {
            let (_, v) = self.commit.virtuals.iter().nth(vi0)?;
            let kept = v.selection.pins.texts();
            let row_key = &kept[ti0].row_key;
            if self.offscreen_text(vi1, ti1).row_key == *row_key {
                let (mut texts, mut out, mut byte_capped) = (Vec::new(), CopyJoin::default(), false);
                for (ti, t) in kept.iter().enumerate() {
                    if &t.row_key != row_key || t.group_path.as_deref() != Some(g_path) { continue; }
                    let end_ref = EndRef::Offscreen(vi0, ti);
                    let ord = self.tree_order(end_ref);
                    if ord < first_ord || ord > last_ord { continue; }
                    let len = t.spec.content_str().len();
                    let a = if end_ref == first_end { first_byte.min(len) } else { 0 };
                    let b = if end_ref == last_end { last_byte.min(len) } else { len };
                    if a >= b { continue; }
                    let piece = offscreen_piece(t, a..b, base_path);
                    let capped = out.push(&t.spec, a..b, piece.text(), t.tab_before, MAX_VIRTUAL_COPY_BYTES);
                    texts.push(piece);
                    if capped { byte_capped = true; break; }
                }
                let text = out.finish();
                return (!text.is_empty()).then_some(TextSelection { texts, text, backward: self.selection_backward(), truncated: byte_capped });
            }
        }

        let list_path = self.virtual_end_of(first_end, 0)
            .or_else(|| self.virtual_end_of(last_end, 0))
            .map(|e| e.list_path)
            .or_else(|| {
                let g = self.selection_live(g_path)?;
                (g..self.tree.nodes.len())
                    .take_while(|&j| self.tree.is_descendant(j, g))
                    .find_map(|j| self.commit.virtuals.contains_key(self.tree.nodes[j].path.as_str()).then(|| self.tree.nodes[j].path.to_string()))
            })?;
        let list_node = self.selection_live(&list_path)?;
        let v = self.commit.virtuals.get(&list_path)?;
        let g = self.selection_live(g_path)?;

        let (mut texts, mut out) = (Vec::new(), CopyJoin::default());
        let (mut prev_mounted, mut skipped_unbuilt, mut byte_capped) = (None, false, false);

        let append_mounted = |j: usize, out: &mut CopyJoin, texts: &mut Vec<SelectedText>, prev_mounted: &mut Option<usize>| -> bool {
            let end_ref = EndRef::Mounted(j);
            let ord = self.tree_order(end_ref);
            if ord < first_ord || ord > last_ord { return false; }
            let len = self.content_of(j).len();
            let a = if end_ref == first_end { first_byte.min(len) } else { 0 };
            let b = if end_ref == last_end { last_byte.min(len) } else { len };
            if a >= b { return false; }
            let piece = self.selected_piece(j, a..b, base);
            let Some(spec) = self.tree.nodes[j].text() else { return false };
            let beside = prev_mounted.is_some_and(|p| self.beside(p, j));
            let capped = out.push(spec, a..b, piece.text(), beside, MAX_VIRTUAL_COPY_BYTES);
            texts.push(piece);
            *prev_mounted = Some(j);
            capped
        };

        for j in (g + 1..list_node).filter(|&j| self.tree.is_descendant(j, g) && self.member(j, g)) {
            if append_mounted(j, &mut out, &mut texts, &mut prev_mounted) {
                byte_capped = true;
                break;
            }
        }

        if !byte_capped && !v.keys.is_empty() {
            let row_start = self.virtual_end_of(first_end, 0)
                .filter(|e| e.list_path == list_path)
                .map_or(0, |e| e.row_index);
            let row_end = self.virtual_end_of(last_end, 0)
                .filter(|e| e.list_path == list_path)
                .map_or(v.keys.len() - 1, |e| e.row_index.min(v.keys.len() - 1));
            let list_end = self.tree.subtree_end(list_node);

            if row_start <= row_end {
                let mut candidates: Vec<usize> = Vec::new();
                let m_start = v.range.start.max(row_start);
                let m_end = v.range.end.min(row_end.saturating_add(1));
                if m_start < m_end {
                    candidates.extend(m_start..m_end);
                }
                if let Some(ph) = v.pinned_header
                    && ph >= row_start
                    && ph <= row_end
                {
                    candidates.push(ph);
                }
                for key in v.selection.pins.rows() {
                    if let Some(idx) = v.index_of(key)
                        && idx >= row_start
                        && idx <= row_end
                    {
                        candidates.push(idx);
                    }
                }
                candidates.sort_unstable();
                candidates.dedup();
                if candidates.len() < row_end - row_start + 1 {
                    skipped_unbuilt = true;
                }
                let mut prev_r: Option<usize> = None;
                for r in candidates {
                    if prev_r.is_some_and(|pr| pr + 1 != r) {
                        prev_mounted = None;
                    }
                    prev_r = Some(r);
                    if v.is_mounted(r) {
                        let row_path = crate::runtime::flatten::node_path(&list_path, Some(&v.keys[r]), 0);
                        let Some(row_node) = self.tree.direct_child_by_path(list_node, list_end + 1, &row_path)
                        else { continue };
                        for j in (row_node..=list_end).take_while(|&j| self.tree.is_descendant(j, row_node)).filter(|&j| self.member(j, g)) {
                            if append_mounted(j, &mut out, &mut texts, &mut prev_mounted) {
                                byte_capped = true;
                                break;
                            }
                        }
                        if byte_capped { break; }
                    } else if v.selection.pins.has_text_row(&v.keys[r]) {
                        prev_mounted = None;
                        let row_key = &v.keys[r];
                        let mut first_in_row = true;
                        for t in v.selection.pins.texts().iter().filter(|t| &t.row_key == row_key) {
                            if t.group_path.as_deref() != Some(g_path) { continue; }
                            let ord = (list_node * 2 + 1, r, t.order_in_row);
                            if ord < first_ord || ord > last_ord { continue; }
                            let len = t.spec.content_str().len();
                            let a = if ord == first_ord { first_byte.min(len) } else { 0 };
                            let b = if ord == last_ord { last_byte.min(len) } else { len };
                            if a >= b { continue; }
                            let piece = offscreen_piece(t, a..b, base_path);
                            let capped = out.push(&t.spec, a..b, piece.text(), !first_in_row && t.tab_before, MAX_VIRTUAL_COPY_BYTES);
                            texts.push(piece);
                            first_in_row = false;
                            if capped { byte_capped = true; break; }
                        }
                        if byte_capped { break; }
                    } else {
                        prev_mounted = None;
                        skipped_unbuilt = true;
                    }
                }
            }

            if !byte_capped {
                for j in (list_end + 1..self.tree.nodes.len()).take_while(|&j| self.tree.is_descendant(j, g)).filter(|&j| self.member(j, g)) {
                    if append_mounted(j, &mut out, &mut texts, &mut prev_mounted) {
                        byte_capped = true;
                        break;
                    }
                }
            }
        }

        let text = out.finish();
        (!text.is_empty()).then_some(TextSelection {
            texts,
            text,
            backward: self.selection_backward(),
            truncated: skipped_unbuilt || byte_capped,
        })
    }

    /// Finds the first and last selectable texts inside mounted node `root` (including unbuilt rows
    /// of any virtual list under `root`), pinning offscreen end rows as needed.
    pub(crate) fn virtual_span_under(&mut self, app: &dyn ViewDriver, root: usize) -> Option<(EndRef, EndRef)> {
        let list_path = (root..self.tree.nodes.len())
            .take_while(|&j| self.tree.is_descendant(j, root))
            .find_map(|j| {
                self.commit.virtuals.get(self.tree.nodes[j].path.as_str())
                    .filter(|v| !v.keys.is_empty())
                    .map(|_| self.tree.nodes[j].path.to_string())
            })?;
        let list_node = self.live(&list_path)?;
        let g_path = if self.tree.nodes[root].selection_group() {
            Some(self.tree.nodes[root].path.to_string())
        } else {
            self.group_of(root).map(|g| self.tree.nodes[g].path.to_string())
        };

        // 1. Find the first selectable text under `root`.
        let first_before = (root..list_node)
            .filter(|&j| self.tree.is_descendant(j, root) && self.is_selectable(j) && !self.subtree_exiting(j) && self.selection_allowed(j))
            .find(|&j| match &g_path {
                Some(gp) => self.group_of(j).is_some_and(|g| &self.tree.nodes[g].path == gp),
                None => true,
            })
            .map(EndRef::Mounted);

        let mut first_row_pin: Option<(usize, String)> = None;
        let first_end = if let Some(e) = first_before {
            Some(e)
        } else {
            let count = self.commit.virtuals[list_path.as_str()].keys.len();
            let mut found = None;
            for r in 0..count {
                let range = self.commit.virtuals[list_path.as_str()].range.clone();
                if range.contains(&r) {
                    let row_path = crate::runtime::flatten::node_path(&list_path, Some(&self.commit.virtuals[list_path.as_str()].keys[r]), 0);
                    if let Some(j) = (list_node + 1..self.tree.nodes.len())
                        .take_while(|&j| self.tree.is_descendant(j, root))
                        .filter(|&j| {
                            (self.tree.nodes[j].path == row_path
                                || self.tree.nodes[j].path.strip_prefix(&row_path).is_some_and(|s| s.starts_with('/')))
                                && self.is_selectable(j) && !self.subtree_exiting(j) && self.selection_allowed(j)
                        })
                        .find(|&j| match &g_path {
                            Some(gp) => self.group_of(j).is_some_and(|g| &self.tree.nodes[g].path == gp),
                            None => true,
                        })
                    {
                        found = Some(EndRef::Mounted(j));
                        break;
                    }
                } else {
                    let (mut texts, mut providers) = (Vec::new(), Vec::new());
                    self.build_unmounted_row(app, &list_path, r, &mut texts, &mut providers);
                    if let Some(t) = texts.iter().find(|t| match &g_path {
                        Some(gp) => t.group_path.as_deref() == Some(gp.as_str()),
                        None => true,
                    }) {
                        first_row_pin = Some((r, t.path.clone()));
                        break;
                    }
                }
            }
            if let Some((r, path)) = first_row_pin {
                self.pin_offscreen_row(app, &list_path, r);
                found = self.resolve_end(&path, None);
            }
            found
        }?;

        let target_group = g_path.or_else(|| self.end_group_path(first_end).map(str::to_owned));
        let Some(gp) = target_group else {
            return Some((first_end, first_end));
        };

        // 2. Find the last selectable text under `root` in `gp`.
        let list_end = self.tree.subtree_end(list_node);
        let last_after = (list_end + 1..self.tree.nodes.len())
            .take_while(|&j| self.tree.is_descendant(j, root))
            .filter(|&j| {
                self.is_selectable(j) && !self.subtree_exiting(j) && self.selection_allowed(j)
                    && self.group_of(j).is_some_and(|g| self.tree.nodes[g].path == gp)
            })
            .last()
            .map(EndRef::Mounted);

        let last_end = if let Some(e) = last_after {
            e
        } else {
            let count = self.commit.virtuals[list_path.as_str()].keys.len();
            let mut last_row_pin: Option<(usize, String)> = None;
            let mut found = None;
            for r in (0..count).rev() {
                let range = self.commit.virtuals[list_path.as_str()].range.clone();
                if range.contains(&r) {
                    let row_path = crate::runtime::flatten::node_path(&list_path, Some(&self.commit.virtuals[list_path.as_str()].keys[r]), 0);
                    if let Some(j) = (list_node + 1..=list_end)
                        .filter(|&j| {
                            (self.tree.nodes[j].path == row_path
                                || self.tree.nodes[j].path.strip_prefix(&row_path).is_some_and(|s| s.starts_with('/')))
                                && self.is_selectable(j) && !self.subtree_exiting(j) && self.selection_allowed(j)
                                && self.group_of(j).is_some_and(|g| self.tree.nodes[g].path == gp)
                        })
                        .last()
                    {
                        found = Some(EndRef::Mounted(j));
                        break;
                    }
                } else {
                    let (mut texts, mut providers) = (Vec::new(), Vec::new());
                    self.build_unmounted_row(app, &list_path, r, &mut texts, &mut providers);
                    if let Some(t) = texts.iter().rev().find(|t| t.group_path.as_deref() == Some(gp.as_str())) {
                        last_row_pin = Some((r, t.path.clone()));
                        break;
                    }
                }
            }
            if let Some((r, path)) = last_row_pin {
                self.pin_offscreen_row(app, &list_path, r);
                found = self.resolve_end(&path, None);
            }
            found.unwrap_or(first_end)
        };

        let first_path = self.end_path(first_end).to_owned();
        let last_path = self.end_path(last_end).to_owned();
        Some((self.resolve_end(&first_path, None)?, self.resolve_end(&last_path, None)?))
    }

    /// Carries out a `Tx::select_text`, `select_all_text` or `clear_text_selection`.
    pub(crate) fn select_request(&mut self, app: &dyn ViewDriver, request: SelectRequest) {
        let named = |key: &str| (0..self.tree.nodes.len()).find(|&i| self.tree.nodes[i].named(key) && !self.subtree_exiting(i) && self.allowed(i));
        match request {
            SelectRequest::Clear => self.clear_text_selection(),
            SelectRequest::Range(key, range) => {
                let Some(i) = named(&key).filter(|&i| self.is_selectable(i)) else {
                    self.select_unmounted_request(app, &SelectRequest::Range(key, range));
                    return;
                };
                let content = self.content_of(i).to_owned();
                let (a, b) = (floor_boundary(&content, range.start), floor_boundary(&content, range.end.max(range.start)));
                let path = self.tree.nodes[i].path.clone();
                self.select_step(phase::Event::Select(Selection::new(path.to_string(), content, (a, b), (a, b))));
            }
            SelectRequest::All(key) => {
                let Some(i) = named(&key) else {
                    self.select_unmounted_request(app, &SelectRequest::All(key));
                    return;
                };
                if let Some((first, last)) = self.virtual_span_under(app, i) {
                    self.select_span_ends(first, last);
                    return;
                }
                if self.tree.nodes[i].selection_group() {
                    let members = self.group_texts(i);
                    if let (Some(&first), Some(&last)) = (members.first(), members.last()) {
                        self.select_span(first, last);
                        return;
                    }
                }
                let texts = || (i..self.tree.nodes.len()).take_while(|&j| self.tree.is_descendant(j, i))
                    .filter(|&j| self.is_selectable(j) && !self.subtree_exiting(j) && self.selection_allowed(j));
                let Some(first) = texts().next() else { return };
                let last = match self.group_of(first) {
                    Some(g) => texts().filter(|&j| self.group_of(j) == Some(g)).last().unwrap_or(first),
                    None => first,
                };
                self.select_span(first, last);
            }
        }
    }

    /// `select_request`, recording what an `El::on_selection_change` callback changed as already
    /// heard so it doesn't fire again on its own request.
    pub(crate) fn apply_select_request(&mut self, app: &dyn ViewDriver, request: SelectRequest, from_change: bool) {
        self.select_request(app, request);
        if from_change {
            let _ = self.selection_changes(app);
        }
    }

    /// Handles `Tx::select_text` / `Tx::select_all_text` when `selector` names an element in an
    /// unbuilt virtual row.
    pub(crate) fn select_unmounted_request(&mut self, app: &dyn ViewDriver, request: &SelectRequest) -> bool {
        let selector = match request {
            SelectRequest::Clear => return false,
            SelectRequest::Range(k, _) | SelectRequest::All(k) => k.as_str(),
        };
        let lists: Vec<String> = self.commit.virtuals.keys()
            .filter(|lp| self.virtual_list_allowed(lp))
            .cloned()
            .collect();

        for list_path in lists {
            let Some(v) = self.commit.virtuals.get(&list_path) else { continue };
            let count = v.keys.len();
            let range = v.range.clone();
            let mut candidate_rows: Vec<usize> = (0..count)
                .filter(|r| !range.contains(r))
                .filter(|&r| {
                    let rk = &v.keys[r];
                    selector == rk
                        || selector.strip_prefix(rk.as_str()).is_some_and(|s| s.starts_with('/'))
                        || selector.rsplit('/').any(|seg| seg == rk)
                })
                .collect();
            if candidate_rows.is_empty() {
                candidate_rows.extend((0..count).filter(|r| !range.contains(r)).take(MAX_VIRTUAL_COPY_ROWS));
            }
            for r in candidate_rows {
                let (mut texts, mut providers) = (Vec::new(), Vec::new());
                self.build_unmounted_row(app, &list_path, r, &mut texts, &mut providers);
                match request {
                    SelectRequest::Range(_, byte_range) => {
                        if let Some(t) = texts.iter().find(|t| t.path == selector || crate::flight::selects(selector, &t.path, t.key.as_deref())) {
                            let target_path = t.path.clone();
                            let content = t.spec.content_str().to_owned();
                            let (a, b) = (
                                floor_boundary(&content, byte_range.start),
                                floor_boundary(&content, byte_range.end.max(byte_range.start)),
                            );
                            self.pin_offscreen_row(app, &list_path, r);
                            let Some(end_ref) = self.resolve_end(&target_path, None) else { return false };
                            let mut sel = Selection::new(target_path, content, (a, b), (a, b));
                            sel.anchor_end = self.virtual_end_of(end_ref, a);
                            self.select_step(phase::Event::Select(sel));
                            return true;
                        }
                    }
                    SelectRequest::All(_) => {
                        let row_path = crate::runtime::flatten::node_path(&list_path, Some(&self.commit.virtuals[&list_path].keys[r]), 0);
                        let row_key = &self.commit.virtuals[&list_path].keys[r];
                        let row_matches = row_path == selector || crate::flight::selects(selector, &row_path, Some(row_key));
                        let matching: Vec<&OffscreenText> = if row_matches {
                            texts.iter().collect()
                        } else {
                            texts.iter().filter(|t| t.path == selector || crate::flight::selects(selector, &t.path, t.key.as_deref())).collect()
                        };
                        if let Some(&first_t) = matching.first() {
                            let gp = first_t.group_path.as_deref();
                            let last_t = match gp {
                                Some(g) => matching.iter().copied().rfind(|t| t.group_path.as_deref() == Some(g)).unwrap_or(first_t),
                                None => first_t,
                            };
                            let (p0, p1) = (first_t.path.clone(), last_t.path.clone());
                            self.pin_offscreen_row(app, &list_path, r);
                            let (Some(e0), Some(e1)) = (self.resolve_end(&p0, None), self.resolve_end(&p1, None)) else { return false };
                            self.select_span_ends(e0, e1);
                            return true;
                        }
                    }
                    SelectRequest::Clear => {}
                }
            }
        }
        false
    }
}
