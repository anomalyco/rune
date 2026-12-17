use super::{
    CopyJoin, EndRef, MultiPhase, MultiVirtualSpanState, RuntimeCore, SelectedText,
    SelectionCopyBudget, SelectionCopyInvalidated, SelectionCopyResult, SpanPhase, TextSelection,
    ViewDriver, VirtualSpanState,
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
        if a >= b {
            if len == 0 {
                let beside = (!suppress_first_tab || !first_in_row) && t.tab_before;
                out.push_empty(&t.spec, beside);
                first_in_row = false;
            }
            continue;
        }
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
    #[doc(hidden)] pub fn advance_virtual_span(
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
            if a >= b {
                if len == 0 && let Some(spec) = self.tree.nodes[j].text() {
                    out.push_empty(spec, prev.is_some_and(|p| self.beside(p, j)));
                    *prev = Some(j);
                }
                return false;
            }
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
                    let remaining = max_unbuilt.saturating_sub(st.unbuilt_rows);
                    let (nested_built, nested_trunc) = self.build_unmounted_row_budgeted(
                        app, &st.list_path, r, remaining, &mut built, &mut ignored,
                    );
                    st.unbuilt_rows = st.unbuilt_rows.saturating_add(nested_built);
                    let byte_cap = push_offscreen_texts(
                        built.iter(),
                        &st.group_path,
                        |t| TreeOrder::with_row_leaf(&anc, list_node, r, t.order_in_row),
                        &first_ord, first_byte, &last_ord, last_byte, true, max_bytes,
                        &mut st.out, &mut st.texts,
                    );
                    if !byte_cap && nested_trunc {
                        st.set(VirtualSpanState::FLAG_ROW_LIMIT);
                        st.phase = SpanPhase::Finishing;
                    }
                    byte_cap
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
    fn append_mounted_multi(
        &self,
        j: usize,
        first_end: EndRef,
        first_ord: &TreeOrder,
        first_byte: usize,
        last_end: EndRef,
        last_ord: &TreeOrder,
        last_byte: usize,
        max_bytes: usize,
        out: &mut CopyJoin,
        texts: &mut Vec<SelectedText>,
        prev: &mut Option<usize>,
    ) -> bool {
        let end_ref = EndRef::Mounted(j);
        let ord = self.tree_order(end_ref);
        if &ord < first_ord || &ord > last_ord {
            return false;
        }
        let len = self.content_of(j).len();
        let a = if end_ref == first_end { first_byte.min(len) } else { 0 };
        let b = if end_ref == last_end { last_byte.min(len) } else { len };
        if a >= b {
            if len == 0 && let Some(spec) = self.tree.nodes[j].text() {
                out.push_empty(spec, prev.is_some_and(|p| self.beside(p, j)));
                *prev = Some(j);
            }
            return false;
        }
        let Some(spec) = self.tree.nodes[j].text() else { return false };
        let piece = self.selected_piece(j, a..b, None);
        let capped = out.push(spec, a..b, piece.text(), prev.is_some_and(|p| self.beside(p, j)), max_bytes);
        texts.push(piece);
        *prev = Some(j);
        capped
    }

    /// Walks a mounted row subtree inside [`Self::advance_multi_virtual_span`], recursing into any
    /// nested live virtual lists while strictly honoring `max_unbuilt` and `max_bytes`.
    #[allow(clippy::too_many_arguments)]
    fn walk_mounted_row_multi(
        &self,
        app: &dyn ViewDriver,
        start: usize,
        end: usize,
        g: usize,
        st: &mut MultiVirtualSpanState,
        first_end: EndRef,
        first_ord: &TreeOrder,
        first_byte: usize,
        last_end: EndRef,
        last_ord: &TreeOrder,
        last_byte: usize,
        max_unbuilt: usize,
        max_bytes: usize,
        prev_mounted: &mut Option<usize>,
        built: &mut Vec<OffscreenText>,
        ignored: &mut Vec<(String, crate::el::SelectionCopy)>,
    ) {
        let mut j = start;
        while j <= end && st.phase != MultiPhase::Finishing {
            let path = self.tree.nodes[j].path.as_str();
            if let Some(inner_v) = self.commit.virtuals.get(path)
                && !self.subtree_exiting(j)
                && self.selection_allowed(j)
                && !inner_v.selection.scope.inert
            {
                let inner_end = self.tree.subtree_end(j);
                if !inner_v.keys.is_empty()
                    && let Some((ir0, ir1)) = self.list_row_span_in_range(j, inner_v, first_ord, last_ord)
                {
                    let anc = self.list_ancestor_steps(j);
                    for ir in ir0..=ir1 {
                        if st.phase == MultiPhase::Finishing {
                            break;
                        }
                        if inner_v.is_mounted(ir) {
                            let row_path = crate::runtime::flatten::node_path(path, Some(&inner_v.keys[ir]), 0);
                            if let Some(row_node) = self.tree.direct_child_by_path(j, inner_end + 1, &row_path) {
                                let row_end = self.tree.subtree_end(row_node);
                                self.walk_mounted_row_multi(
                                    app, row_node, row_end, g, st, first_end, first_ord, first_byte,
                                    last_end, last_ord, last_byte, max_unbuilt, max_bytes,
                                    prev_mounted, built, ignored,
                                );
                            }
                        } else {
                            *prev_mounted = None;
                            let row_key = &inner_v.keys[ir];
                            if inner_v.selection.pins.has_text_row(row_key) {
                                if push_offscreen_texts(
                                    inner_v.selection.pins.texts().iter().filter(|t| &t.row_key == row_key),
                                    &st.group_path,
                                    |t| TreeOrder::with_row_leaf(&anc, j, ir, t.order_in_row),
                                    first_ord, first_byte, last_ord, last_byte, true, max_bytes,
                                    &mut st.out, &mut st.texts,
                                ) {
                                    st.set(VirtualSpanState::FLAG_BYTE_LIMIT);
                                    st.phase = MultiPhase::Finishing;
                                }
                            } else if st.unbuilt_rows >= max_unbuilt {
                                st.set(VirtualSpanState::FLAG_ROW_LIMIT);
                                st.phase = MultiPhase::Finishing;
                            } else if st.out.text().len() >= max_bytes {
                                st.set(VirtualSpanState::FLAG_BYTE_LIMIT);
                                st.phase = MultiPhase::Finishing;
                            } else {
                                st.unbuilt_rows += 1;
                                built.clear();
                                ignored.clear();
                                let remaining = max_unbuilt.saturating_sub(st.unbuilt_rows);
                                let (nested_built, nested_trunc) = self.build_unmounted_row_budgeted(
                                    app, path, ir, remaining, built, ignored,
                                );
                                st.unbuilt_rows = st.unbuilt_rows.saturating_add(nested_built);
                                let byte_cap = push_offscreen_texts(
                                    built.iter(),
                                    &st.group_path,
                                    |t| TreeOrder::with_row_leaf(&anc, j, ir, t.order_in_row),
                                    first_ord, first_byte, last_ord, last_byte, true, max_bytes,
                                    &mut st.out, &mut st.texts,
                                );
                                if byte_cap {
                                    st.set(VirtualSpanState::FLAG_BYTE_LIMIT);
                                    st.phase = MultiPhase::Finishing;
                                } else if nested_trunc {
                                    st.set(VirtualSpanState::FLAG_ROW_LIMIT);
                                    st.phase = MultiPhase::Finishing;
                                }
                            }
                        }
                    }
                }
                j = inner_end + 1;
                continue;
            }
            if self.member(j, g)
                && self.append_mounted_multi(
                    j, first_end, first_ord, first_byte, last_end, last_ord, last_byte, max_bytes,
                    &mut st.out, &mut st.texts, prev_mounted,
                )
            {
                st.set(VirtualSpanState::FLAG_BYTE_LIMIT);
                st.phase = MultiPhase::Finishing;
                break;
            }
            j += 1;
        }
    }

    /// Advances an incremental selection copy across multiple sibling and/or nested virtual lists,
    /// honoring per-step `budget` and caller `max_unbuilt` / `max_bytes` caps.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn advance_multi_virtual_span(
        &self,
        app: &dyn ViewDriver,
        st: &mut MultiVirtualSpanState,
        first_end: EndRef,
        first_byte: usize,
        last_end: EndRef,
        last_byte: usize,
        budget: SelectionCopyBudget,
        max_unbuilt: usize,
        max_bytes: usize,
    ) -> Result<bool, SelectionCopyInvalidated> {
        let Some(g) = self.selection_live(&st.group_path) else {
            return Err(SelectionCopyInvalidated::VirtualKeysChanged);
        };
        let g_end = self.tree.subtree_end(g);
        let (first_ord, last_ord) = (self.tree_order(first_end), self.tree_order(last_end));
        let mut prev_mounted = st.prev_mounted_path.as_deref().and_then(|p| self.selection_live(p));
        let (mut step_rows, step_bytes_start) = (0usize, st.out.text().len());
        let mut built = Vec::new();
        let mut ignored = Vec::new();

        while st.phase != MultiPhase::Finishing {
            match st.phase {
                MultiPhase::BeforeSegment => {
                    let cur_ln = self
                        .selection_live(&st.segments[st.seg_idx].list_path)
                        .ok_or(SelectionCopyInvalidated::VirtualKeysChanged)?;
                    let scan_start = if st.seg_idx == 0 {
                        g
                    } else {
                        let prev_ln = self
                            .selection_live(&st.segments[st.seg_idx - 1].list_path)
                            .ok_or(SelectionCopyInvalidated::VirtualKeysChanged)?;
                        self.tree.subtree_end(prev_ln) + 1
                    };
                    for j in (scan_start..cur_ln).filter(|&j| self.tree.is_descendant(j, g) && self.member(j, g)) {
                        if self.append_mounted_multi(
                            j, first_end, &first_ord, first_byte, last_end, &last_ord, last_byte,
                            max_bytes, &mut st.out, &mut st.texts, &mut prev_mounted,
                        ) {
                            st.set(VirtualSpanState::FLAG_BYTE_LIMIT);
                            st.phase = MultiPhase::Finishing;
                            break;
                        }
                    }
                    if st.phase == MultiPhase::BeforeSegment {
                        st.phase = MultiPhase::SegmentRows;
                    }
                }
                MultiPhase::SegmentRows => {
                    let seg_total = st.segments[st.seg_idx].total_rows;
                    if st.next_rel_row >= seg_total {
                        if st.seg_idx + 1 < st.segments.len() {
                            st.seg_idx += 1;
                            st.next_rel_row = 0;
                            st.phase = MultiPhase::BeforeSegment;
                        } else {
                            st.phase = MultiPhase::AfterLast;
                        }
                        continue;
                    }
                    if step_rows > 0
                        && (step_rows >= budget.max_rows
                            || st.out.text().len().saturating_sub(step_bytes_start) >= budget.max_bytes)
                    {
                        st.prev_mounted_path = prev_mounted.map(|i| Box::<str>::from(self.tree.nodes[i].path.as_str()));
                        return Ok(false);
                    }
                    let list_path = st.segments[st.seg_idx].list_path.clone();
                    let r = st.segments[st.seg_idx].cached_r0 + st.next_rel_row;
                    let (Some(list_node), Some(v)) = (
                        self.selection_live(list_path.as_ref()),
                        self.commit.virtuals.get(list_path.as_ref()),
                    ) else {
                        return Err(SelectionCopyInvalidated::VirtualKeysChanged);
                    };
                    let list_end = self.tree.subtree_end(list_node);
                    let anc = self.list_ancestor_steps(list_node);
                    if v.is_mounted(r) {
                        let row_path = crate::runtime::flatten::node_path(list_path.as_ref(), Some(&v.keys[r]), 0);
                        if let Some(row_node) = self.tree.direct_child_by_path(list_node, list_end + 1, &row_path) {
                            let row_end = self.tree.subtree_end(row_node);
                            self.walk_mounted_row_multi(
                                app, row_node, row_end, g, st, first_end, &first_ord, first_byte,
                                last_end, &last_ord, last_byte, max_unbuilt, max_bytes,
                                &mut prev_mounted, &mut built, &mut ignored,
                            );
                        }
                    } else {
                        prev_mounted = None;
                        let row_key = &v.keys[r];
                        if v.selection.pins.has_text_row(row_key) {
                            if push_offscreen_texts(
                                v.selection.pins.texts().iter().filter(|t| &t.row_key == row_key),
                                &st.group_path,
                                |t| TreeOrder::with_row_leaf(&anc, list_node, r, t.order_in_row),
                                &first_ord, first_byte, &last_ord, last_byte, true, max_bytes,
                                &mut st.out, &mut st.texts,
                            ) {
                                st.set(VirtualSpanState::FLAG_BYTE_LIMIT);
                                st.phase = MultiPhase::Finishing;
                            }
                        } else if st.unbuilt_rows >= max_unbuilt {
                            st.set(VirtualSpanState::FLAG_ROW_LIMIT);
                            st.phase = MultiPhase::Finishing;
                        } else if st.out.text().len() >= max_bytes {
                            st.set(VirtualSpanState::FLAG_BYTE_LIMIT);
                            st.phase = MultiPhase::Finishing;
                        } else {
                            st.unbuilt_rows += 1;
                            built.clear();
                            ignored.clear();
                            let remaining = max_unbuilt.saturating_sub(st.unbuilt_rows);
                            let (nested_built, nested_trunc) = self.build_unmounted_row_budgeted(
                                app, list_path.as_ref(), r, remaining, &mut built, &mut ignored,
                            );
                            st.unbuilt_rows = st.unbuilt_rows.saturating_add(nested_built);
                            let byte_cap = push_offscreen_texts(
                                built.iter(),
                                &st.group_path,
                                |t| TreeOrder::with_row_leaf(&anc, list_node, r, t.order_in_row),
                                &first_ord, first_byte, &last_ord, last_byte, true, max_bytes,
                                &mut st.out, &mut st.texts,
                            );
                            if byte_cap {
                                st.set(VirtualSpanState::FLAG_BYTE_LIMIT);
                                st.phase = MultiPhase::Finishing;
                            } else if nested_trunc {
                                st.set(VirtualSpanState::FLAG_ROW_LIMIT);
                                st.phase = MultiPhase::Finishing;
                            }
                        }
                    }
                    if st.phase == MultiPhase::Finishing {
                        break;
                    }
                    st.next_rel_row += 1;
                    st.rows_processed += 1;
                    step_rows += 1;
                }
                MultiPhase::AfterLast => {
                    let last_ln = self
                        .selection_live(&st.segments[st.segments.len() - 1].list_path)
                        .ok_or(SelectionCopyInvalidated::VirtualKeysChanged)?;
                    let after_start = self.tree.subtree_end(last_ln) + 1;
                    for j in (after_start..=g_end).filter(|&j| self.member(j, g)) {
                        if self.append_mounted_multi(
                            j, first_end, &first_ord, first_byte, last_end, &last_ord, last_byte,
                            max_bytes, &mut st.out, &mut st.texts, &mut prev_mounted,
                        ) {
                            st.set(VirtualSpanState::FLAG_BYTE_LIMIT);
                            break;
                        }
                    }
                    st.phase = MultiPhase::Finishing;
                }
                MultiPhase::Finishing => break,
            }
        }

        st.prev_mounted_path = prev_mounted.map(|i| Box::<str>::from(self.tree.nodes[i].path.as_str()));
        Ok(st.phase == MultiPhase::Finishing)
    }

    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn finish_immediate_copy(
        &self,
        h: EndRef,
        f: EndRef,
        first_end: EndRef,
        first_byte: usize,
        last_end: EndRef,
        last_byte: usize,
        max_bytes: usize,
    ) -> Option<SelectionCopyResult> {
        let mut texts = Vec::new();
        let mut mounted_provider_ranges: Option<Vec<(usize, usize, usize)>> = None;

        let (drawn, byte_limit_reached) = if first_end == last_end {
            let mut out = CopyJoin::default();
            let capped = match first_end {
                EndRef::Mounted(i) => {
                    let piece = self.selected_piece(i, first_byte..last_byte, None);
                    let capped = out.push(self.tree.nodes[i].text()?, first_byte..last_byte, piece.text(), false, max_bytes);
                    texts.push(piece);
                    capped
                }
                EndRef::Offscreen(vi, ti) => {
                    let t = self.offscreen_text(vi, ti);
                    let piece = offscreen_piece(t, first_byte..last_byte, None);
                    let capped = out.push(&t.spec, first_byte..last_byte, piece.text(), false, max_bytes);
                    texts.push(piece);
                    capped
                }
            };
            (out.finish(), capped)
        } else if let (EndRef::Offscreen(vi0, ti0), EndRef::Offscreen(vi1, _)) = (first_end, last_end)
            && vi0 == vi1
        {
            let mut out = CopyJoin::default();
            let g_path = self.end_group_path(h)?;
            let (_, v) = self.commit.virtuals.iter().nth(vi0)?;
            let kept = v.selection.pins.texts();
            let row_key = &kept[ti0].row_key;
            let (first_ord, last_ord) = (self.tree_order(first_end), self.tree_order(last_end));
            let capped = push_offscreen_texts(
                kept.iter().filter(|t| &t.row_key == row_key),
                g_path,
                |t| first_ord.with_leaf_order(t.order_in_row),
                &first_ord, first_byte, &last_ord, last_byte, false, max_bytes,
                &mut out, &mut texts,
            );
            (out.finish(), capped)
        } else {
            let ranges = self.selection_ranges();
            let (text, capped) = self.join_mounted_ranges(&ranges, max_bytes, |i, range, _| {
                texts.push(self.selected_piece(i, range, None));
            });
            if !self.selection_spans_unmounted() {
                mounted_provider_ranges = Some(ranges);
            }
            (text, capped)
        };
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

    #[doc(hidden)] pub fn apply_copy_hooks(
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
