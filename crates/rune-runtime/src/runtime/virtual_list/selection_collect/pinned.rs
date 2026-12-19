//! Selection collection that reads only mounted rows and pinned offscreen rows.
use super::super::{EndRef, MAX_VIRTUAL_COPY_BYTES, TreeOrder, offscreen_piece};
use super::append_offscreen_piece;
use crate::el::virtual_list::VirtualList;
use crate::runtime::RuntimeCore;
use crate::runtime::selectable::{CopyJoin, SelectedText, TextSelection};

struct PinnedCollectCtx<'a> {
    base: Option<usize>,
    base_path: Option<&'a str>,
    g: usize,
    g_path: &'a str,
    first_end: EndRef,
    first_byte: usize,
    last_end: EndRef,
    last_byte: usize,
    first_ord: TreeOrder,
    last_ord: TreeOrder,
    texts: Vec<SelectedText>,
    out: CopyJoin,
    prev_mounted: Option<usize>,
    skipped_unbuilt: bool,
    byte_capped: bool,
}

impl RuntimeCore {
    /// Collects only already-mounted and pinned offscreen pieces of the active virtual selection
    /// without building any unmounted rows (for `El::virtual_selection_skip_eager(true)`).
    ///
    /// Runs in O(mounted + pinned) time even on huge virtual lists and sets `truncated: true`
    /// when any unmounted, unpinned row inside the selected span was skipped (or when the 4 MiB
    /// byte cap was reached).
    #[doc(hidden)] pub fn collect_virtual_selection_mounted_pinned(&self, base: Option<usize>) -> Option<TextSelection> {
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
                    if a >= b {
                        if len == 0 {
                            out.push_empty(&t.spec, t.tab_before);
                        }
                        continue;
                    }
                    let piece = offscreen_piece(t, a..b, base_path);
                    let capped = out.push(&t.spec, a..b, piece.text(), t.tab_before, MAX_VIRTUAL_COPY_BYTES);
                    texts.push(piece);
                    if capped { byte_capped = true; break; }
                }
                let text = out.finish();
                return (!text.is_empty()).then_some(TextSelection { texts, text, backward: self.selection_backward(), truncated: byte_capped });
            }
        }

        let g = self.selection_live(g_path)?;
        let g_end = self.tree.subtree_end(g);
        let mut ctx = PinnedCollectCtx {
            base,
            base_path,
            g,
            g_path,
            first_end,
            first_byte,
            last_end,
            last_byte,
            first_ord,
            last_ord,
            texts: Vec::new(),
            out: CopyJoin::default(),
            prev_mounted: None,
            skipped_unbuilt: false,
            byte_capped: false,
        };
        self.walk_mounted_range_pinned(g, g_end, &mut ctx);

        let text = ctx.out.finish();
        (!text.is_empty()).then_some(TextSelection {
            texts: ctx.texts,
            text,
            backward: self.selection_backward(),
            truncated: ctx.skipped_unbuilt || ctx.byte_capped,
        })
    }

    fn append_mounted_pinned(&self, j: usize, ctx: &mut PinnedCollectCtx<'_>) -> bool {
        let end_ref = EndRef::Mounted(j);
        let ord = self.tree_order(end_ref);
        if ord < ctx.first_ord || ord > ctx.last_ord {
            return false;
        }
        let len = self.content_of(j).len();
        let a = if end_ref == ctx.first_end { ctx.first_byte.min(len) } else { 0 };
        let b = if end_ref == ctx.last_end { ctx.last_byte.min(len) } else { len };
        if a >= b {
            if len == 0 && let Some(spec) = self.tree.nodes[j].text() {
                let beside = ctx.prev_mounted.is_some_and(|p| self.beside(p, j));
                ctx.out.push_empty(spec, beside);
                ctx.prev_mounted = Some(j);
            }
            return false;
        }
        let piece = self.selected_piece(j, a..b, ctx.base);
        let Some(spec) = self.tree.nodes[j].text() else { return false };
        let beside = ctx.prev_mounted.is_some_and(|p| self.beside(p, j));
        let capped = ctx.out.push(spec, a..b, piece.text(), beside, MAX_VIRTUAL_COPY_BYTES);
        ctx.texts.push(piece);
        ctx.prev_mounted = Some(j);
        capped
    }

    fn walk_mounted_range_pinned(&self, start: usize, end: usize, ctx: &mut PinnedCollectCtx<'_>) {
        let mut j = start;
        while j <= end && !ctx.byte_capped {
            let path = self.tree.nodes[j].path.as_str();
            if let Some(v) = self.commit.virtuals.get(path)
                && !self.subtree_exiting(j)
                && self.selection_allowed(j)
                && !v.selection.scope.inert
            {
                let list_end = self.tree.subtree_end(j);
                if !v.keys.is_empty()
                    && let Some((row_start, row_end)) =
                        self.list_row_span_in_range(j, v, &ctx.first_ord, &ctx.last_ord)
                {
                    self.walk_virtual_list_pinned(j, list_end, path, v, row_start, row_end, ctx);
                }
                j = list_end + 1;
                continue;
            }
            if self.member(j, ctx.g) && self.append_mounted_pinned(j, ctx) {
                ctx.byte_capped = true;
                break;
            }
            j += 1;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn walk_virtual_list_pinned(
        &self,
        list_node: usize,
        list_end: usize,
        list_path: &str,
        v: &VirtualList,
        row_start: usize,
        row_end: usize,
        ctx: &mut PinnedCollectCtx<'_>,
    ) {
        let anc = self.list_ancestor_steps(list_node);
        let mut candidates: Vec<usize> = Vec::new();
        let m_start = v.range.start.max(row_start);
        let m_end = v.range.end.min(row_end.saturating_add(1));
        if m_start < m_end {
            candidates.extend((m_start..m_end).filter(|&r| v.is_mounted(r)));
        }
        for ph in v.pinned_headers.iter() {
            if ph >= row_start && ph <= row_end {
                candidates.push(ph);
            }
        }
        for key in v.selection.pins.rows() {
            if let Some(idx) = v.index_of(key)
                && idx >= row_start
                && idx <= row_end
            {
                candidates.push(idx);
            }
        }
        rune_core::sort::sort_usize(&mut candidates);
        candidates.dedup();
        if candidates.len() < row_end - row_start + 1 {
            ctx.skipped_unbuilt = true;
        }
        let mut prev_r: Option<usize> = None;
        for r in candidates {
            if ctx.byte_capped {
                break;
            }
            if prev_r.is_some_and(|pr| pr + 1 != r) {
                ctx.prev_mounted = None;
            }
            prev_r = Some(r);
            if v.is_mounted(r) {
                let row_path = crate::runtime::flatten::node_path(list_path, Some(&v.keys[r]), 0);
                let Some(row_node) = self.tree.direct_child_by_path(list_node, list_end + 1, &row_path) else {
                    continue;
                };
                let row_end_node = self.tree.subtree_end(row_node);
                self.walk_mounted_range_pinned(row_node, row_end_node, ctx);
            } else if v.selection.pins.has_text_row(&v.keys[r]) {
                ctx.prev_mounted = None;
                let row_key = &v.keys[r];
                let mut first_in_row = true;
                for t in v.selection.pins.texts().iter().filter(|t| &t.row_key == row_key) {
                    if append_offscreen_piece(
                        &anc, list_node, r, t, &mut first_in_row,
                        ctx.g_path, ctx.base_path,
                        &ctx.first_ord, ctx.first_byte, &ctx.last_ord, ctx.last_byte,
                        &mut ctx.out, &mut ctx.texts,
                    ) {
                        ctx.byte_capped = true;
                        break;
                    }
                }
            } else {
                ctx.prev_mounted = None;
                ctx.skipped_unbuilt = true;
            }
        }
    }
}