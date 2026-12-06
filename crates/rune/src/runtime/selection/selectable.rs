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

#[path = "caret_browse/mod.rs"]
pub(crate) mod caret_browse;
#[path = "copy_html.rs"]
mod copy_html;
#[path = "copy_join.rs"]
mod copy_join;
#[path = "edge_scroll.rs"]
pub(crate) mod edge_scroll;
#[path = "phase.rs"]
pub(crate) mod phase;
#[path = "toolbar.rs"]
mod selection_toolbar;
#[path = "text_selection.rs"]
mod text_selection;
pub(crate) use copy_join::CopyJoin;
pub(crate) use selection_toolbar::OnPress;
pub(crate) use text_selection::LazyVirtualSelection;
pub use text_selection::{
    SelectedText, SelectionChange, TextSelection, VirtualDocumentCopyRange, VirtualDocumentEndpoint,
};

/// The commit, the selection's ends and whether a press is making it: what a selection read
/// from them depends on.
type Basis = (u64, Option<String>, usize, usize, Option<String>, bool);

/// Cached snapshot for `Tx::text_selection` and `Tx::virtual_document_selection`.
pub(in crate::runtime) struct Snapshot {
    from: Basis,
    selection: Option<Rc<TextSelection>>,
    virtual_selection: Option<Rc<LazyVirtualSelection>>,
}

/// What an `El::on_selection_change` watcher last heard: either an eager `TextSelection` (plus
/// optional virtual endpoints) or a lazy `El::virtual_document_copy` endpoint snapshot compared
/// purely by logical range.
#[derive(Clone)]
pub(super) enum HeardSelection {
    Full(Rc<TextSelection>, Option<Rc<LazyVirtualSelection>>),
    Lazy(Rc<LazyVirtualSelection>),
}

/// What each `El::on_selection_change` element last heard, by path, and what that was checked
/// against.
#[derive(Default)]
pub(in crate::runtime) struct Heard {
    from: Option<Basis>,
    by_path: HashMap<String, HeardSelection>,
}

