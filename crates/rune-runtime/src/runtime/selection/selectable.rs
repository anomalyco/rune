//! Read-only text people can select and copy (`El::selectable`), as SwiftUI's
//! `.textSelection(.enabled)` does on the Mac. It shares the text fields' machinery: Parley's
//! layout hit-tests the pointer into byte offsets, the highlight is the fields' own selection
//! boxes (`push_selection`), and copying goes through `Tx::copy`. The selection lives here, not in
//! app state, so selecting never re-runs the view or re-lays out the text.
//!
//! One text holds the selection at a time, or one selection group (`El::selection_group`): the
//! anchor is in one of its texts, the focus in another, and every text of the group between them
//! in tree order is selected whole. A press elsewhere clears it, as does focus moving to another
//! element. The selection is byte offsets into the texts' content; a view that changes the
//! selected part of a text drops it, while text appended after it (a message streaming in)
//! keeps it.
//!
//! Code reads the selection with `Tx::text_selection` and sets it with `Tx::select_text`,
//! `Tx::select_all_text` and `Tx::clear_text_selection`; an `El::selection_copy` element
//! decides what copying a selection inside it takes.
use super::*;
use std::ops::Range;

/// A secondary press outside the selection selects the word under it first: AppKit text does,
/// Chromium on Windows and Linux doesn't.
const SECONDARY_SELECTS_WORD: bool = cfg!(target_os = "macos");

#[doc(hidden)] pub mod bands;
#[path = "caret_browse/mod.rs"]
#[doc(hidden)] pub mod caret_browse;
#[path = "copy_html.rs"]
#[doc(hidden)] pub mod copy_html;
#[path = "copy_join.rs"]
#[doc(hidden)] pub mod copy_join;
#[path = "edge_scroll.rs"]
#[doc(hidden)] pub mod edge_scroll;
#[path = "freeze.rs"]
#[doc(hidden)] pub mod freeze;
#[path = "phase.rs"]
#[doc(hidden)] pub mod phase;
#[path = "toolbar.rs"]
#[doc(hidden)] pub mod selection_toolbar;
#[path = "text_selection.rs"]
#[doc(hidden)] pub mod text_selection;
#[doc(hidden)] pub mod runs;
#[doc(hidden)] pub mod units;
#[doc(hidden)] pub use bands::{group_bands, pick_band_text};
#[doc(hidden)] pub use copy_join::CopyJoin;
#[doc(hidden)] pub use text_selection::LazyVirtualSelection;
#[doc(hidden)] pub use text_selection::{Heard, Snapshot};
pub use text_selection::{
    SelectedText, SelectionChange, TextSelection, VirtualDocumentCopyRange, VirtualDocumentEndpoint,
};
#[doc(hidden)] pub use runs::clamp_vertical_overlap;
#[doc(hidden)] pub use runs::{push_field_selection, push_selection};
#[doc(hidden)] pub use units::floor_boundary;
#[doc(hidden)] pub use units::{Unit, extend, unit_at, with_trailing_space};

/// `now` still reads as `then` did up to byte `upto`: text added after it (streaming in) keeps
/// a selection, a change inside it doesn't. With nothing selected in it (`upto` 0) only text
/// appended keeps it.
#[doc(hidden)] pub fn kept(then: &str, now: &str, upto: usize) -> bool {
    if upto == 0 { return now.starts_with(then); }
    then.get(..upto).is_some_and(|a| now.get(..upto) == Some(a))
}

/// `r`, a word, without the [`El::uncopied`] bytes at its ends, unless that leaves nothing.
#[doc(hidden)] pub fn trim_uncopied(uncopied: &[(u32, u32)], (mut a, mut b): (usize, usize)) -> (usize, usize) {
    let r0 = (a, b);
    while let Some(&(_, e)) = uncopied.iter().find(|r| (r.0 as usize) <= a && a < r.1 as usize && a < b) { a = (e as usize).min(b); }
    while let Some(&(st, _)) = uncopied.iter().find(|r| (r.0 as usize) < b && b <= r.1 as usize && a < b) { b = (st as usize).max(a); }
    if a < b { (a, b) } else { r0 }
}

/// Widens a non-empty [`El::uncopied`] byte span to UTF-8 character boundaries in `text`.
fn uncopied_char_span(text: &str, (raw_s, raw_e): (u32, u32)) -> Option<(usize, usize)> {
    if raw_s >= raw_e {
        return None;
    }
    let len = text.len();
    let s = text.floor_char_boundary((raw_s as usize).min(len));
    let e = text.ceil_char_boundary((raw_e as usize).min(len));
    (s < e).then_some((s, e))
}

