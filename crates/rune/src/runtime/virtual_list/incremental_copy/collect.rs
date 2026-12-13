use super::{
    CopyJoin, EndRef, RuntimeCore, SelectedText, SelectionCopyBudget, SelectionCopyInvalidated,
    SelectionCopyResult, SpanPhase, TextSelection, ViewDriver, VirtualSpanState,
};
use super::super::{OffscreenText, TreeOrder, offscreen_piece};

fn strip_base_in_place(path: &mut String, base: &str) {
    if path == base {
        path.clear();
    } else if path.as_bytes().get(base.len()) == Some(&b'/') && path.starts_with(base) {
        path.drain(..=base.len());
    }
}

#[allow(clippy::too_many_arguments)]
fn push_offscreen_texts<'a>(
    items: impl IntoIterator<Item = &'a OffscreenText>,
    group_path: &str,
    ord_of: impl Fn(&OffscreenText) -> TreeOrder,
    first_ord: &TreeOrder,
    first_byte: usize,
    last_ord: &TreeOrder,
    last_byte: usize,
    suppress_first_tab: bool,
    max_bytes: usize,
    out: &mut CopyJoin,
    texts: &mut Vec<SelectedText>,
) -> bool {
    let mut first_in_row = true;
    for t in items {
        if t.group_path.as_deref() != Some(group_path) { continue; }
        let ord = ord_of(t);
        if &ord < first_ord || &ord > last_ord { continue; }
        let len = t.spec.content_str().len();
        let a = if &ord == first_ord { first_byte.min(len) } else { 0 };
        let b = if &ord == last_ord { last_byte.min(len) } else { len };
        if a >= b { continue; }
        let piece = offscreen_piece(t, a..b, None);
        let beside = (!suppress_first_tab || !first_in_row) && t.tab_before;
        let capped = out.push(&t.spec, a..b, piece.text(), beside, max_bytes);
        texts.push(piece);
        first_in_row = false;
        if capped { return true; }
    }
    false
}