impl Heard {
    pub(in crate::runtime) fn rest(&mut self) { crate::runtime::rest::shrink_map(&mut self.by_path, 16); }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Unit {
    #[default]
    Char,
    Word,
    Paragraph,
}

/// The char boundary at or before byte `i` of `text`.
pub(in crate::runtime) fn floor_boundary(text: &str, i: usize) -> usize {
    text.floor_char_boundary(i)
}

/// The char boundary before byte `i` (a boundary) of `text`.
fn prev_boundary(text: &str, i: usize) -> usize { floor_boundary(text, i.saturating_sub(1)) }

/// The range of `unit` at byte `i` of `text`: a word (or run of spaces or punctuation) by
/// Unicode word boundaries, Chinese, Japanese, Thai, Lao, Khmer and Burmese words by ICU's
/// dictionaries as a browser finds them, or a paragraph with its line break. Past the end of a
/// line (on its break, or past the end of the text) it takes the line's last word or paragraph,
/// as AppKit does.
pub(crate) fn unit_at(text: &str, i: usize, unit: Unit) -> (usize, usize) {
    let mut i = floor_boundary(text, i);
    if i > 0 && i == text.len() && unit != Unit::Char { i = prev_boundary(text, i); }
    match unit {
        Unit::Char => (i, i),
        Unit::Word => {
            if i > 0 && text[i..].starts_with(['\n', '\r']) && !text[..i].ends_with('\n') {
                i = prev_boundary(text, i);
                if text[i..].starts_with('\r') && i > 0 && !text[..i].ends_with('\n') { i = prev_boundary(text, i); }
            }
            let mut last = (i, i);
            let mut start = 0;
            for end in word_ends(text) {
                last = (start, end);
                if i < end { return last; }
                start = end;
            }
            last
        }
        Unit::Paragraph => {
            let start = text[..i].rfind('\n').map_or(0, |n| n + 1);
            let end = text[i..].find('\n').map_or(text.len(), |n| i + n + 1);
            (start, end)
        }
    }
}

/// Where each of `text`'s words ends, in order, the last at `text.len()`: ICU4X's dictionaries
/// natively, the browser's (`Intl.Segmenter`) in a page and Windows' own (`icu.dll`) on Windows,
/// which link none, with Chromium's tailoring (`foo.bar` is three words).
fn word_ends(text: &str) -> impl Iterator<Item = usize> {
    rune_text::segmenter::word_ends(text).into_iter()
}

/// Widens a double-click's word `(a, b)` over immediately following spaces and tabs when
/// `enabled` is true; line breaks and whitespace-only words stay untouched.
pub(crate) fn with_trailing_space_if(text: &str, (a, b): (usize, usize), enabled: bool) -> (usize, usize) {
    if !enabled || b > text.len() || text[a..b].trim().is_empty() {
        return (a, b);
    }
    (a, text.len() - text[b..].trim_start_matches([' ', '\t']).len())
}

/// A double-click's word on Windows takes the spaces after it along, as Chromium's does there
/// (`select_trailing_whitespace_enabled`, measured on official OpenCode Desktop 2.4.0: `aaa bbb`
/// selects `aaa `, `trail  ` selects `trail  `); a line break stays out, and a drag from it
/// extends by plain words. Elsewhere the word as it is.
pub(crate) fn with_trailing_space(text: &str, range: (usize, usize)) -> (usize, usize) {
    with_trailing_space_if(text, range, cfg!(target_os = "windows"))
}
/// The selection a drag from unit range `origin` to unit range `at` makes: (anchor, focus).
pub(crate) fn extend(origin: (usize, usize), at: (usize, usize)) -> (usize, usize) {
    if at.0 < origin.0 { (origin.1, at.0) } else { (origin.0, at.1.max(origin.1)) }
}

/// Pushes the selection boxes of bytes `a..b` of `layout`, whose top-left draws at `origin`
/// (device px) `k` times its size. Text fields and selectable text both draw through here, so
/// their highlights match.
#[allow(clippy::too_many_arguments)]
pub(in crate::runtime) fn push_selection(out: &mut Vec<Instance>, flow: TextFlow<'_>, a: usize, b: usize, origin: [f32; 2], k: f32,
    fill: [f32; 4], s: f32, clip: [f32; 4], fade: [f32; 4], join_from: usize) {
    if flow.is_multi_column() {
        // Multi-column line boxes share y bands across gutters; never bridge them with `extend_run`.
        push_field_selection(out, flow, a, b, origin, k, fill, s, clip, fade);
        return;
    }
    for (bb, _) in flow.range_boxes(a, b, true) {
        let rect = super::text_marks::pixel_rect(origin, bb, k);
        if !super::visibility::rect_in_clip(rect, clip) { continue; }
        let radius = 2.0 * s * k;
        extend_run(out, rect, fill, radius, clip, fade, 40.0 * s * k, join_from);
    }
}

/// A text field's selection: one layout, so no runs to join, and a field's own fill behind it
/// is the field, not a chip the highlight should stretch to.
#[allow(clippy::too_many_arguments)]
pub(in crate::runtime) fn push_field_selection(out: &mut Vec<Instance>, layout: TextFlow<'_>, a: usize, b: usize, origin: [f32; 2], k: f32,
    fill: [f32; 4], s: f32, clip: [f32; 4], fade: [f32; 4]) {
    for (bb, _) in layout.range_boxes(a, b, true) {
        let rect = super::text_marks::pixel_rect(origin, bb, k);
        if !super::visibility::rect_in_clip(rect, clip) { continue; }
        out.push(rect_inst(rect, fill, 2.0 * s * k, clip, fade));
    }
}

/// Words flowed as separate texts each draw their own highlight. One that starts where a recent
/// one on the same line ended (or after the little gap a chip's icon and padding leave) joins
/// it, so a run reads as one rect with no seams, as tall as the line's tallest text. When
/// something filled was drawn in between (a chip's background), a rect of its own is drawn on
/// top, reaching back to where the last one ended.
#[allow(clippy::too_many_arguments)]
fn extend_run(out: &mut Vec<Instance>, mut rect: [f32; 4], fill: [f32; 4], radius: f32, clip: [f32; 4], fade: [f32; 4], reach: f32, join_from: usize) {
    let from = out.len().saturating_sub(256).max(join_from);
    let found = out[from..].iter().rposition(|i| {
        let gap = rect[0] - (i.rect[0] + i.rect[2]);
        let overlap = (i.rect[1] + i.rect[3]).min(rect[1] + rect[3]) - i.rect[1].max(rect[1]);
        i.fill == fill && i.clip == clip && i.radii == [radius; 4] && i.params[1] == crate::render::KIND_RECT
            && (-1.0..=reach).contains(&gap) && overlap > 0.6 * i.rect[3].min(rect[3])
    }).map(|k| from + k);
    let Some(at) = found else {
        // First on its line, inside a chip's background: start the highlight at the chip's edge.
        let chip = out[from..].iter().rev().find(|i| {
            let overlap = (i.rect[1] + i.rect[3]).min(rect[1] + rect[3]) - i.rect[1].max(rect[1]);
            i.params[1] == crate::render::KIND_RECT && i.fill != fill && i.fill[3] > 0.0 && i.rect[0] >= rect[0] - reach && i.rect[0] < rect[0]
                && i.rect[0] + i.rect[2] > rect[0] && i.rect[3] <= 1.8 * rect[3] && overlap > 0.6 * rect[3]
        }).map(|i| i.rect);
        if let Some(c) = chip {
            let (top, bottom) = (c[1].min(rect[1]), (c[1] + c[3]).max(rect[1] + rect[3]));
            rect = [c[0], top, rect[0] + rect[2] - c[0], bottom - top];
        }
        return out.push(rect_inst(rect, fill, radius, clip, fade));
    };
    let covered = out[at + 1..].iter().any(|i| i.params[1] == crate::render::KIND_RECT && i.fill != fill && i.fill[3] > 0.0);
    let prev = &mut out[at];
    let (top, bottom) = (prev.rect[1].min(rect[1]), (prev.rect[1] + prev.rect[3]).max(rect[1] + rect[3]));
    if covered {
        let left = (prev.rect[0] + prev.rect[2]).min(rect[0]);
        rect = [left, top, rect[0] + rect[2] - left, bottom - top];
        return out.push(rect_inst(rect, fill, radius, clip, fade));
    }
    prev.rect[2] = prev.rect[0].max(rect[0] + rect[2]) - prev.rect[0];
    prev.rect[1] = top;
    prev.rect[3] = bottom - top;
}

/// `now` still reads as `then` did up to byte `upto`: text added after it (streaming in) keeps
/// a selection, a change inside it doesn't. With nothing selected in it (`upto` 0) only text
/// appended keeps it.
pub(in crate::runtime) fn kept(then: &str, now: &str, upto: usize) -> bool {
    if upto == 0 { return now.starts_with(then); }
    then.get(..upto).is_some_and(|a| now.get(..upto) == Some(a))
}

/// `r`, a word, without the [`El::uncopied`] bytes at its ends, unless that leaves nothing.
pub(in crate::runtime) fn trim_uncopied(uncopied: &[(u32, u32)], (mut a, mut b): (usize, usize)) -> (usize, usize) {
    let r0 = (a, b);
    while let Some(&(_, e)) = uncopied.iter().find(|r| (r.0 as usize) <= a && a < r.1 as usize && a < b) { a = (e as usize).min(b); }
    while let Some(&(st, _)) = uncopied.iter().find(|r| (r.0 as usize) < b && b <= r.1 as usize && a < b) { b = (st as usize).max(a); }
    if a < b { (a, b) } else { r0 }
}

/// Node `i`'s selected bytes among `ranges` (from `selection_ranges`).
pub(in crate::runtime) fn range_in(ranges: &[(usize, usize, usize)], i: usize) -> Option<(usize, usize)> {
    ranges.iter().find(|r| r.0 == i).map(|r| (r.1, r.2))
}

/// How far `x` is outside box `r` (x0, y0, x1, y1) horizontally.
fn dist_x(r: [f32; 4], x: f32) -> f32 { (r[0] - x).max(x - r[2]).max(0.0) }

/// Whether `a` and `b` have the same keyed segments and the same unkeyed tail after their last
/// key, so a keyed text keeps its selection when a sibling shifts an unkeyed ancestor's index.
pub(in crate::runtime) fn same_keyed_path(a: &str, b: &str) -> bool {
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

impl caret::TextInputState {
    /// With nothing selected the basis reads ends of 0: nothing that compares it can change its
    /// answer, since any selection made since differs in its path.
    pub(super) fn same_selection_basis(&self, commits: u64, from: &Basis) -> bool {
        let phase = &self.selectable.phase;
        let sel = phase.selection();
        from.0 == commits
            && from.1.as_deref() == sel.map(|s| s.path.as_str())
            && from.2 == sel.map_or(0, |s| s.anchor)
            && from.3 == sel.map_or(0, |s| s.focus)
            && from.4.as_deref() == sel.and_then(|s| s.far.as_ref()).map(|f| f.path.as_str())
            && from.5 == phase.dragging()
    }

    pub(super) fn selection_basis(&self, commits: u64) -> Basis {
        let phase = &self.selectable.phase;
        let sel = phase.selection();
        (commits, sel.map(|s| s.path.clone()), sel.map_or(0, |s| s.anchor), sel.map_or(0, |s| s.focus),
            sel.and_then(|s| s.far.as_ref()).map(|f| f.path.clone()), phase.dragging())
    }

    pub(super) fn cached_selection_snapshot(
        &self,
        commits: u64,
    ) -> Option<(Option<Rc<TextSelection>>, Option<Rc<LazyVirtualSelection>>)> {
        let cache = self.sel_snapshot.borrow();
        cache
            .as_ref()
            .filter(|s| self.same_selection_basis(commits, &s.from))
            .map(|s| (s.selection.clone(), s.virtual_selection.clone()))
    }

    pub(super) fn cache_selection_snapshot(
        &self,
        commits: u64,
        selection: Option<Rc<TextSelection>>,
        virtual_selection: Option<Rc<LazyVirtualSelection>>,
    ) {
        let from = self.selection_basis(commits);
        *self.sel_snapshot.borrow_mut() = Some(Snapshot { from, selection, virtual_selection });
    }
}

impl RuntimeCore {
    pub(in crate::runtime) fn is_selectable(&self, i: usize) -> bool {
        let n = &self.tree.nodes[i];
        n.input.is_none()
            && n.text.as_ref().is_some_and(|t| t.selectable && !t.redacted)
            && !self.is_text_hidden(i)
    }

    pub(in crate::runtime) fn live(&self, path: &str) -> Option<usize> {
        self.tree.find_path(path, |i| !self.subtree_exiting(i) && self.allowed(i))
    }

    pub(in crate::runtime) fn content_of(&self, i: usize) -> &str {
        self.tree.nodes[i].text.as_ref().map_or("", |t| t.content_str())
    }

    /// The selection group node `i` is in: its nearest `El::selection_group` ancestor.
    pub(in crate::runtime) fn group_of(&self, i: usize) -> Option<usize> {
        std::iter::successors(self.tree.nodes[i].parent, |&p| self.tree.nodes[p].parent).find(|&p| self.tree.nodes[p].selection_group)
    }

    /// Node `j` is a selectable text of group `g` (not of a group inside it).
    pub(in crate::runtime) fn member(&self, j: usize, g: usize) -> bool {
        self.is_selectable(j) && self.group_of(j) == Some(g) && !self.subtree_exiting(j) && self.selection_allowed(j)
    }

    /// Group `g`'s selectable texts, in tree order.
    pub(crate) fn group_texts(&self, g: usize) -> Vec<usize> {
        // Nodes are in tree order, so a subtree is the run after its root.
        let inside = |j: usize| std::iter::successors(self.tree.nodes[j].parent, |&p| self.tree.nodes[p].parent).any(|p| p == g);
        (g + 1..self.tree.nodes.len()).take_while(|&j| inside(j)).filter(|&j| self.member(j, g)).collect()
    }

    /// The range of `unit` at byte `at` of node `i`'s text, a word without uncopied ends.
    pub(in crate::runtime) fn unit_in(&self, i: usize, at: usize, unit: Unit) -> (usize, usize) {
        let r = unit_at(self.content_of(i), at, unit);
        match (unit, &self.tree.nodes[i].text) {
            (Unit::Word, Some(t)) if !t.cold.uncopied.is_empty() => trim_uncopied(&t.cold.uncopied, r),
            _ => r,
        }
    }

    /// The node holding the anchor, while it's still there, still selectable and still reads as
    /// it did up to the selection.
    pub(in crate::runtime) fn selection_holder(&self) -> Option<usize> {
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
    pub(in crate::runtime) fn selection_ranges(&self) -> Vec<(usize, usize, usize)> {
        use virtual_selection::EndRef;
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
    pub(crate) fn selected_text(&self, app: &dyn ViewDriver) -> Option<String> {
        if self.selection_spans_unmounted() {
            return self.collect_virtual_selection(app, None).map(|s| s.text);
        }
        let out = self.joined(&self.selection_ranges());
        (!out.is_empty()).then_some(out)
    }

    /// The selection as [`Tx::text_selection`] reads it, `None` with nothing selected.
    pub(crate) fn selection(&self, app: &dyn ViewDriver) -> Option<TextSelection> {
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

    /// Cached selection snapshot for a handler's `Tx` and `El::on_selection_change`. When an
    /// `El::virtual_document_copy` provider covers the selection, leaves `selection` as `None` and
    /// returns the lazy endpoint wrapper so handlers never build intermediate rows or materialize
    /// the full string unless they explicitly call `Tx::text_selection` / `SelectionChange::selection`.
    pub(in crate::runtime) fn selection_state_snapshot(
        &self,
        app: &dyn ViewDriver,
    ) -> (Option<Rc<TextSelection>>, Option<Rc<LazyVirtualSelection>>) {
        if self.edit.selectable.phase.selection().is_none() {
            return (None, None);
        }
        if let Some(cached) = self.edit.cached_selection_snapshot(self.commit.commits) {
            return cached;
        }
        let virtual_selection = self.lazy_virtual_selection().map(Rc::new);
        let selection = if virtual_selection.as_ref().is_some_and(|v| v.has_provider()) {
            None
        } else {
            self.selection(app).map(Rc::new)
        };
        self.edit.cache_selection_snapshot(
            self.commit.commits,
            selection.clone(),
            virtual_selection.clone(),
        );
        (selection, virtual_selection)
    }

    /// The `El::on_selection_change` calls owed since the last check: each element whose part
    /// of the selection changed, started or cleared.
    pub(in crate::runtime) fn selection_changes(&mut self, app: &dyn ViewDriver) -> Vec<Action> {
        if self.edit.sel_heard.from.as_ref().is_some_and(|f| self.edit.same_selection_basis(self.commit.commits, f)) { return Vec::new(); }
        // A release is heard by whoever holds the selection, though it didn't change.
        let released = self.edit.sel_heard.from.as_ref().is_some_and(|f| f.5 && !self.edit.selectable.phase.dragging());
        self.edit.sel_heard.from = Some(self.edit.selection_basis(self.commit.commits));
        if self.edit.sel_heard.by_path.is_empty() && !self.tree.nodes.iter().any(|n| n.handlers.get().is_some_and(|h| h.on_selection_change.is_some())) {
            return Vec::new();
        }
        let watchers: Vec<usize> = (0..self.tree.nodes.len())
            .filter(|&i| self.tree.nodes[i].handlers.get().is_some_and(|h| h.on_selection_change.is_some()) && !self.subtree_exiting(i) && self.selection_allowed(i))
            .collect();
        if watchers.is_empty() && self.edit.sel_heard.by_path.is_empty() { return Vec::new(); }
        let mut selected: Vec<usize> = self.selection_ranges().into_iter().filter(|r| r.1 < r.2).map(|r| r.0).collect();
        if self.has_nonempty_selection()
            && let Some(h) = self.selection_holder_end()
        {
            for e in [Some(h), self.focus_holder_end(h)].into_iter().flatten() {
                if let virtual_selection::EndRef::Offscreen(vi, ti) = e
                    && let Some(ln) = self.selection_live(&self.offscreen_text(vi, ti).list_path)
                    && !selected.contains(&ln)
                {
                    selected.push(ln);
                }
            }
        }
        let inside = |w: usize, j: usize| std::iter::successors(Some(j), |&p| self.tree.nodes[p].parent).any(|p| p == w);
        if self.edit.sel_heard.by_path.is_empty() && !watchers.iter().any(|&w| selected.iter().any(|&j| inside(w, j))) {
            return Vec::new();
        }
        let (sel, vsel) = if !selected.is_empty() { self.selection_state_snapshot(app) } else { (None, None) };
        let (mut out, mut heard) = (Vec::new(), HashMap::default());
        for w in watchers {
            let path = self.tree.nodes[w].path.clone();
            let now = if !selected.iter().any(|&j| inside(w, j)) {
                None
            } else if let Some(s) = sel.clone() {
                Some(HeardSelection::Full(s, vsel.clone()))
            } else {
                vsel.clone().map(HeardSelection::Lazy)
            };
            let before = self.edit.sel_heard.by_path.remove(&path).or_else(|| {
                let k = self.edit.sel_heard.by_path.keys().find(|k| same_keyed_path(k, &path))?.clone();
                self.edit.sel_heard.by_path.remove(&k)
            });
            let same = match (&before, &now) {
                (Some(HeardSelection::Lazy(a)), Some(HeardSelection::Lazy(b))) => {
                    Rc::ptr_eq(a, b) || a.range == b.range
                }
                (Some(HeardSelection::Full(a, _)), Some(HeardSelection::Full(b, _))) => {
                    Rc::ptr_eq(a, b)
                        || (a.text == b.text
                            && a.backward == b.backward
                            && a.truncated == b.truncated
                            && a.texts.len() == b.texts.len()
                            && a.texts.iter().zip(&b.texts).all(|(x, y)| {
                                x.key == y.key
                                    && x.range == y.range
                                    && x.len == y.len
                                    && x.whole == y.whole
                                    && x.text == y.text
                                    && (x.path == y.path || same_keyed_path(&x.path, &y.path))
                            }))
                }
                (None, None) => true,
                _ => false,
            };
            if !same || (released && now.is_some()) {
                let (selection, lazy) = match &now {
                    Some(HeardSelection::Full(s, v)) => (Some(s.clone()), v.clone()),
                    Some(HeardSelection::Lazy(v)) => (None, Some(v.clone())),
                    None => (None, None),
                };
                let change = SelectionChange { selection, lazy, was: before.is_some(), dragging: self.edit.selectable.phase.dragging() };
                out.push(Action::SelectionChange(path.clone(), change));
            }
            if let Some(now) = now { heard.insert(path, now); }
        }
        self.edit.sel_heard.by_path = heard;
        out
    }

    /// Node `i` as a [`SelectedText`] with `range` selected, its path relative to `base`'s.
    pub(in crate::runtime) fn selected_piece(&self, i: usize, range: Range<usize>, base: Option<usize>) -> SelectedText {
        let n = &self.tree.nodes[i];
        let path = match base {
            Some(b) if b == i => String::new(),
            Some(b) => n.path.strip_prefix(&self.tree.nodes[b].path).and_then(|p| p.strip_prefix('/')).unwrap_or(&n.path).to_owned(),
            None => n.path.clone(),
        };
        let len = self.content_of(i).len();
        let (full_a, full_b) = n.text.as_ref().filter(|t| !t.cold.uncopied.is_empty())
            .map_or((0, len), |t| trim_uncopied(&t.cold.uncopied, (0, len)));
        let whole = !range.is_empty() && len > 0 && range.start <= full_a && range.end >= full_b;
        let text = n.text.as_ref().and_then(|t| t.copy_slice(range.start as u32, range.end as u32)).unwrap_or_default();
        let content = self.content_of(i).get(range.clone()).unwrap_or_default().to_owned();
        SelectedText { path, key: n.key.clone(), range, len, whole, text, content }
    }

    /// What copying the selection puts on the clipboard: the nearest [`El::selection_copy`]
    /// around it says, else the text as drawn.
    #[cfg(any(test, target_arch = "wasm32"))]
    pub(crate) fn copy_text(&self, app: &dyn ViewDriver) -> Option<String> {
        self.copy_content(app).map(|(text, _)| text)
    }

    /// The text and HTML copying puts on the clipboard: the nearest [`El::selection_copy`] around
    /// the selection when it answers, with its [`El::selection_copy_html`] when it has one (else
    /// the drawn text's HTML, as before), else the text as drawn and its HTML.
    pub(crate) fn copy_content(&self, app: &dyn ViewDriver) -> Option<(String, Option<String>)> {
        if let Some(text) = self.try_virtual_document_copy() {
            return Some((text, None));
        }
        if self.selection_spans_unmounted() {
            return self.copy_virtual_content(app);
        }
        let ranges = self.selection_ranges();
        let (&(first, ..), &(last, ..)) = (ranges.first()?, ranges.last()?);
        let drawn = self.joined(&ranges);
        let around = |a: usize, j: usize| std::iter::successors(Some(j), |&p| self.tree.nodes[p].parent).any(|p| p == a);
        let provider = std::iter::successors(Some(first), |&p| self.tree.nodes[p].parent)
            .find(|&p| self.tree.nodes[p].handlers.selection_copy.is_some() && around(p, last));
        if let Some(p) = provider && let Some(f) = self.tree.nodes[p].handlers.selection_copy.clone() {
            let g = self.group_of(first);
            let texts = (p..self.tree.nodes.len())
                .take_while(|&j| around(p, j))
                .filter(|&j| self.is_selectable(j) && !self.subtree_exiting(j) && self.selection_allowed(j))
                .filter(|&j| match g { Some(g) => self.group_of(j) == Some(g), None => j == first })
                .map(|j| self.selected_piece(j, range_in(&ranges, j).map_or(0..0, |(a, b)| a..b), Some(p)))
                .collect();
            let sel = TextSelection { texts, text: drawn.clone(), backward: self.selection_backward(), truncated: false };
            if let Some(text) = f(&sel) {
                let html = match self.tree.nodes[p].handlers.selection_copy_html.clone() {
                    Some(h) => h(&sel),
                    None => self.copy_html(),
                };
                return Some((text, html));
            }
        }
        (!drawn.is_empty()).then(|| (drawn, self.copy_html()))
    }

    /// The texts of `ranges` joined as copying joins them.
    fn joined(&self, ranges: &[(usize, usize, usize)]) -> String {
        let mut out = CopyJoin::default();
        let mut prev: Option<usize> = None;
        for &(i, a, b) in ranges {
            let Some(spec) = self.tree.nodes[i].text.as_ref() else { continue };
            let Some(piece) = spec.copy_slice(a as u32, b as u32) else { continue };
            out.push(spec, a..b, &piece, prev.is_some_and(|p| self.beside(p, i)), usize::MAX);
            prev = Some(i);
        }
        out.finish()
    }

    /// Text `i` was drawn beside text `p` on the same line, past it on either side: a table row's
    /// cells, which a right-to-left table draws from the right.
    pub(crate) fn beside(&self, p: usize, i: usize) -> bool {
        let (pb, nb) = (self.drawn_box(p), self.drawn_box(i));
        nb[1] < pb[3] - 0.5 && (nb[0] >= pb[2] - 0.5 || nb[2] <= pb[0] + 0.5)
    }

    /// Selects from the start of text `first` to the end of text `last`, a later text of its
    /// selection group or `first` itself.
    pub(crate) fn select_span(&mut self, first: usize, last: usize) {
        use virtual_selection::EndRef;
        self.select_span_ends(EndRef::Mounted(first), EndRef::Mounted(last));
    }

    /// The held press is selecting text by dragging, and has selected some.
    pub(in crate::runtime) fn selected_by_drag(&self) -> bool {
        self.edit.selectable.phase.dragging() && self.pointer.press_held().is_some_and(|h| h.moved) && (!self.selection_ranges().is_empty() || self.has_nonempty_selection())
    }

    pub(in crate::runtime) fn clear_text_selection(&mut self) {
        self.select_step(phase::Event::Clear);
    }

    /// Steps the selection's phase and carries out what it asks for.
    pub(in crate::runtime) fn select_step(&mut self, event: phase::Event<'_>) {
        // Only the held press's own drag keeps the list scrolling at its edge.
        if !matches!(event, phase::Event::Drag { .. }) { self.edit.stop_edge_scroll(); }
        self.edit.selectable.goal_x = None;
        self.edit.selectable.affinity = parley::Affinity::Downstream;
        self.cancel_pending_caret();
        let effects = phase::step(&mut self.edit.selectable.phase, event);
        self.carry_select(effects);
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
    pub(in crate::runtime) fn text_index_at(&self, i: usize, x: f32, y: f32) -> Option<usize> {
        let n = &self.tree.nodes[i];
        let spec = n.text.as_ref()?;
        let z = self.paint.drawn_scale.get(i).copied().unwrap_or(1.0).max(1e-4);
        let (rect, x, y) = self.unturned_box_and_point(i, x, y);
        if let Some(pt) = spec.positioned() {
            let tf = super::positioned::PositionedTransform::from_window_box(n, pt, rect, z);
            let [sx, sy] = tf.to_source(x, y)?;
            return Some(pt.hit(sx, sy).0);
        }
        let flow = n.text_layout.as_ref()?.view();
        let s = self.env.scale;
        let [ox, oy] = links::origin(n, spec, flow, rect, s, z);
        let px = s / z;
        let at = flow.hit((x - ox) * px, (y - oy) * px).index;
        Some(n.elided.map_or(at, |e| e.content(at)).min(spec.content.len()))
    }

    /// The text of group `g` a drag from `anchor` reaches at (x, y), and the byte there. Texts
    /// whose boxes overlap vertically (a table row's cells) form a band; in a band the point
    /// takes the text nearest it across. Between bands a drag down stops at the end of the band
    /// above, and a drag up at the start of the band below, so it reaches no further than the
    /// pointer has.
    pub(in crate::runtime) fn group_point(&self, g: usize, anchor: virtual_selection::EndRef, x: f32, y: f32) -> Option<(usize, usize)> {
        use virtual_selection::EndRef;
        let mut boxes: Vec<_> = self.group_texts(g).into_iter().filter_map(|j| Some((j, self.shown_box(j)?))).collect();
        boxes.sort_by(|a, b| a.1[1].total_cmp(&b.1[1]));
        // Bands as (top, bottom, first text, last text), with their texts in `boxes[from..to]`.
        let mut bands: Vec<(f32, f32, usize, usize)> = Vec::new();
        for (k, &(_, r)) in boxes.iter().enumerate() {
            match bands.last_mut() {
                Some(b) if r[1] < b.1 => { b.1 = b.1.max(r[3]); b.3 = k + 1; }
                _ => bands.push((r[1], r[3], k, k + 1)),
            }
        }
        let texts = |b: &(f32, f32, usize, usize)| boxes[b.2..b.3].iter().map(|t| t.0);
        if let Some(b) = bands.iter().find(|b| y >= b.0 && y < b.1) {
            let &(j, _) = boxes[b.2..b.3].iter().min_by(|p, q| dist_x(p.1, x).total_cmp(&dist_x(q.1, x)))?;
            return Some((j, self.text_index_at(j, x, y)?));
        }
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
    fn shown_box(&self, j: usize) -> Option<[f32; 4]> {
        if self.is_text_hidden(j) { return None; }
        let r = self.drawn_box(j);
        if !self.tree.built || self.paint.inh_scratch.len() != self.tree.nodes.len() {
            return Some(r);
        }
        if self.paint.drawn.get(j).is_none_or(|d| d[2] <= 0.0 || d[3] <= 0.0) {
            return None;
        }
        let c = self.screen_clip_of_parent(Some(j)).map(|v| v / self.env.scale);
        let v = [r[0].max(c[0]), r[1].max(c[1]), r[2].min(c[2]), r[3].min(c[3])];
        (v[0] < v[2] && v[1] < v[3]).then_some(v)
    }

    /// Snapshot of an in-progress text selection drag's endpoints, used to detect whether a
    /// pointer move changed the painted selection.
    pub(in crate::runtime) fn selection_drag_snapshot(&self) -> Option<(usize, usize, Option<String>)> {
        let phase::Phase::Dragging { selection, .. } = &self.edit.selectable.phase else { return None };
        Some((selection.anchor, selection.focus, selection.far.as_ref().map(|f| f.path.clone())))
    }

    /// The held press moved: extend the selection it started to the pointer, by its unit, into
    /// the other texts of its selection group. The press itself may belong to an ancestor (a
    /// clickable row), so this follows the selection's own text.
    pub(in crate::runtime) fn selection_drag(&mut self, x: f32, y: f32) {
        use virtual_selection::EndRef;
        let Some((selection, unit, armed)) = self.edit.selectable.phase.drag_selection() else { return };
        if armed == Some(true)
            && !self.pointer.press_held().is_some_and(|h| h.moved && h.hit != crate::runtime::capture::Hit::Cancelled)
        {
            return;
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
            phase::Reach::Far { path: &n.path, content: n.text.as_ref().map_or("", |t| t.content_str()) }
        };
        let effects = phase::step(&mut self.edit.selectable.phase, phase::Event::Drag { anchor, focus, reach });
        self.carry_select(effects);
    }

    /// Cmd+C (Ctrl+C elsewhere) copies a non-empty selection and Cmd+A selects all of the text
    /// holding it, or all of its selection group (a click on it makes it the holder, as it makes
    /// an AppKit text view first responder), unless a text field has the keyboard. Only the plain
    /// chord: with Shift, Option (Alt) or Control added it's the app's shortcut.
    pub(in crate::runtime) fn selection_key(&mut self, app: &dyn ViewDriver, ev: &KeyEvent, tx: &mut Tx) -> bool {
        let crate::Key::Command(c @ ('c' | 'a')) = ev.key else { return false };
        let m = ev.mods;
        let plain = m.cmd && !m.shift && !m.alt && !(m.ctrl && m.logo);
        if !plain || self.focused_input().is_some() || (c == 'c' && self.edit.selectable.phase.selection().is_none()) { return false; }
        let holder = self.selection_holder_end();
        if holder.is_none() { self.clear_text_selection(); }
        if c == 'a' { return self.select_all_key(app); }
        let Some(h) = holder else { return false };
        let path = self.end_path(h).to_owned();
        let Some((text, html)) = self.copy_content(app) else { return false };
        log_event!(self, "copy {path}");
        // Its formatting too, as a browser copies a page's selection.
        tx.copy_text_or_html(text, html);
        true
    }

    /// A secondary click on selectable text `path` without its own `on_secondary_press` opens the
    /// Copy menu. On macOS it selects the word under the pointer first when the click is outside
    /// the selection, as AppKit text does; elsewhere the selection stays as it is, as Chromium's
    /// does on Windows and Linux. False when the app's handler should run instead.
    pub(in crate::runtime) fn selection_menu(&mut self, app: &dyn ViewDriver, path: &str, x: f32, y: f32) -> bool {
        let Some(i) = self.live(path) else { return false };
        if !self.is_selectable(i) || self.tree.nodes[i].handlers.on_secondary_press.is_some() { return false; }
        if (SECONDARY_SELECTS_WORD || self.host.text_menus)
            && let Some(at) = self.text_index_at(i, x, y)
            && range_in(&self.selection_ranges(), i).is_none_or(|(a, b)| at < a || at >= b)
        {
            let content = self.content_of(i).to_owned();
            let (a, b) = self.unit_in(i, at, Unit::Word);
            self.edit.selectable.presses = Default::default();
            self.select_step(phase::Event::Select(phase::Selection::new(path.to_owned(), content, (a, b), (a, b))));
        }
        let (text, html) = self.copy_content(app).map_or((None, None), |(t, h)| (Some(t), h));
        let Some(menu) = link_menu::build_context_menu(link_menu::ContextMenuTarget {
            has_link: false,
            has_on_link: false,
            image: None,
            selectable: true,
            copy_enabled: text.is_some(),
        }) else { return false };
        log_event!(self, "selection menu {path}");
        self.host.popups.push_back(crate::popup_menu::Request {
            menu,
            anchor: crate::PopupAnchor::Point(x, y),
            on_pick: Box::new(move |_, picked, tx| {
                if picked == Some("copy") && let Some(text) = text {
                    tx.copy_text_or_html(text, html);
                }
            }),
            field: None,
            text_menu: true,
        });
        true
    }
}

#[path = "../virtual_list/selection.rs"]
pub(crate) mod virtual_selection;
#[cfg(test)]
#[path = "../virtual_selection_tests.rs"]
mod virtual_selection_tests;
#[cfg(test)]
#[path = "../virtual_document_copy_tests.rs"]
mod virtual_document_copy_tests;

#[cfg(test)]
mod tests {
    use super::{Unit, extend, unit_at};

    #[test]
    fn units_cover_words_spaces_and_paragraphs() {
        let s = "opencode --port 4096\nnext line";
        assert_eq!(unit_at(s, 3, Unit::Word), (0, 8));
        assert_eq!(unit_at(s, 8, Unit::Word), (8, 9), "a space run is its own word");
        assert_eq!(unit_at(s, 12, Unit::Word), (11, 15));
        assert_eq!(unit_at(s, s.len(), Unit::Word), (26, 30), "past the end takes the last word");
        assert_eq!(unit_at(s, 5, Unit::Paragraph), (0, 21), "a paragraph takes its line break");
        assert_eq!(unit_at(s, 23, Unit::Paragraph), (21, s.len()));
        assert_eq!(unit_at("", 0, Unit::Word), (0, 0));
    }

    #[test]
    fn words_break_as_chromium_breaks_them() {
        // A full stop or colon between letters ends a word; between digits, and an apostrophe, don't.
        let s = "foo.bar_baz qux";
        assert_eq!(unit_at(s, 1, Unit::Word), (0, 3));
        assert_eq!(unit_at(s, 3, Unit::Word), (3, 4));
        assert_eq!(unit_at(s, 6, Unit::Word), (4, 11));
        assert_eq!(unit_at("a:b c", 0, Unit::Word), (0, 1));
        assert_eq!(unit_at("1,000.50 x", 2, Unit::Word), (0, 8));
        assert_eq!(unit_at("can't stop", 1, Unit::Word), (0, 5));
        assert_eq!(unit_at("user@example.com", 7, Unit::Word), (5, 12));
    }

    #[test]
    fn a_double_click_word_takes_its_trailing_spaces_on_windows() {
        let win = cfg!(target_os = "windows");
        assert_eq!(super::with_trailing_space("aaa bbb", (0, 3)), if win { (0, 4) } else { (0, 3) });
        assert_eq!(super::with_trailing_space("trail  ", (0, 5)), if win { (0, 7) } else { (0, 5) });
        assert_eq!(super::with_trailing_space("end\nnext", (0, 3)), (0, 3), "a line break stays out");
        assert_eq!(super::with_trailing_space("a  b", (1, 3)), (1, 3), "a run of spaces takes nothing more");
        let line = "var config = ParseConfig(path) ?? Default;";
        assert_eq!(super::with_trailing_space_if(line, (0, 3), true), (0, 4));
        assert_eq!(super::with_trailing_space_if(line, (0, 3), false), (0, 3));
        assert_eq!(super::with_trailing_space_if(line, (4, 10), true), (4, 11));
        assert_eq!(super::with_trailing_space_if(line, (4, 10), false), (4, 10));
        assert_eq!(super::with_trailing_space_if(line, (13, 24), true), (13, 24));
        assert_eq!(super::with_trailing_space_if("key\t\tval", (0, 3), true), (0, 5));
        assert_eq!(super::with_trailing_space_if("key\t\tval", (0, 3), false), (0, 3));
        assert_eq!(super::with_trailing_space_if("trail  ", (0, 5), false), (0, 5));
        assert_eq!(super::with_trailing_space_if("end\r\nnext", (0, 3), true), (0, 3));
        assert_eq!(super::with_trailing_space_if("a  b", (1, 3), true), (1, 3));
    }

    #[test]
    fn line_ends_take_the_lines_last_word_and_paragraph() {
        let s = "first line\nsecond";
        assert_eq!(unit_at(s, 10, Unit::Word), (6, 10), "on the break: the line's last word");
        assert_eq!(unit_at("a\r\nb", 1, Unit::Word), (0, 1));
        assert_eq!(unit_at("first line\n", 11, Unit::Paragraph), (0, 11), "past the end: the last paragraph");
        assert_eq!(unit_at("first line\n", 11, Unit::Word), (6, 10));
        assert_eq!(unit_at("a\n\nb", 2, Unit::Word), (2, 3), "an empty line's break is its own word");
    }

    #[test]
    fn offsets_inside_a_character_stay_on_its_boundary() {
        let s = "a —";
        for i in 0..=s.len() + 2 {
            for unit in [Unit::Char, Unit::Word, Unit::Paragraph] {
                let (a, b) = unit_at(s, i, unit);
                assert!(s.is_char_boundary(a) && s.is_char_boundary(b), "{i} {unit:?}");
            }
        }
    }

    #[test]
    fn a_drag_keeps_the_unit_it_began_on_whole() {
        assert_eq!(extend((8, 12), (20, 24)), (8, 24));
        assert_eq!(extend((8, 12), (0, 4)), (12, 0));
        assert_eq!(extend((8, 12), (9, 10)), (8, 12));
        assert_eq!(extend((5, 5), (2, 2)), (5, 2));
    }
}
