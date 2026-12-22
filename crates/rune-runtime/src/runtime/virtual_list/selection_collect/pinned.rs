//! Selection collection that reads only mounted rows and pinned offscreen rows.
use std::collections::HashMap;
use std::collections::hash_map::Entry;

use super::super::{EndRef, MAX_VIRTUAL_COPY_BYTES, OffscreenText, TreeOrder, offscreen_piece};
use super::append_offscreen_piece;
use crate::el::virtual_list::VirtualList;
use crate::runtime::selectable::{CopyJoin, SelectedText, TextSelection};
use crate::runtime::{RuntimeCore, element_path};

/// Maximum slice, query, or child count served by the zero-allocation linear scan before building
/// a transient SipHash lookup index.
const LINEAR_SCAN_THRESHOLD: usize = 4;

enum TextSlots {
    One(usize),
    Many(Vec<usize>),
}

impl TextSlots {
    #[inline]
    fn push(&mut self, index: usize) {
        match self {
            Self::One(first) => *self = Self::Many(vec![*first, index]),
            Self::Many(indices) => indices.push(index),
        }
    }

    #[inline]
    fn as_slice(&self) -> &[usize] {
        match self {
            Self::One(index) => std::slice::from_ref(index),
            Self::Many(indices) => indices.as_slice(),
        }
    }
}

/// Ordered iterator over pinned [`OffscreenText`] entries for a single `row_key`.
pub(crate) enum RowTexts<'a> {
    Linear {
        texts: &'a [OffscreenText],
        row_key: &'a str,
    },
    Indexed {
        texts: &'a [OffscreenText],
        slots: &'a [usize],
    },
}

impl<'a> Iterator for RowTexts<'a> {
    type Item = &'a OffscreenText;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Self::Linear { texts, row_key } => {
                while let Some((first, rest)) = texts.split_first() {
                    *texts = rest;
                    if first.row_key == *row_key {
                        return Some(first);
                    }
                }
                None
            }
            Self::Indexed { texts, slots } => {
                let (&idx, rest) = slots.split_first()?;
                *slots = rest;
                let texts = *texts;
                texts.get(idx)
            }
        }
    }
}

impl DoubleEndedIterator for RowTexts<'_> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        match self {
            Self::Linear { texts, row_key } => {
                while let Some((last, rest)) = texts.split_last() {
                    *texts = rest;
                    if last.row_key == *row_key {
                        return Some(last);
                    }
                }
                None
            }
            Self::Indexed { texts, slots } => {
                let (&idx, rest) = slots.split_last()?;
                *slots = rest;
                let texts = *texts;
                texts.get(idx)
            }
        }
    }
}

/// Transient SipHash-backed index over `v.selection.pins.texts()` keyed by `row_key`.
///
/// Uses a zero-allocation linear scan when at most [`LINEAR_SCAN_THRESHOLD`] texts or queries
/// apply, and defers map construction until the second query so single-row early exits and
/// mounted-only spans allocate nothing.
pub(crate) enum PinnedTextIndex<'a> {
    Linear(&'a [OffscreenText]),
    Pending {
        texts: &'a [OffscreenText],
        probed: bool,
    },
    Indexed {
        texts: &'a [OffscreenText],
        by_row: HashMap<&'a str, TextSlots>,
    },
}

impl<'a> PinnedTextIndex<'a> {
    #[inline]
    pub(crate) fn new(texts: &'a [OffscreenText], max_queries: usize) -> Self {
        if texts.len() > LINEAR_SCAN_THRESHOLD && max_queries > LINEAR_SCAN_THRESHOLD {
            Self::Pending { texts, probed: false }
        } else {
            Self::Linear(texts)
        }
    }

    /// Returns the pinned texts for `row_key` in original slice order (also reversible), or
    /// `None` when `row_key` is absent (matching `Pins::has_text_row`).
    pub(crate) fn get<'q>(&'q mut self, row_key: &'q str) -> Option<RowTexts<'q>> {
        let to_build = match self {
            Self::Linear(texts) => return first_linear_slice(*texts, row_key),
            Self::Pending { texts, probed } if !*probed => {
                let texts = *texts;
                *probed = true;
                return first_linear_slice(texts, row_key);
            }
            Self::Pending { texts, .. } => Some(*texts),
            Self::Indexed { .. } => None,
        };
        if let Some(texts) = to_build {
            *self = Self::Indexed {
                texts,
                by_row: build_pinned_text_map(texts),
            };
        }
        match self {
            Self::Indexed { texts, by_row } => {
                let texts = *texts;
                by_row.get(row_key).map(|slots| RowTexts::Indexed {
                    texts,
                    slots: slots.as_slice(),
                })
            }
            Self::Linear(_) | Self::Pending { .. } => None,
        }
    }
}

