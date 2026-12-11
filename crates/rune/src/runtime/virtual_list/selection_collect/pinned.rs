//! Selection collection that reads only mounted rows and pinned offscreen rows.
use super::super::{EndRef, MAX_VIRTUAL_COPY_BYTES, offscreen_piece};
use crate::runtime::RuntimeCore;
use crate::runtime::selectable::{CopyJoin, SelectedText, TextSelection};

impl RuntimeCore {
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
}