/// Like [`trim_uncopied`], aligning endpoints with `floor_char_boundary` and each [`El::uncopied`]
/// span with `floor_char_boundary` start and `ceil_char_boundary` end inside `text`.
#[doc(hidden)] pub fn trim_uncopied_in(
    text: &str,
    uncopied: &[(u32, u32)],
    (raw_a, raw_b): (usize, usize),
) -> (usize, usize) {
    let len = text.len();
    let mut a = text.floor_char_boundary(raw_a.min(len));
    let mut b = text.floor_char_boundary(raw_b.min(len));
    let r0 = (a, b);
    if a >= b || uncopied.is_empty() {
        return r0;
    }
    while let Some(e) = uncopied.iter().find_map(|&r| {
        let (s, e) = uncopied_char_span(text, r)?;
        (s <= a && a < e && a < b).then_some(e)
    }) {
        a = e.min(b);
    }
    while let Some(s) = uncopied.iter().find_map(|&r| {
        let (s, e) = uncopied_char_span(text, r)?;
        (s < b && b <= e && a < b).then_some(s)
    }) {
        b = s.max(a);
    }
    if a < b { (a, b) } else { r0 }
}

/// Like [`TextSpec::copy_slice`], widening any unaligned [`El::uncopied`] span with
/// [`uncopied_char_span`] so copied text stays consistent with [`trim_uncopied_in`].
#[doc(hidden)] pub fn copy_slice_aligned(spec: &TextSpec, start: usize, end: usize) -> Option<String> {
    copy_slice_aligned_capped(spec, start, end, usize::MAX).map(|(s, _)| s)
}

/// Like [`copy_slice_aligned`], stopping at `max_bytes` UTF-8 bytes on a character boundary
/// without materializing the full slice first. Returns `(text, truncated)`.
#[doc(hidden)] pub fn copy_slice_aligned_capped(spec: &TextSpec, start: usize, end: usize, max_bytes: usize) -> Option<(String, bool)> {
    if spec.redacted { return None; }
    if end <= start { return Some((String::new(), false)); }
    let raw = spec.content_str();
    let uncopied = &spec.cold.uncopied;
    if !uncopied.iter().any(|&(s, e)| {
        s < e && (!raw.is_char_boundary(s as usize) || !raw.is_char_boundary(e as usize))
    }) {
        return spec.copy_slice_capped(start as u32, end as u32, max_bytes);
    }
    let mut cuts: Vec<(usize, usize)> = uncopied
        .iter()
        .filter_map(|&r| uncopied_char_span(raw, r))
        .filter(|&(s, e)| e > start && s < end)
        .collect();
    rune_core::sort::small_sort_unstable_by(&mut cuts, |a, b| a.0 < b.0);
    let push = |out: &mut String, a: usize, b: usize| -> Option<bool> {
        let (seg, cut) = spec.copy_slice_capped(a as u32, b as u32, max_bytes.saturating_sub(out.len()))?;
        if out.is_empty() { *out = seg; } else { out.push_str(&seg); }
        Some(cut)
    };
    let mut out = String::new();
    let mut at = start;
    for (s, e) in cuts {
        if e <= at { continue; }
        if s > at && push(&mut out, at, s)? { return Some((out, true)); }
        at = e.min(end);
    }
    let cut = at < end && push(&mut out, at, end)?;
    Some((out, cut))
}

/// Node `i`'s selected bytes among `ranges` (from `selection_ranges`).
#[doc(hidden)] pub fn range_in(ranges: &[(usize, usize, usize)], i: usize) -> Option<(usize, usize)> {
    ranges.iter().find(|r| r.0 == i).map(|r| (r.1, r.2))
}

/// Whether `a` and `b` have the same keyed segments and the same unkeyed tail after their last
/// key, so a keyed text keeps its selection when a sibling shifts an unkeyed ancestor's index.
#[doc(hidden)] pub fn same_keyed_path(a: &str, b: &str) -> bool {
    fn split(p: &str) -> Option<(&str, &str)> {
        let seg_end = |start: usize| start + p[start..].find('/').unwrap_or(p.len() - start);
        let end = p.rmatch_indices('/').find_map(|(i, _)| {
            let end = seg_end(i + 1);
            (!element_path::is_unkeyed_segment(&p[i + 1..end])).then_some(end)
        }).or_else(|| {
            let end = seg_end(0);
            (!element_path::is_unkeyed_segment(&p[..end])).then_some(end)
        })?;
        Some((&p[..end], &p[end..]))
    }
    let (Some((ka, ta)), Some((kb, tb))) = (split(a), split(b)) else { return false };
    ta == tb && ka.split('/').filter(|s| !element_path::is_unkeyed_segment(s))
        .eq(kb.split('/').filter(|s| !element_path::is_unkeyed_segment(s)))
}

/// Orders `selection_group` boxes by top edge (`f32::total_cmp`), then node index.
fn group_box_lt(a: &(usize, [f32; 4]), b: &(usize, [f32; 4])) -> bool {
    (rune_core::sort::f32_sort_key(a.1[1]), a.0) < (rune_core::sort::f32_sort_key(b.1[1]), b.0)
}