#[inline]
fn first_linear_slice<'a>(texts: &'a [OffscreenText], row_key: &'a str) -> Option<RowTexts<'a>> {
    let start = texts.iter().position(|t| t.row_key == row_key)?;
    Some(RowTexts::Linear {
        texts: &texts[start..],
        row_key,
    })
}

fn build_pinned_text_map(texts: &[OffscreenText]) -> HashMap<&str, TextSlots> {
    let mut by_row: HashMap<&str, TextSlots> = HashMap::new();
    for (idx, t) in texts.iter().enumerate() {
        match by_row.entry(t.row_key.as_str()) {
            Entry::Vacant(slot) => {
                slot.insert(TextSlots::One(idx));
            }
            Entry::Occupied(mut slot) => {
                slot.get_mut().push(idx);
            }
        }
    }
    by_row
}

enum MountedRowState<'a> {
    Linear,
    Pending { probed: bool },
    Indexed(HashMap<&'a str, usize>),
}

/// Transient SipHash-backed index over one virtual list's non-exiting mounted children, keyed by
/// the encoded path segment following `list_path`.
///
/// Preserves `.find(...)` first-match semantics (skipping exiting subtrees) and avoids per-row
/// `node_path` allocations on both the linear and indexed paths.
pub(crate) struct MountedRowIndex<'a> {
    state: MountedRowState<'a>,
    escape_buf: String,
}

impl<'a> MountedRowIndex<'a> {
    #[inline]
    fn new(max_queries: usize, max_mounted: usize) -> Self {
        let state = if max_queries > LINEAR_SCAN_THRESHOLD && max_mounted > LINEAR_SCAN_THRESHOLD {
            MountedRowState::Pending { probed: false }
        } else {
            MountedRowState::Linear
        };
        Self { state, escape_buf: String::new() }
    }

    #[inline]
    pub(crate) fn for_span(
        max_queries: usize,
        v: &VirtualList,
        row_start: usize,
        row_end_excl: usize,
    ) -> Self {
        let overlap = v
            .range
            .end
            .min(row_end_excl)
            .saturating_sub(v.range.start.max(row_start));
        Self::new(max_queries, overlap.saturating_add(v.pinned_headers.len()))
    }

    pub(crate) fn find(
        &mut self,
        core: &'a RuntimeCore,
        list_node: usize,
        list_path: &str,
        row_key: &str,
    ) -> Option<usize> {
        let seg = encoded_row_segment(row_key, &mut self.escape_buf);
        match &mut self.state {
            MountedRowState::Linear => find_mounted_row_linear(core, list_node, list_path, seg),
            MountedRowState::Indexed(by_seg) => by_seg.get(seg).copied(),
            MountedRowState::Pending { probed } if !*probed => {
                *probed = true;
                find_mounted_row_linear(core, list_node, list_path, seg)
            }
            MountedRowState::Pending { .. } => {
                let built = build_mounted_row_map(
                    list_path,
                    core.tree
                        .children(list_node)
                        .map(|c| (c, core.tree.node(c).path.as_str(), core.subtree_exiting(c))),
                );
                match built {
                    Some(by_seg) => {
                        let hit = by_seg.get(seg).copied();
                        self.state = MountedRowState::Indexed(by_seg);
                        hit
                    }
                    None => {
                        self.state = MountedRowState::Linear;
                        find_mounted_row_linear(core, list_node, list_path, seg)
                    }
                }
            }
        }
    }
}

#[inline]
fn child_row_segment<'a>(list_path: &str, child_path: &'a str) -> Option<&'a str> {
    if list_path.is_empty() {
        Some(child_path)
    } else {
        child_path.strip_prefix(list_path)?.strip_prefix('/')
    }
}

#[inline]
fn encoded_row_segment<'a>(row_key: &'a str, escape_buf: &'a mut String) -> &'a str {
    if !element_path::key_needs_escape(row_key) {
        return row_key;
    }
    escape_buf.clear();
    element_path::push_segment(escape_buf, Some(row_key), 0);
    escape_buf.as_str()
}

