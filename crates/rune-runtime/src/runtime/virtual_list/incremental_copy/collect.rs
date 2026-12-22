use super::{
    CopyJoin, EndRef, MultiPhase, MultiVirtualSpanState, RuntimeCore, SelectedText,
    SelectionCopyBudget, SelectionCopyInvalidated, SelectionCopyResult, SpanPhase, TextSelection,
    ViewDriver, VirtualSpanState,
};
use super::super::collect::pinned::{MountedRowIndex, PinnedTextIndex};
use super::super::order::{next_after_in_subtree, next_preorder_in_subtree};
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
        let anc = self.list_ancestor_steps(list_node);
        let list_rank = self.tree_order_rank(list_node);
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
                if len == 0 && let Some(spec) = self.tree.node(j).text() {
                    out.push_empty(spec, prev.is_some_and(|p| self.beside(p, j)));
                    *prev = Some(j);
                }
                return false;
            }
            let Some(spec) = self.tree.node(j).text() else { return false };
            let piece = self.selected_piece(j, a..b, None);
            let capped = out.push(spec, a..b, piece.text(), prev.is_some_and(|p| self.beside(p, j)), max_bytes);
            texts.push(piece);
            *prev = Some(j);
            capped
        };

        if st.phase == SpanPhase::BeforeList {
            if list_node != g && self.tree.contains_descendant(g, list_node) {
                for j in self.tree.walk_preorder(g).skip(1).take_while(|&j| j != list_node) {
                    if self.member(j, g) && append_mounted(j, &mut st.out, &mut st.texts, &mut prev_mounted) {
                        st.set(VirtualSpanState::FLAG_BYTE_LIMIT);
                        st.phase = SpanPhase::Finishing;
                        break;
                    }
                }
            }
            if st.phase == SpanPhase::BeforeList { st.phase = SpanPhase::Rows; }
        }

        let (mut step_rows, step_bytes_start) = (0usize, st.out.text().len());
        let mut built = Vec::new();
        let mut ignored = Vec::new();
        let remaining_rows = st
            .total_rows
            .saturating_sub(st.next_rel_row)
            .min(budget.max_rows.max(1));
        let row_start = st.cached_r0.saturating_add(st.next_rel_row);
        let mut mounted_rows = MountedRowIndex::for_span(
            remaining_rows,
            v,
            row_start,
            row_start.saturating_add(remaining_rows),
        );
        let mut pinned_texts = PinnedTextIndex::new(v.selection.pins.texts(), remaining_rows);
        while st.phase == SpanPhase::Rows {
            if st.next_rel_row >= st.total_rows {
                st.phase = SpanPhase::AfterList;
                break;
            }
            if step_rows > 0
                && (step_rows >= budget.max_rows
                    || st.out.text().len().saturating_sub(step_bytes_start) >= budget.max_bytes)
            {
                st.prev_mounted_path = prev_mounted.map(|i| Box::<str>::from(self.tree.node(i).path.as_str()));
                return Ok(false);
            }
            let r = st.cached_r0 + st.next_rel_row;
            if v.is_mounted(r) {
                if let Some(row_node) =
                    mounted_rows.find(self, list_node, &st.list_path, v.keys[r].as_str())
                {
                    for j in self.tree.walk_preorder(row_node).filter(|&j| self.member(j, g)) {
                        if append_mounted(j, &mut st.out, &mut st.texts, &mut prev_mounted) {
                            st.set(VirtualSpanState::FLAG_BYTE_LIMIT);
                            st.phase = SpanPhase::Finishing;
                            break;
                        }
                    }
                }
            } else {
                prev_mounted = None;
                let capped = if let Some(row_texts) =
                    v.keys.get(r).and_then(|rk| pinned_texts.get(rk.as_str()))
                {
                    push_offscreen_texts(
                        row_texts,
                        &st.group_path,
                        |t| TreeOrder::with_row_leaf(&anc, list_rank, r, t.order_in_row),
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
                        |t| TreeOrder::with_row_leaf(&anc, list_rank, r, t.order_in_row),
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
            if let Some(start) = self.tree.contains_descendant(g, list_node)
                .then(|| next_after_in_subtree(&self.tree, g, list_node))
                .flatten()
            {
                for j in std::iter::successors(Some(start), |&c| next_preorder_in_subtree(&self.tree, g, c))
                    .filter(|&j| self.member(j, g))
                {
                    if append_mounted(j, &mut st.out, &mut st.texts, &mut prev_mounted) {
                        st.set(VirtualSpanState::FLAG_BYTE_LIMIT);
                        break;
                    }
                }
            }
            st.phase = SpanPhase::Finishing;
        }

        st.prev_mounted_path = prev_mounted.map(|i| Box::<str>::from(self.tree.node(i).path.as_str()));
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
            if len == 0 && let Some(spec) = self.tree.node(j).text() {
                out.push_empty(spec, prev.is_some_and(|p| self.beside(p, j)));
                *prev = Some(j);
            }
            return false;
        }
        let Some(spec) = self.tree.node(j).text() else { return false };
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
        root: usize,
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
        let mut cur = self.tree.walk_preorder_skip(root);
        while st.phase != MultiPhase::Finishing
            && let Some(j) = cur.next()
        {
            let path = self.tree.node(j).path.as_str();
            if let Some(inner_v) = self.commit.virtuals.get(path)
                && !self.subtree_exiting(j)
                && self.selection_allowed(j)
                && !inner_v.selection.scope.inert
            {
                if inner_v.logical_item_count() > 0
                    && let Some((ir0, ir1)) = self.list_row_span_in_range(j, inner_v, first_ord, last_ord)
                {
                    let anc = self.list_ancestor_steps(j);
                    let inner_rank = self.tree_order_rank(j);
                    let span_rows = ir1.checked_sub(ir0).map_or(0, |d| d.saturating_add(1));
                    let mut mounted_rows =
                        MountedRowIndex::for_span(span_rows, inner_v, ir0, ir1.saturating_add(1));
                    let mut pinned_texts =
                        PinnedTextIndex::new(inner_v.selection.pins.texts(), span_rows);
                    for ir in ir0..=ir1 {
                        if st.phase == MultiPhase::Finishing {
                            break;
                        }
                        if inner_v.is_mounted(ir) {
                            if let Some(row_node) =
                                mounted_rows.find(self, j, path, inner_v.keys[ir].as_str())
                            {
                                self.walk_mounted_row_multi(
                                    app, row_node, g, st, first_end, first_ord, first_byte,
                                    last_end, last_ord, last_byte, max_unbuilt, max_bytes,
                                    prev_mounted, built, ignored,
                                );
                            }
                        } else {
                            *prev_mounted = None;
                            if let Some(row_texts) =
                                inner_v.keys.get(ir).and_then(|rk| pinned_texts.get(rk.as_str()))
                            {
                                if push_offscreen_texts(
                                    row_texts,
                                    &st.group_path,
                                    |t| TreeOrder::with_row_leaf(&anc, inner_rank, ir, t.order_in_row),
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
                                    |t| TreeOrder::with_row_leaf(&anc, inner_rank, ir, t.order_in_row),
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
                cur.skip_subtree(j);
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
                        Some(g)
                    } else {
                        let prev_ln = self
                            .selection_live(&st.segments[st.seg_idx - 1].list_path)
                            .ok_or(SelectionCopyInvalidated::VirtualKeysChanged)?;
                        self.tree.contains_descendant(g, prev_ln)
                            .then(|| next_after_in_subtree(&self.tree, g, prev_ln))
                            .flatten()
                    };
                    if let Some(start) = scan_start
                        && self.tree.contains_descendant(g, cur_ln)
                    {
                        for j in std::iter::successors(Some(start), |&c| next_preorder_in_subtree(&self.tree, g, c))
                            .take_while(|&j| j != cur_ln)
                            .filter(|&j| self.member(j, g))
                        {
                            if self.append_mounted_multi(
                                j, first_end, &first_ord, first_byte, last_end, &last_ord, last_byte,
                                max_bytes, &mut st.out, &mut st.texts, &mut prev_mounted,
                            ) {
                                st.set(VirtualSpanState::FLAG_BYTE_LIMIT);
                                st.phase = MultiPhase::Finishing;
                                break;
                            }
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
                        st.prev_mounted_path = prev_mounted.map(|i| Box::<str>::from(self.tree.node(i).path.as_str()));
                        return Ok(false);
                    }
                    let list_path = st.segments[st.seg_idx].list_path.clone();
                    let cached_r0 = st.segments[st.seg_idx].cached_r0;
                    let (Some(list_node), Some(v)) = (
                        self.selection_live(list_path.as_ref()),
                        self.commit.virtuals.get(list_path.as_ref()),
                    ) else {
                        return Err(SelectionCopyInvalidated::VirtualKeysChanged);
                    };
                    let anc = self.list_ancestor_steps(list_node);
                    let list_rank = self.tree_order_rank(list_node);
                    let remaining_rows = seg_total.saturating_sub(st.next_rel_row).min(
                        budget
                            .max_rows
                            .saturating_sub(step_rows)
                            .max(usize::from(step_rows == 0)),
                    );
                    let row_start = cached_r0.saturating_add(st.next_rel_row);
                    let mut mounted_rows = MountedRowIndex::for_span(
                        remaining_rows,
                        v,
                        row_start,
                        row_start.saturating_add(remaining_rows),
                    );
                    let mut pinned_texts =
                        PinnedTextIndex::new(v.selection.pins.texts(), remaining_rows);
                    loop {
                        let r = cached_r0 + st.next_rel_row;
                        if v.is_mounted(r) {
                            if let Some(row_node) = mounted_rows.find(
                                self,
                                list_node,
                                list_path.as_ref(),
                                v.keys[r].as_str(),
                            ) {
                                self.walk_mounted_row_multi(
                                    app, row_node, g, st, first_end, &first_ord, first_byte,
                                    last_end, &last_ord, last_byte, max_unbuilt, max_bytes,
                                    &mut prev_mounted, &mut built, &mut ignored,
                                );
                            }
                        } else {
                            prev_mounted = None;
                            if let Some(row_texts) =
                                v.keys.get(r).and_then(|rk| pinned_texts.get(rk.as_str()))
                            {
                                if push_offscreen_texts(
                                    row_texts,
                                    &st.group_path,
                                    |t| TreeOrder::with_row_leaf(&anc, list_rank, r, t.order_in_row),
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
                                    |t| TreeOrder::with_row_leaf(&anc, list_rank, r, t.order_in_row),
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
                        if st.next_rel_row >= seg_total {
                            if st.seg_idx + 1 < st.segments.len() {
                                st.seg_idx += 1;
                                st.next_rel_row = 0;
                                st.phase = MultiPhase::BeforeSegment;
                            } else {
                                st.phase = MultiPhase::AfterLast;
                            }
                            break;
                        }
                        if step_rows >= budget.max_rows
                            || st.out.text().len().saturating_sub(step_bytes_start) >= budget.max_bytes
                        {
                            st.prev_mounted_path = prev_mounted.map(|i| Box::<str>::from(self.tree.node(i).path.as_str()));
                            return Ok(false);
                        }
                    }
                }
                MultiPhase::AfterLast => {
                    let last_ln = self
                        .selection_live(&st.segments[st.segments.len() - 1].list_path)
                        .ok_or(SelectionCopyInvalidated::VirtualKeysChanged)?;
                    if let Some(start) = self.tree.contains_descendant(g, last_ln)
                        .then(|| next_after_in_subtree(&self.tree, g, last_ln))
                        .flatten()
                    {
                        for j in std::iter::successors(Some(start), |&c| next_preorder_in_subtree(&self.tree, g, c))
                            .filter(|&j| self.member(j, g))
                        {
                            if self.append_mounted_multi(
                                j, first_end, &first_ord, first_byte, last_end, &last_ord, last_byte,
                                max_bytes, &mut st.out, &mut st.texts, &mut prev_mounted,
                            ) {
                                st.set(VirtualSpanState::FLAG_BYTE_LIMIT);
                                break;
                            }
                        }
                    }
                    st.phase = MultiPhase::Finishing;
                }
                MultiPhase::Finishing => break,
            }
        }

        st.prev_mounted_path = prev_mounted.map(|i| Box::<str>::from(self.tree.node(i).path.as_str()));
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
                    let capped = out.push(self.tree.node(i).text()?, first_byte..last_byte, piece.text(), false, max_bytes);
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
        if let Some(mut ranges) = mounted_provider_ranges
            && let (Some(&(first_i, ..)), Some(&(last_i, ..))) = (ranges.first(), ranges.last())
            && let Some(p) = self.tree.selection_copy_provider(first_i, last_i)
        {
            if !ranges.is_sorted_by_key(|r| r.0) { ranges.sort_by_key(|r| r.0); }
            let g = self.group_of(first_i);
            texts = self.tree.walk_preorder(p)
                .filter(|&j| self.is_selectable(j) && !self.subtree_exiting(j) && self.selection_allowed(j))
                .filter(|&j| match g { Some(g) => self.group_of(j) == Some(g), None => j == first_i })
                .map(|j| {
                    let r = crate::runtime::selectable::range_in_sorted(&ranges, j).map_or(0..0, |(a, b)| a..b);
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
            && let Some(p) = self.tree.selection_copy_provider(n0, n1)
        {
            let base = self.tree.node(p).path.as_str();
            for piece in &mut sel.texts {
                strip_base_in_place(&mut piece.path, base);
            }
            self.run_selection_copy_hooks(p, &sel)
                .unwrap_or_else(|| (sel.text.clone(), self.copy_html()))
        } else {
            (sel.text.clone(), self.copy_html())
        };
        SelectionCopyResult { text, html, selection: sel, row_limit_reached, byte_limit_reached }
    }
}