impl RuntimeCore {
    #[doc(hidden)] pub fn is_selectable(&self, i: usize) -> bool {
        let n = &self.tree.nodes[i];
        n.input.is_none()
            && n.text().is_some_and(|t| t.selectable && !t.redacted)
            && !self.is_text_hidden(i)
    }

    #[doc(hidden)] pub fn live(&self, path: &str) -> Option<usize> {
        self.tree.find_path(path, |i| !self.subtree_exiting(i) && self.allowed(i))
    }

    #[track_caller]
    #[doc(hidden)] pub fn content_of(&self, i: usize) -> &str {
        self.tree.nodes[i].text().map_or("", |t| t.content_str())
    }

    /// The selection group node `i` is in: its nearest `El::selection_group` ancestor.
    #[doc(hidden)] pub fn group_of(&self, i: usize) -> Option<usize> {
        std::iter::successors(self.tree.nodes[i].parent(), |&p| self.tree.nodes[p].parent()).find(|&p| self.tree.nodes[p].selection_group())
    }

    /// Node `j` is a selectable text of group `g` (not of a group inside it).
    #[doc(hidden)] pub fn member(&self, j: usize, g: usize) -> bool {
        self.is_selectable(j) && self.group_of(j) == Some(g) && !self.subtree_exiting(j) && self.selection_allowed(j)
    }

    /// Group `g`'s selectable texts, in tree order.
    #[doc(hidden)] pub fn group_texts(&self, g: usize) -> Vec<usize> {
        // Nodes are in tree order, so a subtree is the run after its root.
        let inside = |j: usize| std::iter::successors(self.tree.nodes[j].parent(), |&p| self.tree.nodes[p].parent()).any(|p| p == g);
        (g + 1..self.tree.nodes.len()).take_while(|&j| inside(j)).filter(|&j| self.member(j, g)).collect()
    }

    /// The range of `unit` at byte `at` of node `i`'s text, a word without uncopied ends.
    #[doc(hidden)] pub fn unit_in(&self, i: usize, at: usize, unit: Unit) -> (usize, usize) {
        let content = self.content_of(i);
        let r = unit_at(content, at, unit);
        match (unit, self.tree.nodes[i].text()) {
            (Unit::Word, Some(t)) if !t.cold.uncopied.is_empty() => trim_uncopied_in(content, &t.cold.uncopied, r),
            _ => r,
        }
    }

    /// The node holding the anchor, while it's still there, still selectable and still reads as
    /// it did up to the selection.
    #[doc(hidden)] pub fn selection_holder(&self) -> Option<usize> {
        use virtual_selection::EndRef;
        let h = self.selection_holder_end()?;
        match h {
            EndRef::Mounted(i) => Some(i),
            EndRef::Offscreen(vi, ti) => match self.focus_holder_end(h) {
                Some(EndRef::Mounted(j)) => Some(j),
                _ => self.end_group_path(h).and_then(|g| self.selection_live(g)).or_else(|| self.selection_live(&self.offscreen_text(vi, ti).list_path)),
            },
        }
    }

    /// Every text the selection covers with its selected bytes, in tree order, none empty.
    #[doc(hidden)] pub fn selection_ranges_impl(&self) -> Vec<(usize, usize, usize)> {
        use virtual_selection::EndRef;
        if self.is_host_selection() { return self.host_selection_ranges(); }
        let Some(h) = self.selection_holder_end() else { return Vec::new() };
        let Some(f) = self.focus_holder_end(h) else { return Vec::new() };
        let Some(sel) = self.edit.selectable.phase.selection() else { return Vec::new() };
        if f == h {
            let EndRef::Mounted(i) = h else { return Vec::new() };
            let (a, b) = (sel.anchor.min(sel.focus), sel.anchor.max(sel.focus));
            return if a < b && b <= self.content_of(i).len() { vec![(i, a, b)] } else { Vec::new() };
        }
        let ((first, a), (last, b)) = if self.tree_order(h) < self.tree_order(f) {
            ((h, sel.anchor), (f, sel.focus))
        } else {
            ((f, sel.focus), (h, sel.anchor))
        };
        let Some(g_path) = self.end_group_path(h) else { return Vec::new() };
        let Some(g) = self.selection_live(g_path) else { return Vec::new() };
        if let (EndRef::Mounted(i0), EndRef::Mounted(i1)) = (first, last) {
            return (i0..=i1).filter(|&j| self.member(j, g)).filter_map(|j| {
                let len = self.content_of(j).len();
                let (a, b) = (if j == i0 { a.min(len) } else { 0 }, if j == i1 { b.min(len) } else { len });
                (a < b).then_some((j, a, b))
            }).collect();
        }
        let (first_ord, last_ord) = (self.tree_order(first), self.tree_order(last));
        self.group_texts(g).into_iter().filter_map(|j| {
            let end_j = EndRef::Mounted(j);
            let ord = self.tree_order(end_j);
            if ord < first_ord || ord > last_ord { return None; }
            let len = self.content_of(j).len();
            let (a, b) = (if end_j == first { a.min(len) } else { 0 }, if end_j == last { b.min(len) } else { len });
            (a < b).then_some((j, a, b))
        }).collect()
    }

    /// The text holding the selection's anchor and its selected byte range there (empty after a
    /// single click), for tests and tools.
    pub fn text_selection(&self) -> Option<(&str, std::ops::Range<usize>)> {
        let h = self.selection_holder_end()?;
        let sel = self.edit.selectable.phase.selection()?;
        let range = match &sel.far {
            None => sel.anchor.min(sel.focus)..sel.anchor.max(sel.focus),
            Some(_) => {
                let f = self.focus_holder_end(h)?;
                if f == h {
                    sel.anchor.min(sel.focus)..sel.anchor.max(sel.focus)
                } else {
                    let len = self.end_content(h).len();
                    let (a, b) = if self.tree_order(h) < self.tree_order(f) {
                        (sel.anchor.min(len), len)
                    } else {
                        (0, sel.anchor.min(len))
                    };
                    if a < b { a..b } else { sel.anchor..sel.anchor }
                }
            }
        };
        Some((sel.path.as_str(), range))
    }

    /// The selected text as drawn, as copying puts it on the clipboard without an
    /// [`El::selection_copy`] (as authored, before `El::text_case`). Across a selection group's
    /// texts: a newline between texts, a tab between texts side by side (table cells).
    ///
    /// When the selection spans unbuilt rows of an [`El::virtual_rows`] or [`El::virtualize`]
    /// list, those rows are built on demand (view only: no layout, mount or GPU) to collect their
    /// selectable text in tree order. On-demand collection is bounded to 10,000 unbuilt rows and
    /// 4 MiB of UTF-8 text; past either cap, collection stops building further unbuilt rows and
    /// truncates the returned string on a character boundary.
    #[doc(hidden)] pub fn selected_text(&self, app: &dyn ViewDriver) -> Option<String> {
        if self.is_host_selection() {
            return self.collect_host_selection(app, None).map(|s| s.text);
        }
        if self.selection_spans_unmounted() {
            return self.collect_virtual_selection(app, None).map(|s| s.text);
        }
        let out = self.joined(&self.selection_ranges());
        (!out.is_empty()).then_some(out)
    }

    /// The selection as [`Tx::text_selection`] reads it, `None` with nothing selected.
    #[doc(hidden)] pub fn selection(&self, app: &dyn ViewDriver) -> Option<TextSelection> {
        if self.is_host_selection() {
            if let Some(lazy) = self.lazy_virtual_selection().filter(LazyVirtualSelection::has_provider)
                && let Some(sel) = lazy.try_provider_selection()
            {
                return Some(sel);
            }
            return self.collect_host_selection(app, None);
        }
        if self.selection_spans_unmounted() {
            if let Some(lazy) = self.lazy_virtual_selection().filter(LazyVirtualSelection::has_provider)
                && let Some(sel) = lazy.try_provider_selection()
            {
                return Some(sel);
            }
            return self.collect_virtual_selection(app, None);
        }
        let ranges = self.selection_ranges();
        if ranges.is_empty() { return None; }
        let texts = ranges.iter().map(|&(i, a, b)| self.selected_piece(i, a..b, None)).collect();
        Some(TextSelection { texts, text: self.joined(&ranges), backward: self.selection_backward(), truncated: false })
    }

    /// Node `i` as a [`SelectedText`] with `range` selected, its path relative to `base`'s.
    #[doc(hidden)] pub fn selected_piece(&self, i: usize, range: Range<usize>, base: Option<usize>) -> SelectedText {
        let n = &self.tree.nodes[i];
        let path = match base {
            Some(b) if b == i => String::new(),
            Some(b) => n.path.strip_prefix(self.tree.nodes[b].path.as_str()).and_then(|p| p.strip_prefix('/')).unwrap_or(&n.path).to_owned(),
            None => n.path.to_string(),
        };
        let raw = self.content_of(i);
        let len = raw.len();
        let (full_a, full_b) = n.text().filter(|t| !t.cold.uncopied.is_empty())
            .map_or((0, len), |t| trim_uncopied_in(raw, &t.cold.uncopied, (0, len)));
        let whole = !range.is_empty() && len > 0 && range.start <= full_a && range.end >= full_b;
        let text = n.text().and_then(|t| copy_slice_aligned(t, range.start, range.end)).unwrap_or_default();
        let content = raw.get(range.clone()).unwrap_or_default().to_owned();
        SelectedText { path, key: n.key.as_deref().map(str::to_owned), range, len, whole, text, content }
    }

    /// What copying the selection puts on the clipboard: the nearest [`El::selection_copy`]
    /// around it says, else the text as drawn.
    #[cfg(any(any(test, feature = "test-helpers"), target_arch = "wasm32"))]
    #[doc(hidden)] pub fn copy_text(&self, app: &dyn ViewDriver) -> Option<String> {
        self.copy_content(app).map(|(text, _)| text)
    }

    /// The text and HTML copying puts on the clipboard: the nearest ancestor around the selection
    /// carrying [`El::selection_copy`] or [`El::selection_copy_html`] when it answers (using the
    /// drawn text when only `selection_copy_html` is set, and the drawn HTML when only
    /// `selection_copy` is set), else the text as drawn and its HTML.
    #[doc(hidden)] pub fn copy_content(&self, app: &dyn ViewDriver) -> Option<(String, Option<String>)> {
        if self.is_host_selection() {
            return self.copy_host_content(app);
        }
        if let Some(text) = self.try_virtual_document_copy() {
            return Some((text, None));
        }
        if self.selection_spans_unmounted() {
            return self.copy_virtual_content(app);
        }
        let ranges = self.selection_ranges();
        let (&(first, ..), &(last, ..)) = (ranges.first()?, ranges.last()?);
        let drawn = self.joined(&ranges);
        if let Some(p) = self.tree.selection_copy_provider(first, last) {
            let g = self.group_of(first);
            let texts = (p..self.tree.nodes.len())
                .take_while(|&j| self.tree.is_descendant(j, p))
                .filter(|&j| self.is_selectable(j) && !self.subtree_exiting(j) && self.selection_allowed(j))
                .filter(|&j| match g { Some(g) => self.group_of(j) == Some(g), None => j == first })
                .map(|j| self.selected_piece(j, range_in(&ranges, j).map_or(0..0, |(a, b)| a..b), Some(p)))
                .collect();
            let sel = TextSelection { texts, text: drawn.clone(), backward: self.selection_backward(), truncated: false };
            if let Some(res) = self.run_selection_copy_hooks(p, &sel) {
                return Some(res);
            }
        }
        (!drawn.is_empty()).then(|| (drawn, self.copy_html()))
    }

    /// Joins mounted selected `ranges` in tree order, preserving intervening empty text nodes in
    /// the same selection group as line breaks without including them in `on_piece`.
    #[doc(hidden)] pub fn join_mounted_ranges(
        &self,
        ranges: &[(usize, usize, usize)],
        max_bytes: usize,
        mut on_piece: impl FnMut(usize, Range<usize>, &str),
    ) -> (String, bool) {
        if ranges.is_empty() {
            return (String::new(), false);
        }
        let (first_i, last_i) = (ranges[0].0, ranges[ranges.len() - 1].0);
        let g = self.group_of(first_i);
        let mut out = CopyJoin::default();
        let mut prev: Option<usize> = None;
        let mut rk = 0usize;
        let mut capped = false;
        for j in first_i..=last_i {
            let remaining = max_bytes.saturating_sub(out.text().len());
            if ranges.get(rk).is_some_and(|r| r.0 == j) {
                let (_, a, b) = ranges[rk];
                rk += 1;
                let Some(spec) = self.tree.nodes[j].text() else { continue };
                let Some((piece, piece_capped)) = copy_slice_aligned_capped(spec, a, b, remaining) else { continue };
                if piece.is_empty() && piece_capped { capped = true; break; }
                capped = out.push(spec, a..b, &piece, prev.is_some_and(|p| self.beside(p, j)), max_bytes) || piece_capped;
                on_piece(j, a..b, &piece);
                prev = Some(j);
                if capped {
                    break;
                }
            } else if remaining > 0 && g.is_some_and(|g| self.member(j, g)) && self.content_of(j).is_empty() {
                let Some(spec) = self.tree.nodes[j].text() else { continue };
                out.push_empty(spec, prev.is_some_and(|p| self.beside(p, j)));
                prev = Some(j);
            }
        }
        (out.finish(), capped)
    }

    /// The texts of `ranges` joined as copying joins them.
    fn joined(&self, ranges: &[(usize, usize, usize)]) -> String {
        self.join_mounted_ranges(ranges, usize::MAX, |_, _, _| {}).0
    }

    /// Text `i` was drawn beside text `p` on the same line, past it on either side: a table row's
    /// cells, which a right-to-left table draws from the right.
    #[doc(hidden)] pub fn beside(&self, p: usize, i: usize) -> bool {
        let (pb, nb) = (self.drawn_box(p), self.drawn_box(i));
        nb[1] < pb[3] - 0.5 && (nb[0] >= pb[2] - 0.5 || nb[2] <= pb[0] + 0.5)
    }

    /// Selects from the start of text `first` to the end of text `last`, a later text of its
    /// selection group or `first` itself.
    #[doc(hidden)] pub fn select_span(&mut self, first: usize, last: usize) {
        use virtual_selection::EndRef;
        self.select_span_ends(EndRef::Mounted(first), EndRef::Mounted(last));
    }

    /// The held press is selecting text by dragging, and has selected some.
    #[doc(hidden)] pub fn selected_by_drag(&self) -> bool {
        self.edit.selectable.phase.dragging() && self.pointer.press_held().is_some_and(|h| h.moved) && (!self.selection_ranges().is_empty() || self.has_nonempty_selection())
    }

    #[doc(hidden)] pub fn clear_text_selection_impl(&mut self) {
        self.select_step(phase::Event::Clear);
    }

    /// Steps the selection's phase and carries out what it asks for.
    #[doc(hidden)] pub fn select_step(&mut self, event: phase::Event<'_>) {
        // Plain tap / click release with no active selection, edge scroll, pending virtual caret
        // seek, or frozen text snapshot is a no-op outside sticky caret metadata.
        if matches!(event, phase::Event::Release)
            && matches!(self.edit.selectable.phase, phase::Phase::Empty)
            && self.edit.selectable.edge.is_idle()
            && !self.edit.selectable.pending_move.is_seeking()
            && self.edit.selectable.frozen_texts.is_empty()
        {
            self.edit.selectable.goal_x = None;
            self.edit.selectable.affinity = crate::text::Affinity::Downstream;
            return;
        }
        // Only the held press's own drag keeps the list scrolling at its edge.
        if !matches!(event, phase::Event::Drag { .. }) { self.edit.stop_edge_scroll(); }
        self.edit.selectable.goal_x = None;
        self.edit.selectable.affinity = crate::text::Affinity::Downstream;
        self.cancel_pending_caret();
        let before = self.edit.selectable.phase.selection().map(|s| {
            (s.path.clone(), s.anchor, s.focus, s.far.as_ref().map(|f| f.path.clone()))
        });
        let effects = phase::step(&mut self.edit.selectable.phase, event);
        let after = self.edit.selectable.phase.selection().map(|s| {
            (s.path.as_str(), s.anchor, s.focus, s.far.as_ref().map(|f| f.path.as_str()))
        });
        let same = match (&before, &after) {
            (None, None) => true,
            (Some((bp, ba, bf, bfar)), Some((ap, aa, af, afar))) => {
                bp.as_str() == *ap && *ba == *aa && *bf == *af && bfar.as_deref() == *afar
            }
            _ => false,
        };
        let cancelled_drag = if !same {
            self.edit.selectable.bump_revision();
            self.edit.text_drag.cancel_selectable()
        } else {
            false
        };
        self.carry_select(effects);
        self.sync_frozen_selection();
        if cancelled_drag {
            self.finish_cancelled_text_drag();
        }
    }

    fn carry_select(&mut self, effects: crate::machine::Effects<phase::Effect>) {
        for effect in effects {
            match effect {
                phase::Effect::SyncPins => self.sync_selection_pins(),
                phase::Effect::Seal => self.seal_between(),
            }
        }
    }

    /// Byte offset of node `i`'s text under window point (x, y), where it was drawn this frame.
    #[doc(hidden)] pub fn text_index_at(&self, i: usize, x: f32, y: f32) -> Option<usize> {
        let n = &self.tree.nodes[i];
        let spec = n.text()?;
        let z = self.paint.drawn_scale.get(i).copied().unwrap_or(1.0).max(1e-4);
        let (rect, x, y) = self.unturned_box_and_point(i, x, y);
        let ins = self.tree.tables.node_inset(n);
        if let Some(pt) = spec.positioned() {
            let tf = super::positioned::PositionedTransform::from_window_box(ins, pt, rect, z);
            let [sx, sy] = tf.to_source(x, y)?;
            return Some(pt.hit(sx, sy).0);
        }
        let flow = n.text_layout()?.view();
        let s = self.env.scale;
        let [ox, oy] = links::origin(ins, spec, flow, rect, s, z);
        let px = s / z;
        let at = flow.hit((x - ox) * px, (y - oy) * px).index;
        Some(n.elided.map_or(at, |e| e.content(at)).min(spec.content.len()))
    }

    /// The text of group `g` a drag from `anchor` reaches at (x, y), and the byte there. Texts
    /// whose boxes overlap vertically past rounding (a table row's cells) form a band; in a band
    /// the point prefers a box containing it, then nearest across, then nearest vertically, then
    /// `anchor` on exact overlap ties. Between bands a drag down stops at the end of the band
    /// above, and a drag up at the start of the band below, so it reaches no further than the
    /// pointer has.
    #[doc(hidden)] pub fn group_point(&self, g: usize, anchor: virtual_selection::EndRef, x: f32, y: f32) -> Option<(usize, usize)> {
        use virtual_selection::EndRef;
        let mut boxes: Vec<_> = self.group_texts(g).into_iter().filter_map(|j| Some((j, self.shown_box(j)?))).collect();
        rune_core::sort::small_sort_unstable_by(&mut boxes, group_box_lt);
        let bands = group_bands(&boxes);
        let anchor_node = match anchor { EndRef::Mounted(i) => Some(i), EndRef::Offscreen(..) => None };
        if let Some(j) = pick_band_text(&boxes, &bands, anchor_node, x, y) {
            return Some((j, self.text_index_at(j, x, y)?));
        }
        let texts = |b: &(f32, f32, usize, usize)| boxes[b.2..b.3].iter().map(|t| t.0);
        let above = bands.iter().rev().find(|b| b.1 <= y);
        let below = bands.iter().find(|b| b.0 > y);
        match (above, below) {
            (a, Some(b)) if a.is_none() || self.tree_order(EndRef::Mounted(texts(b).min()?)) <= self.tree_order(anchor) => {
                Some((texts(b).min()?, 0))
            }
            (Some(a), _) => texts(a).max().map(|j| (j, self.content_of(j).len())),
            _ => None,
        }
    }

    /// The part of text `j` (x0, y0, x1, y1) that shows inside the clips around it, None when
    /// none does. Text clipped out of sight can lie under the words that show (a folded part
    /// above them, or the hidden lines of a long folded prompt), and a drag that reached it
    /// selected everything between it and the press.
    #[doc(hidden)] pub fn shown_box(&self, j: usize) -> Option<[f32; 4]> {
        if self.is_text_hidden(j) { return None; }
        let r = self.drawn_box(j);
        if !self.tree.built || self.paint.inh_scratch.len() != self.tree.nodes.len() {
            return Some(r);
        }
        if self.paint.drawn.get(j).is_none_or(|d| d[2] <= 0.0 || d[3] <= 0.0) {
            return None;
        }
        let c = self.presented_clip_for(j, self.screen_clip_of_parent(Some(j)).map(|v| v / self.env.scale), true);
        let v = [r[0].max(c[0]), r[1].max(c[1]), r[2].min(c[2]), r[3].min(c[3])];
        (v[0] < v[2] && v[1] < v[3]).then_some(v)
    }

    /// Snapshot of an in-progress text selection drag's endpoints, used to detect whether a
    /// pointer move changed the painted selection.
    #[doc(hidden)] pub fn selection_drag_snapshot(&self) -> Option<(usize, usize, Option<String>)> {
        let phase::Phase::Dragging { selection, .. } = &self.edit.selectable.phase else { return None };
        Some((selection.anchor, selection.focus, selection.far.as_ref().map(|f| f.path.clone())))
    }

    /// The held press moved: extend the selection it started to the pointer, by its unit, into
    /// the other texts of its selection group. The press itself may belong to an ancestor (a
    /// clickable row), so this follows the selection's own text.
    #[doc(hidden)] pub fn selection_drag_impl(&mut self, x: f32, y: f32) {
        use virtual_selection::EndRef;
        let Some((selection, unit, armed)) = self.edit.selectable.phase.drag_selection() else { return };
        match armed {
            Some(phase::Arm::HeldSlop)
                if !self.pointer.press_held().is_some_and(|h| h.moved && h.hit != crate::runtime::capture::Hit::Cancelled) =>
            {
                return;
            }
            Some(phase::Arm::GroupSpace(ax, ay))
                if self.pointer.press_held().is_some_and(|h| h.hit == crate::runtime::capture::Hit::Cancelled)
                    || crate::runtime::press_run::within_drag_slop_of((ax, ay), (x, y), false, None) =>
            {
                return;
            }
            _ => {}
        }
        let (origin, armed_path) = (selection.origin, armed.is_some().then(|| selection.path.clone()));
        let h = match armed_path {
            Some(path) => self.live(&path).filter(|&i| self.is_selectable(i)).map(EndRef::Mounted),
            None => self.selection_holder_end(),
        };
        let Some(h) = h else { self.clear_text_selection(); return };
        let g = self.end_group_path(h).and_then(|gp| self.live(gp));
        let Some((j, at)) = (match (g, h) {
            (Some(g), _) => self.group_point(g, h, x, y),
            (None, EndRef::Mounted(hi)) => self.text_index_at(hi, x, y).map(|at| (hi, at)),
            (None, EndRef::Offscreen(..)) => None,
        }) else { return };
        let j_end = EndRef::Mounted(j);
        let at = self.unit_in(j, at, unit);
        let (anchor, focus) = if j_end == h {
            extend(origin, at)
        } else if self.tree_order(j_end) > self.tree_order(h) {
            (origin.0, at.1)
        } else {
            (origin.1, at.0)
        };
        let reach = if j_end == h {
            phase::Reach::Anchor
        } else {
            let n = &self.tree.nodes[j];
            phase::Reach::Far { path: &n.path, content: n.text().map_or("", |t| t.content_str()) }
        };
        let effects = phase::step(&mut self.edit.selectable.phase, phase::Event::Drag { anchor, focus, reach });
        if !effects.is_empty() { self.edit.selectable.bump_revision(); }
        self.carry_select(effects);
        self.sync_frozen_selection();
    }

    /// Cmd+C (Ctrl+C elsewhere) copies a non-empty selection and Cmd+A selects all of the text
    /// holding it, or all of its selection group (a click on it makes it the holder, as it makes
    /// an AppKit text view first responder), unless a text field has the keyboard. Only the plain
    /// chord: with Shift, Option (Alt), Control, Hyper or XKB Meta added it's the app's shortcut.
    #[doc(hidden)] pub fn selection_key_impl(&mut self, app: &dyn ViewDriver, ev: &KeyEvent, tx: &mut Tx) -> bool {
        if tx.key_modifier_state.hyper() || tx.key_modifier_state.xkb_meta() {
            return false;
        }
        let key_platform = self.kbd.key_platform;
        let Some(c @ ('c' | 'a')) = ev.edit_command_on(key_platform) else { return false };
        if crate::edit::held(ev.mods, key_platform) != crate::edit::PRIMARY || self.focused_input().is_some() || (c == 'c' && self.edit.selectable.phase.selection().is_none()) { return false; }
        if c == 'c' && self.is_host_selection() {
            if !self.has_nonempty_host_selection() {
                return false;
            }
            let Some((text, html)) = self.copy_host_content(app) else { return false };
            if let Some(list_path) = self.host_selection_list_path() {
                let list_path = list_path.to_owned();
                log_event!(self, "copy {list_path}");
            }
            tx.copy_text_or_html(text, html);
            return true;
        }
        let holder = self.selection_holder_end();
        if holder.is_none() { self.clear_text_selection(); }
        if c == 'a' { return self.select_all_key(app); }
        let Some(h) = holder else { return false };
        let path = self.end_path(h).to_owned();
        self.hydrate_selection_crossed_prefixes(app);
        let Some((text, html)) = self.copy_content(app) else { return false };
        log_event!(self, "copy {path}");
        // Its formatting too, as a browser copies a page's selection.
        tx.copy_text_or_html(text, html);
        true
    }

    /// A secondary click on selectable text `path` without its own `on_secondary_press` opens the
    /// Copy menu. On macOS, on touch hosts (`host.text_menus`), and for touch long-presses
    /// (`from_touch`) it selects the word under the pointer first when the press is outside the
    /// selection; desktop mouse right-clicks on Windows, Linux and web leave the selection as it
    /// is, as Chromium does. False when the app's handler should run instead.
    #[doc(hidden)] pub fn selection_menu_impl(&mut self, app: &dyn ViewDriver, path: &str, x: f32, y: f32, from_touch: bool) -> bool {
        let Some(i) = self.live(path) else { return false };
        if !self.is_selectable(i) || self.tree.nodes[i].handlers.on_secondary_press.is_some() { return false; }
        if (SECONDARY_SELECTS_WORD || self.host.text_menus || from_touch)
            && let Some(at) = self.text_index_at(i, x, y)
            && range_in(&self.selection_ranges(), i).is_none_or(|(a, b)| at < a || at >= b)
        {
            let content = self.content_of(i).to_owned();
            let (a, b) = self.unit_in(i, at, Unit::Word);
            self.edit.selectable.presses = Default::default();
            self.select_step(phase::Event::Select(phase::Selection::new(path.to_owned(), content, (a, b), (a, b))));
            if from_touch {
                self.edit.bump_touch_selection_rev();
            }
            self.commit.dirty = true;
        }
        if from_touch && (!self.selection_ranges().is_empty() || self.has_nonempty_selection()) {
            self.pointer.set_touch_hold_selected_text(true);
        }
        !matches!(
            self.queue_selection_copy_menu(app, Some(path), x, y),
            menu::SelectionMenuOutcome::Empty
        )
    }

    /// Queues the selectable-text Copy pop-up menu (customized by any enclosing
    /// [`El::selection_menu`]) at view point `(x, y)`.
    #[doc(hidden)] pub fn queue_selection_copy_menu(
        &mut self,
        app: &dyn ViewDriver,
        path: Option<&str>,
        x: f32,
        y: f32,
    ) -> menu::SelectionMenuOutcome {
        self.hydrate_selection_crossed_prefixes(app);
        let (text, html) = self.copy_content(app).map_or((None, None), |(t, h)| (Some(t), h));
        let Some(built) = link_menu::build_context_menu(link_menu::ContextMenuTarget {
            has_link: false,
            has_on_link: false,
            image: None,
            selectable: true,
            copy_enabled: text.is_some(),
        }) else { return menu::SelectionMenuOutcome::Empty };
        if let Some(path) = path {
            log_event!(self, "selection menu {path}");
        }
        let target_i = path.and_then(|p| self.live(p));
        let copy_text = text.clone();
        self.queue_selection_menu(
            app,
            target_i,
            built,
            (x, y),
            None,
            true,
            copy_text,
            move |_, picked, tx| {
                if picked == "copy" && let Some(text) = text {
                    tx.copy_text_or_html(text, html);
                }
            },
        )
    }

    /// Transitions a touch long-press selection from `Mode::Menu` into live word-granular drag
    /// extension, dismissing the initial Copy menu while the finger drags.
    #[doc(hidden)] pub fn begin_hold_selection_drag(&mut self) {
        self.dismiss_front_text_menu();
        self.select_step(phase::Event::ResumeDrag { unit: Unit::Word });
        self.edit.bump_touch_selection_rev();
        self.commit.dirty = true;
    }

    /// Updates a hold-then-drag touch selection as the finger moves to view point `(x, y)`.
    #[doc(hidden)] pub fn move_hold_selection_drag(&mut self, x: f32, y: f32) {
        self.pointer.pos = Some((x, y));
        let before = self.selection_drag_snapshot();
        self.selection_drag(x, y);
        if self.selection_drag_snapshot() != before {
            self.commit.dirty = true;
        }
        self.edge_scroll_moved(x, y);
    }

    /// Finishes a hold-then-drag touch selection on finger lift or cancel, committing the widened
    /// range and re-queuing the Copy menu when the gesture ended normally.
    #[doc(hidden)] pub fn end_hold_selection_drag(&mut self, app: &dyn ViewDriver, x: f32, y: f32, cancelled: bool) {
        self.pointer.set_touch_hold_selected_text(false);
        if !cancelled {
            self.pointer.pos = Some((x, y));
            let before = self.selection_drag_snapshot();
            self.selection_drag(x, y);
            if self.selection_drag_snapshot() != before {
                self.commit.dirty = true;
            }
        }
        self.select_step(phase::Event::Release);
        self.edit.bump_touch_selection_rev();
        if !cancelled { self.hydrate_selection_crossed_prefixes(app); }
        if !cancelled && self.copy_content(app).is_some() {
            self.queue_selection_copy_menu(app, None, x, y);
        }
    }
}

#[path = "../virtual_list/selection.rs"]
#[doc(hidden)] pub mod virtual_selection;