#[inline]
fn find_mounted_row_linear(
    core: &RuntimeCore,
    list_node: usize,
    list_path: &str,
    seg: &str,
) -> Option<usize> {
    core.tree.children(list_node).find(|&c| {
        child_row_segment(list_path, core.tree.node(c).path.as_str()) == Some(seg)
            && !core.subtree_exiting(c)
    })
}

fn build_mounted_row_map<'a>(
    list_path: &str,
    children: impl IntoIterator<Item = (usize, &'a str, bool)>,
) -> Option<HashMap<&'a str, usize>> {
    let mut head = [("", 0usize); LINEAR_SCAN_THRESHOLD];
    let mut head_len = 0usize;
    let mut visited = 0usize;
    let mut map: Option<HashMap<&'a str, usize>> = None;
    for (node, child_path, exiting) in children {
        visited += 1;
        if exiting {
            continue;
        }
        let Some(seg) = child_row_segment(list_path, child_path) else {
            continue;
        };
        if let Some(by_seg) = map.as_mut() {
            by_seg.entry(seg).or_insert(node);
        } else if visited <= LINEAR_SCAN_THRESHOLD {
            head[head_len] = (seg, node);
            head_len += 1;
        } else {
            let mut by_seg = HashMap::with_capacity(head_len + LINEAR_SCAN_THRESHOLD);
            for &(k, n) in &head[..head_len] {
                by_seg.entry(k).or_insert(n);
            }
            by_seg.entry(seg).or_insert(node);
            map = Some(by_seg);
        }
    }
    if map.is_none() && visited > LINEAR_SCAN_THRESHOLD {
        let mut by_seg = HashMap::with_capacity(head_len);
        for &(k, n) in &head[..head_len] {
            by_seg.entry(k).or_insert(n);
        }
        return Some(by_seg);
    }
    map
}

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
    /// Collects all selected pieces and `CopyJoin` plain text between two pinned offscreen
    /// endpoints inside the same row of virtual list `vi`. Returns `None` when the endpoints lie
    /// in different rows or either pin slot is absent.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn collect_same_pinned_row(
        &self,
        vi: usize,
        ti0: usize,
        first_byte: usize,
        ti1: usize,
        last_byte: usize,
        g_path: &str,
        base_path: Option<&str>,
    ) -> Option<(Vec<SelectedText>, String, bool)> {
        let (_, v) = self.commit.virtuals.iter().nth(vi)?;
        let kept = v.selection.pins.texts();
        let row_key = &kept.get(ti0)?.row_key;
        if &kept.get(ti1)?.row_key != row_key {
            return None;
        }
        let (first_end, last_end) = (EndRef::Offscreen(vi, ti0), EndRef::Offscreen(vi, ti1));
        let (first_ord, last_ord) = (self.tree_order(first_end), self.tree_order(last_end));
        let (mut texts, mut out, mut byte_capped) = (Vec::new(), CopyJoin::default(), false);
        for (ti, t) in kept.iter().enumerate() {
            if &t.row_key != row_key || t.group_path.as_deref() != Some(g_path) {
                continue;
            }
            let end_ref = EndRef::Offscreen(vi, ti);
            let ord = self.tree_order(end_ref);
            if ord < first_ord || ord > last_ord {
                continue;
            }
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
            if capped {
                byte_capped = true;
                break;
            }
        }
        Some((texts, out.finish(), byte_capped))
    }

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
        let base_path = base.map(|b| self.tree.node(b).path.as_str());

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
            && let Some((texts, text, truncated)) =
                self.collect_same_pinned_row(vi0, ti0, first_byte, ti1, last_byte, g_path, base_path)
        {
            return (!text.is_empty()).then_some(TextSelection {
                texts,
                text,
                backward: self.selection_backward(),
                truncated,
            });
        }

        let g = self.selection_live(g_path)?;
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
        self.walk_mounted_range_pinned(g, &mut ctx);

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
            if len == 0 && let Some(spec) = self.tree.node(j).text() {
                let beside = ctx.prev_mounted.is_some_and(|p| self.beside(p, j));
                ctx.out.push_empty(spec, beside);
                ctx.prev_mounted = Some(j);
            }
            return false;
        }
        let piece = self.selected_piece(j, a..b, ctx.base);
        let Some(spec) = self.tree.node(j).text() else { return false };
        let beside = ctx.prev_mounted.is_some_and(|p| self.beside(p, j));
        let capped = ctx.out.push(spec, a..b, piece.text(), beside, MAX_VIRTUAL_COPY_BYTES);
        ctx.texts.push(piece);
        ctx.prev_mounted = Some(j);
        capped
    }

    fn walk_mounted_range_pinned(&self, root: usize, ctx: &mut PinnedCollectCtx<'_>) {
        let mut cur = self.tree.walk_preorder_skip(root);
        while !ctx.byte_capped
            && let Some(j) = cur.next()
        {
            let path = self.tree.node(j).path.as_str();
            if let Some(v) = self.commit.virtuals.get(path)
                && !self.subtree_exiting(j)
                && self.selection_allowed(j)
                && !v.selection.scope.inert
            {
                if !v.keys.is_empty()
                    && let Some((row_start, row_end)) =
                        self.list_row_span_in_range(j, v, &ctx.first_ord, &ctx.last_ord)
                {
                    self.walk_virtual_list_pinned(j, path, v, row_start, row_end, ctx);
                }
                cur.skip_subtree(j);
                continue;
            }
            if self.member(j, ctx.g) && self.append_mounted_pinned(j, ctx) {
                ctx.byte_capped = true;
                break;
            }
        }
    }

    fn walk_virtual_list_pinned(
        &self,
        list_node: usize,
        list_path: &str,
        v: &VirtualList,
        row_start: usize,
        row_end: usize,
        ctx: &mut PinnedCollectCtx<'_>,
    ) {
        let anc = self.list_ancestor_steps(list_node);
        let list_rank = self.tree_order_rank(list_node);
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
        let mut mounted_rows =
            MountedRowIndex::for_span(candidates.len(), v, row_start, row_end.saturating_add(1));
        let mut pinned_texts = PinnedTextIndex::new(v.selection.pins.texts(), candidates.len());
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
                let Some(row_node) =
                    mounted_rows.find(self, list_node, list_path, v.keys[r].as_str())
                else {
                    continue;
                };
                self.walk_mounted_range_pinned(row_node, ctx);
            } else if let Some(row_texts) = pinned_texts.get(v.keys[r].as_str()) {
                ctx.prev_mounted = None;
                let mut first_in_row = true;
                for t in row_texts {
                    if append_offscreen_piece(
                        &anc, list_rank, r, t, &mut first_in_row,
                        ctx.g_path, ctx.base_path,
                        &ctx.first_ord, ctx.first_byte, &ctx.last_ord, ctx.last_byte,
                        &mut ctx.out, Some(&mut ctx.texts),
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

#[cfg(test)]
mod index_tests {
    use super::{
        MountedRowIndex, MountedRowState, PinnedTextIndex, TextSlots, build_mounted_row_map,
        child_row_segment, encoded_row_segment,
    };
    use crate::el::{TextSpec, TextStr};
    use crate::runtime::element_path;
    use crate::runtime::selectable::virtual_selection::OffscreenText;

    fn make_text(row_key: &str, order_in_row: usize) -> OffscreenText {
        OffscreenText {
            list_path: String::from("/list"),
            row_key: String::from(row_key),
            row_index: 0,
            order_in_row,
            rel_path: format!("t{order_in_row}"),
            path: format!("/list/{row_key}/t{order_in_row}"),
            key: None,
            group_path: Some(String::from("/g")),
            spec: TextSpec::new(TextStr::from("")),
            tab_before: false,
        }
    }

    #[test]
    fn text_slots_preserve_insertion_order() {
        let mut slots = TextSlots::One(2);
        assert_eq!(slots.as_slice(), [2]);
        slots.push(7);
        slots.push(9);
        assert_eq!(slots.as_slice(), [2, 7, 9]);
        assert!(matches!(slots, TextSlots::Many(_)));
    }

    #[test]
    fn pinned_text_index_thresholds_and_duplicate_non_contiguous_order() {
        let empty = PinnedTextIndex::new(&[], 32);
        assert!(matches!(empty, PinnedTextIndex::Linear(_)));

        let small = [
            make_text("a", 0),
            make_text("b", 1),
            make_text("a", 2),
            make_text("c", 3),
        ];
        let mut small_idx = PinnedTextIndex::new(&small, 32);
        assert!(matches!(small_idx, PinnedTextIndex::Linear(_)));
        let small_a: Vec<usize> = small_idx.get("a").expect("a").map(|t| t.order_in_row).collect();
        assert_eq!(small_a, [0, 2]);
        let small_a_rev: Vec<usize> = small_idx.get("a").expect("a").rev().map(|t| t.order_in_row).collect();
        assert_eq!(small_a_rev, [2, 0]);
        assert!(small_idx.get("missing").is_none());

        let texts = [
            make_text("a", 0),
            make_text("b", 1),
            make_text("a", 2),
            make_text("c", 3),
            make_text("b", 4),
            make_text("a", 5),
        ];
        let low_budget = PinnedTextIndex::new(&texts, 4);
        assert!(matches!(low_budget, PinnedTextIndex::Linear(_)));

        let mut idx = PinnedTextIndex::new(&texts, 10);
        assert!(matches!(idx, PinnedTextIndex::Pending { probed: false, .. }));

        let first: Vec<usize> = idx.get("a").expect("a").map(|t| t.order_in_row).collect();
        assert_eq!(first, [0, 2, 5]);
        assert!(matches!(idx, PinnedTextIndex::Pending { probed: true, .. }));

        let b_rev: Vec<usize> = idx.get("b").expect("b").rev().map(|t| t.order_in_row).collect();
        assert_eq!(b_rev, [4, 1]);
        assert!(matches!(idx, PinnedTextIndex::Indexed { .. }));

        let a_fwd: Vec<usize> = idx.get("a").expect("a").map(|t| t.order_in_row).collect();
        let a_rev: Vec<usize> = idx.get("a").expect("a").rev().map(|t| t.order_in_row).collect();
        let c_fwd: Vec<usize> = idx.get("c").expect("c").map(|t| t.order_in_row).collect();
        assert_eq!(a_fwd, [0, 2, 5]);
        assert_eq!(a_rev, [5, 2, 0]);
        assert_eq!(c_fwd, [3]);
        assert!(idx.get("missing").is_none());

        if let PinnedTextIndex::Indexed { by_row, .. } = &idx {
            assert!(matches!(by_row.get("c"), Some(TextSlots::One(3))));
            assert!(matches!(by_row.get("a"), Some(TextSlots::Many(_))));
        }
    }

    #[test]
    fn mounted_row_index_first_match_exiting_and_escaped_keys() {
        assert!(matches!(MountedRowIndex::new(4, 10).state, MountedRowState::Linear));
        assert!(matches!(MountedRowIndex::new(10, 4).state, MountedRowState::Linear));
        assert!(matches!(
            MountedRowIndex::new(5, 5).state,
            MountedRowState::Pending { probed: false }
        ));

        let small = [
            (1, "/list/r0", false),
            (2, "/list/r1", false),
            (3, "/list/r2", false),
            (4, "/list/r3", false),
        ];
        assert!(build_mounted_row_map("/list", small).is_none());

        let children = [
            (10, "/list/dup", true),
            (11, "/list/dup", false),
            (12, "/list/dup", false),
            (13, "/list2/r0", false),
            (14, "/list", false),
            (15, "/list/#!a%2Fb", false),
            (16, "/list/a/b", false),
        ];
        let map = build_mounted_row_map("/list", children).expect("indexed above threshold");
        assert_eq!(map.get("dup"), Some(&11));
        assert_eq!(map.get("r0"), None);
        assert_eq!(map.get("#!a%2Fb"), Some(&15));

        let mostly_exiting = [
            (1, "/list/a", true),
            (2, "/list/a", false),
            (3, "/list/a", false),
            (4, "/list/b", true),
            (5, "/list/c", true),
        ];
        let sparse = build_mounted_row_map("/list", mostly_exiting).expect("indexed past threshold");
        assert_eq!(sparse.get("a"), Some(&2));
        assert_eq!(sparse.len(), 1);

        let all_exiting = [(1, "/list/a", true); 5];
        let empty = build_mounted_row_map("/list", all_exiting).expect("empty map avoids rescan");
        assert!(empty.is_empty());

        let mut buf = String::new();
        for list_path in ["", "/list", "/"] {
            for key in ["r0", "", "a/b", "#0", "#p", "#p2", "#!raw", "a%2Fb", "a/b%c"] {
                let full = element_path::node_path(list_path, Some(key), 0);
                let seg = encoded_row_segment(key, &mut buf);
                assert_eq!(child_row_segment(list_path, &full), Some(seg));
                if list_path == "/list" && key == "a/b" {
                    assert_eq!(map.get(seg), Some(&15));
                }
            }
        }
    }
}