impl RuntimeCore {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn advance_virtual_span(
        &self,
        app: &dyn ViewDriver,
        st: &mut VirtualSpanState,
        first_end: EndRef,
        first_byte: usize,
        last_end: EndRef,
        last_byte: usize,
        budget: SelectionCopyBudget,
        max_unbuilt: usize,
        max_bytes: usize,
    ) -> Result<bool, SelectionCopyInvalidated> {
        let (Some(list_node), Some(g), Some(v)) = (
            self.selection_live(&st.list_path),
            self.selection_live(&st.group_path),
            self.commit.virtuals.get(st.list_path.as_ref()),
        ) else {
            return Err(SelectionCopyInvalidated::VirtualKeysChanged);
        };
        let list_end = self.tree.subtree_end(list_node);
        let anc = self.list_ancestor_steps(list_node);
        let (first_ord, last_ord) = (self.tree_order(first_end), self.tree_order(last_end));
        let mut prev_mounted = st.prev_mounted_path.as_deref().and_then(|p| self.selection_live(p));

        let append_mounted = |j: usize, out: &mut CopyJoin, texts: &mut Vec<SelectedText>, prev: &mut Option<usize>| {
            let end_ref = EndRef::Mounted(j);
            let ord = self.tree_order(end_ref);
            if ord < first_ord || ord > last_ord { return false; }
            let len = self.content_of(j).len();
            let a = if end_ref == first_end { first_byte.min(len) } else { 0 };
            let b = if end_ref == last_end { last_byte.min(len) } else { len };
            if a >= b { return false; }
            let Some(spec) = self.tree.nodes[j].text() else { return false };
            let piece = self.selected_piece(j, a..b, None);
            let capped = out.push(spec, a..b, piece.text(), prev.is_some_and(|p| self.beside(p, j)), max_bytes);
            texts.push(piece);
            *prev = Some(j);
            capped
        };

        if st.phase == SpanPhase::BeforeList {
            for j in (g + 1..list_node).filter(|&j| self.tree.is_descendant(j, g) && self.member(j, g)) {
                if append_mounted(j, &mut st.out, &mut st.texts, &mut prev_mounted) {
                    st.set(VirtualSpanState::FLAG_BYTE_LIMIT);
                    st.phase = SpanPhase::Finishing;
                    break;
                }
            }
            if st.phase == SpanPhase::BeforeList { st.phase = SpanPhase::Rows; }
        }

        let (mut step_rows, step_bytes_start) = (0usize, st.out.text().len());
        let mut built = Vec::new();
        let mut ignored = Vec::new();
        while st.phase == SpanPhase::Rows {
            if st.next_rel_row >= st.total_rows {
                st.phase = SpanPhase::AfterList;
                break;
            }
            if step_rows > 0
                && (step_rows >= budget.max_rows
                    || st.out.text().len().saturating_sub(step_bytes_start) >= budget.max_bytes)
            {
                st.prev_mounted_path = prev_mounted.map(|i| Box::<str>::from(self.tree.nodes[i].path.as_str()));
                return Ok(false);
            }
            let r = st.cached_r0 + st.next_rel_row;
            if v.is_mounted(r) {
                let row_path = crate::runtime::flatten::node_path(&st.list_path, Some(&v.keys[r]), 0);
                if let Some(row_node) = self.tree.direct_child_by_path(list_node, list_end + 1, &row_path) {
                    for j in (row_node..=list_end)
                        .take_while(|&j| self.tree.is_descendant(j, row_node))
                        .filter(|&j| self.member(j, g))
                    {
                        if append_mounted(j, &mut st.out, &mut st.texts, &mut prev_mounted) {
                            st.set(VirtualSpanState::FLAG_BYTE_LIMIT);
                            st.phase = SpanPhase::Finishing;
                            break;
                        }
                    }
                }
            } else {
                prev_mounted = None;
                let row_key = &v.keys[r];
                let capped = if v.selection.pins.has_text_row(row_key) {
                    push_offscreen_texts(
                        v.selection.pins.texts().iter().filter(|t| &t.row_key == row_key),
                        &st.group_path,
                        |t| TreeOrder::with_row_leaf(&anc, list_node, r, t.order_in_row),
                        &first_ord, first_byte, &last_ord, last_byte, true, max_bytes,
                        &mut st.out, &mut st.texts,
                    )
                } else if st.unbuilt_rows >= max_unbuilt {
                    st.set(VirtualSpanState::FLAG_ROW_LIMIT);
                    st.phase = SpanPhase::Finishing;
                    false
                } else if st.out.text().len() >= max_bytes {
                    st.set(VirtualSpanState::FLAG_BYTE_LIMIT);
                    st.phase = SpanPhase::Finishing;
                    false
                } else {
                    st.unbuilt_rows += 1;
                    built.clear();
                    ignored.clear();
                    self.build_unmounted_row(app, &st.list_path, r, &mut built, &mut ignored);
                    push_offscreen_texts(
                        built.iter(),
                        &st.group_path,
                        |t| TreeOrder::with_row_leaf(&anc, list_node, r, t.order_in_row),
                        &first_ord, first_byte, &last_ord, last_byte, true, max_bytes,
                        &mut st.out, &mut st.texts,
                    )
                };
                if capped {
                    st.set(VirtualSpanState::FLAG_BYTE_LIMIT);
                    st.phase = SpanPhase::Finishing;
                }
            }
            if st.phase == SpanPhase::Finishing { break; }
            st.next_rel_row += 1;
            step_rows += 1;
        }

        if st.phase == SpanPhase::AfterList {
            for j in (list_end + 1..self.tree.nodes.len())
                .take_while(|&j| self.tree.is_descendant(j, g))
                .filter(|&j| self.member(j, g))
            {
                if append_mounted(j, &mut st.out, &mut st.texts, &mut prev_mounted) {
                    st.set(VirtualSpanState::FLAG_BYTE_LIMIT);
                    break;
                }
            }
            st.phase = SpanPhase::Finishing;
        }

        st.prev_mounted_path = prev_mounted.map(|i| Box::<str>::from(self.tree.nodes[i].path.as_str()));
        Ok(st.phase == SpanPhase::Finishing)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn finish_immediate_copy(
        &self,
        app: &dyn ViewDriver,
        h: EndRef,
        f: EndRef,
        first_end: EndRef,
        first_byte: usize,
        last_end: EndRef,
        last_byte: usize,
        max_bytes: usize,
    ) -> Option<SelectionCopyResult> {
        let (mut texts, mut out, mut byte_limit_reached) = (Vec::new(), CopyJoin::default(), false);
        let mut mounted_provider_ranges: Option<Vec<(usize, usize, usize)>> = None;

        if first_end == last_end {
            match first_end {
                EndRef::Mounted(i) => {
                    let piece = self.selected_piece(i, first_byte..last_byte, None);
                    byte_limit_reached = out.push(self.tree.nodes[i].text()?, first_byte..last_byte, piece.text(), false, max_bytes);
                    texts.push(piece);
                }
                EndRef::Offscreen(vi, ti) => {
                    let t = self.offscreen_text(vi, ti);
                    let piece = offscreen_piece(t, first_byte..last_byte, None);
                    byte_limit_reached = out.push(&t.spec, first_byte..last_byte, piece.text(), false, max_bytes);
                    texts.push(piece);
                }
            }
        } else if let (EndRef::Offscreen(vi0, ti0), EndRef::Offscreen(vi1, _)) = (first_end, last_end)
            && vi0 == vi1
        {
            let g_path = self.end_group_path(h)?;
            let (_, v) = self.commit.virtuals.iter().nth(vi0)?;
            let kept = v.selection.pins.texts();
            let row_key = &kept[ti0].row_key;
            let (first_ord, last_ord) = (self.tree_order(first_end), self.tree_order(last_end));
            byte_limit_reached = push_offscreen_texts(
                kept.iter().filter(|t| &t.row_key == row_key),
                g_path,
                |t| first_ord.with_leaf_order(t.order_in_row),
                &first_ord, first_byte, &last_ord, last_byte, false, max_bytes,
                &mut out, &mut texts,
            );
        } else if self.selection_spans_unmounted() {
            let sel = self.collect_virtual_selection(app, None)?;
            let byte_capped = sel.truncated && sel.text.len() >= max_bytes;
            let row_capped = sel.truncated && !byte_capped;
            return Some(self.apply_copy_hooks(h, f, sel, row_capped, byte_capped));
        } else {
            let ranges = self.selection_ranges();
            let mut prev = None;
            for &(i, a, b) in &ranges {
                let Some(spec) = self.tree.nodes[i].text() else { continue };
                let piece = self.selected_piece(i, a..b, None);
                let capped = out.push(spec, a..b, piece.text(), prev.is_some_and(|p| self.beside(p, i)), max_bytes);
                texts.push(piece);
                prev = Some(i);
                if capped { byte_limit_reached = true; break; }
            }
            if !self.selection_spans_unmounted() {
                mounted_provider_ranges = Some(ranges);
            }
        }

        let drawn = out.finish();
        if drawn.is_empty() && !byte_limit_reached { return None; }
        if let Some(ranges) = mounted_provider_ranges
            && let (Some(&(first_i, ..)), Some(&(last_i, ..))) = (ranges.first(), ranges.last())
            && let Some((p, _)) = self.tree.selection_copy_provider(first_i, last_i)
        {
            let g = self.group_of(first_i);
            texts = (p..self.tree.nodes.len())
                .take_while(|&j| self.tree.is_descendant(j, p))
                .filter(|&j| self.is_selectable(j) && !self.subtree_exiting(j) && self.selection_allowed(j))
                .filter(|&j| match g { Some(g) => self.group_of(j) == Some(g), None => j == first_i })
                .map(|j| {
                    let r = ranges.iter().find(|&&(k, _, _)| k == j).map_or(0..0, |&(_, a, b)| a..b);
                    self.selected_piece(j, r, None)
                })
                .collect();
        }
        let sel = TextSelection { texts, text: drawn, backward: self.selection_backward(), truncated: byte_limit_reached };
        Some(self.apply_copy_hooks(h, f, sel, false, byte_limit_reached))
    }

    pub(super) fn apply_copy_hooks(
        &self,
        h: EndRef,
        f: EndRef,
        mut sel: TextSelection,
        row_limit_reached: bool,
        byte_limit_reached: bool,
    ) -> SelectionCopyResult {
        let node_for = |e: EndRef| match e {
            EndRef::Mounted(i) => Some(i),
            EndRef::Offscreen(vi, ti) => self.selection_live(&self.offscreen_text(vi, ti).list_path),
        };
        let (text, html) = if let (Some(n0), Some(n1)) = (node_for(h), node_for(f))
            && let Some((p, copy_fn)) = self.tree.selection_copy_provider(n0, n1)
        {
            let base = self.tree.nodes[p].path.as_str();
            for piece in &mut sel.texts {
                strip_base_in_place(&mut piece.path, base);
            }
            if let Some(custom_text) = copy_fn(&sel) {
                let html = match self.tree.nodes[p].handlers.selection_copy_html.clone() {
                    Some(h_fn) => h_fn(&sel),
                    None => self.copy_html(),
                };
                (custom_text, html)
            } else {
                (sel.text.clone(), self.copy_html())
            }
        } else {
            (sel.text.clone(), self.copy_html())
        };
        SelectionCopyResult { text, html, selection: sel, row_limit_reached, byte_limit_reached }
    }
}
