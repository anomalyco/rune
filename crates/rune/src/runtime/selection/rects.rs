//! `Cx::selection_rects`: the line boxes of the [`El::selectable`](crate::El::selectable)
//! text selection, for a view that places something over it (a Quote button). It is a layout
//! read like `Cx::layout`, under a key no element can have, so it settles, replays from
//! `memo` and re-runs the view the same way; the boxes ride along with the rects the view is
//! given.
use super::*;

/// The layout-read key `Cx::selection_rects` reads under.
pub(crate) const SELECTION: &str = "\u{1}selection";

/// The prefix of a `Cx::field_selection_rects` layout-read key, which no element key starts with.
const FIELD_SELECTION: &str = "\u{1}field_selection:";

/// The layout-read key `Cx::field_selection_rects(key)` is noted under.
pub(crate) fn field_selection_key(key: &str) -> String {
    [FIELD_SELECTION, key].concat()
}

/// The field key a `Cx::field_selection_rects` read key stands for, or `None` for other reads.
pub(crate) fn field_selection_read_key(key: &str) -> Option<&str> {
    key.strip_prefix(FIELD_SELECTION)
}

/// The focused non-secure text field's path and selection line boxes, when any view read
/// `Cx::field_selection_rects`.
pub(crate) type FieldSelection = Option<(Rc<str>, Rc<[[f32; 4]]>)>;

/// Whether focused field path `path` matches `key`, mirroring [`Cx::caret`] (the field's own
/// key or an ancestor's key) plus key paths such as `"composer/input"`.
pub(crate) fn field_path_matches(path: &str, key: &str) -> bool {
    if key.is_empty() { return false; }
    path == key
        || path.split('/').any(|seg| element_path::segment_matches_key(seg, key))
        || (key.contains('/') && element_path::keyed_suffix_matches(path, key))
}

/// The selection line boxes of `sel` when its focused field matches `key`, else empty.
pub(crate) fn field_selection_of<'a>(sel: &'a FieldSelection, key: &str) -> &'a [[f32; 4]] {
    match sel {
        Some((path, boxes)) if field_path_matches(path, key) => boxes,
        _ => &[],
    }
}

impl cx::CxCore {
    pub(crate) fn selection_rects(&self) -> Vec<[f32; 4]> {
        layout_read::note_read(&mut self.layout_reads.borrow_mut(), SELECTION, None);
        crate::memo::read_selection(&self.layout.selection);
        self.layout.selection.to_vec()
    }

    #[track_caller]
    pub(crate) fn field_selection_rects(&self, key: &str) -> Vec<[f32; 4]> {
        let read_key = field_selection_key(key);
        layout_read::note_read_at(
            &mut self.layout_reads.borrow_mut(),
            &read_key,
            None,
            Some(std::panic::Location::caller()),
        );
        let boxes = match &self.layout.field_selection {
            Some((path, boxes)) if field_path_matches(path, key) => boxes.clone(),
            _ => Rc::default(),
        };
        crate::memo::read_field_selection(key, &boxes);
        boxes.to_vec()
    }
}

impl<S> Cx<S> {
    /// The line boxes of the text selection, `[x, y, w, h]` each in window points after
    /// scrolling, in reading order: one per line of each selected text, as its highlight draws
    /// them. Empty (and allocating nothing) when nothing is selected or only a caret is placed.
    /// Boxes aren't clipped to their scroll viewport, so a view can tell when the selection has
    /// scrolled out of sight. Only mounted texts have boxes: the rows of a virtual list that
    /// scrolled away have none. Like [`Cx::layout`], boxes are layout points: an ancestor's
    /// [`El::scale`](crate::El::scale) isn't applied.
    ///
    /// A view that reads it re-runs when a box appears, goes, or moves by more than half a
    /// point: in the same commit when layout moved it, the next frame when the selection
    /// changed or scrolling moved it. While a drag changes the selection that's every frame,
    /// so a toolbar that waits for the release
    /// ([`SelectionChange::dragging`](crate::SelectionChange::dragging)) should only read it
    /// once shown. A `memo` that reads it is rebuilt when the boxes move.
    #[inline(always)]
    pub fn selection_rects(&self) -> Vec<[f32; 4]> {
        self.core.selection_rects()
    }

    /// The focused (or in-window field-menu-held) text field's selection line boxes, `[x, y, w, h]`
    /// each in window points after scrolling (including single-line horizontal scroll), in reading
    /// order, when that field is keyed `key`, sits inside `key`, or matches key path `key`.
    ///
    /// Empty (and allocating nothing) when the field is unfocused outside an open in-window field
    /// menu, has only a caret, is composing an IME preedit, or is secure. Like [`Cx::selection_rects`]
    /// and [`Cx::caret`], boxes are unclipped layout points (an ancestor's [`El::scale`](crate::El::scale) isn't applied).
    ///
    /// A view that reads it re-runs when a box appears, goes, or moves by more than half a point:
    /// in the same commit when layout or an edit moved it, and the next frame when scrolling
    /// moved it. A `memo` that reads it is rebuilt when the boxes move.
    ///
    /// ```
    /// use rune::{Cx, El, Env, Runtime, TextEdit, TextStyle, col, text_input};
    ///
    /// fn view(edit: &TextEdit, cx: &mut Cx<TextEdit>) -> El {
    ///     let _boxes = cx.field_selection_rects("composer");
    ///     col().size(240.0, 80.0).child(
    ///         text_input(edit, TextStyle::new(14.0, 400.0)).key("composer").w_full(),
    ///     )
    /// }
    ///
    /// let mut edit = TextEdit::new("hello world");
    /// edit.focused = true;
    /// edit.set_selection(0, 5);
    /// let mut rt = Runtime::new(edit, view, (240.0, 80.0), Env::new(true, 1.0));
    /// rt.frame(0.0);
    /// ```
    #[track_caller]
    #[inline(always)]
    pub fn field_selection_rects(&self, key: &str) -> Vec<[f32; 4]> {
        self.core.field_selection_rects(key)
    }
}

/// Bytes `a..b` of the text at a path.
pub(crate) type SelectedRange = (String, usize, usize);

/// Whether any box of `a` and `b` differs by more than half a point, or one has a box the
/// other lacks.
pub(crate) fn boxes_moved(a: &[[f32; 4]], b: &[[f32; 4]]) -> bool {
    a.len() != b.len()
        || (!std::ptr::eq(a.as_ptr(), b.as_ptr())
            && a.iter().zip(b).any(|(x, y)| layout_read::moved(Some(*x), Some(*y))))
}

/// Monotonic, non-owning identity of a text field's laid-out text.
///
/// Holds no `Rc` or `Weak` to `ParagraphLayout` or `BrokenParagraph`, so sole-owner
/// `fill_paragraphs_in_place` and `BrokenParagraph` pool recycling remain unblocked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FieldLayoutId {
    Paragraphs(std::num::NonZeroU64),
    Single(std::num::NonZeroU64),
}

impl FieldLayoutId {
    #[inline]
    fn of(text: &TextSystem, laid: &crate::text::TextLayout) -> Option<Self> {
        match laid {
            crate::text::TextLayout::Paragraphs(p) => Some(Self::Paragraphs(p.id())),
            crate::text::TextLayout::Single(l) => {
                text.layout_id(l).and_then(std::num::NonZeroU64::new).map(Self::Single)
            }
            crate::text::TextLayout::Columns(_) | crate::text::TextLayout::Custom(_) => None,
        }
    }
}

/// Single-entry cache for the active text field's unclipped selection line boxes.
#[derive(Debug)]
pub(crate) struct FieldSelectionCache {
    pub(crate) path: Rc<str>,
    pub(crate) layout_id: FieldLayoutId,
    pub(crate) origin_bits: [u32; 2],
    pub(crate) scale_bits: u32,
    pub(crate) displayed_ranges: Box<[(usize, usize)]>,
    pub(crate) boxes: Rc<[[f32; 4]]>,
    /// `(addr, len)` of the `rects.field_selection` slice once `!boxes_moved(seen, &self.boxes)`
    /// was verified; cleared on every write to `rects.field_selection` so it never aliases a
    /// replaced allocation or requires dereferencing.
    pub(crate) unmoved_seen: Option<(usize, usize)>,
}

#[cfg(test)]
thread_local! {
    static FIELD_SELECTION_RANGE_QUERIES: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
}

#[cfg(test)]
#[inline]
fn note_field_selection_range_query() {
    FIELD_SELECTION_RANGE_QUERIES.with(|c| c.set(c.get() + 1));
}

#[cfg(not(test))]
#[inline(always)]
fn note_field_selection_range_query() {}

/// Returns and resets the number of `TextFlow::range_boxes` calls issued by cached
/// `field_selection_boxes_in` on the current thread.
#[cfg(test)]
#[allow(dead_code)]
pub(crate) fn take_field_selection_range_queries() -> usize {
    FIELD_SELECTION_RANGE_QUERIES.with(|c| c.replace(0))
}

#[inline]
fn boxes_bit_eq(a: &[[f32; 4]], b: &[[f32; 4]]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(x, y)| x.map(f32::to_bits) == y.map(f32::to_bits))
}

fn materialize_displayed_range_boxes(
    laid: &crate::text::TextLayout,
    displayed_ranges: &[(usize, usize)],
    ox: f32,
    oy: f32,
    s: f32,
    count_queries: bool,
) -> Rc<[[f32; 4]]> {
    let flow = laid.view();
    if let &[(da, db)] = displayed_ranges {
        if count_queries {
            note_field_selection_range_query();
        }
        let raw = flow.range_boxes(da, db, true);
        if raw.is_empty() {
            return Rc::default();
        }
        return raw
            .into_iter()
            .map(|(bb, _)| {
                [
                    ox + bb.x0 / s,
                    oy + bb.y0 / s,
                    (bb.x1 - bb.x0) / s,
                    (bb.y1 - bb.y0) / s,
                ]
            })
            .collect();
    }
    let mut out = Vec::with_capacity(displayed_ranges.len());
    for &(da, db) in displayed_ranges {
        if count_queries {
            note_field_selection_range_query();
        }
        let raw = flow.range_boxes(da, db, true);
        out.reserve(raw.len());
        for (bb, _) in raw {
            out.push([
                ox + bb.x0 / s,
                oy + bb.y0 / s,
                (bb.x1 - bb.x0) / s,
                (bb.y1 - bb.y0) / s,
            ]);
        }
    }
    Rc::from(out)
}

impl LayoutSeen {
    #[inline]
    pub(super) fn clear_field_selection_cache(&self) {
        *self.field_selection_cache.borrow_mut() = None;
    }

    /// Clears `unmoved_seen` after `rects.field_selection` changes so the stored `(addr, len)`
    /// always refers to the live slice currently held by `rects.field_selection`.
    #[inline]
    pub(super) fn note_field_selection_seen_updated(&mut self) {
        if let Some(c) = self.field_selection_cache.get_mut() {
            c.unmoved_seen = None;
        }
    }

    /// Drops the cached entry unless its `boxes` allocation is shared with `rects.field_selection`.
    #[inline]
    pub(super) fn drop_unshared_field_selection_cache(&mut self) {
        let seen = &self.rects.field_selection;
        let cache = self.field_selection_cache.get_mut();
        let shared = cache
            .as_ref()
            .is_some_and(|c| seen.as_ref().is_some_and(|(_, sb)| Rc::ptr_eq(sb, &c.boxes)));
        if !shared {
            *cache = None;
        }
    }

    /// Whether any watched field-selection key in `keys` observes a move from
    /// `self.rects.field_selection` to `now`, short-circuiting on shared `Rc` or an already
    /// verified sub-threshold pair.
    pub(super) fn field_selection_changed_for_keys<'a>(
        &self,
        now: &FieldSelection,
        mut keys: impl Iterator<Item = &'a str>,
    ) -> bool {
        match (&self.rects.field_selection, now) {
            (None, None) => false,
            (Some((sp, _)), None) => keys.any(|k| field_path_matches(sp, k)),
            (None, Some((np, _))) => keys.any(|k| field_path_matches(np, k)),
            (Some((sp, sb)), Some((np, nb))) if sp != np => keys.any(|k| {
                match (field_path_matches(sp, k), field_path_matches(np, k)) {
                    (false, false) => false,
                    (true, true) => boxes_moved(sb, nb),
                    (true, false) | (false, true) => true,
                }
            }),
            (Some((sp, sb)), Some((_, nb))) => {
                if Rc::ptr_eq(sb, nb) {
                    return false;
                }
                let seen_id = (sb.as_ptr().addr(), sb.len());
                let cached_unmoved = self
                    .field_selection_cache
                    .borrow()
                    .as_ref()
                    .is_some_and(|c| Rc::ptr_eq(&c.boxes, nb) && c.unmoved_seen == Some(seen_id));
                if cached_unmoved || !keys.any(|k| field_path_matches(sp, k)) {
                    return false;
                }
                let moved = boxes_moved(sb, nb);
                if !moved
                    && let Some(c) = self.field_selection_cache.borrow_mut().as_mut()
                    && Rc::ptr_eq(&c.boxes, nb)
                {
                    c.unmoved_seen = Some(seen_id);
                }
                moved
            }
        }
    }
}

impl RuntimeCore {
    /// The selection's line boxes laid out in the last commit's nodes.
    pub(super) fn selection_boxes(&self) -> Vec<[f32; 4]> {
        let mut out = Vec::new();
        for (i, a, b) in self.selection_ranges() { self.text_boxes(&self.tree.nodes, i, a, b, &mut out); }
        out
    }

    /// The selection's ranges by the path of each selected text. A measure reads them before it
    /// runs: reusing a `memo` moves its nodes out of the last commit's, leaving placeholders
    /// the selection can't be found in.
    pub(crate) fn selection_by_path(&self) -> Vec<SelectedRange> {
        self.selection_ranges().into_iter().map(|(i, a, b)| (self.tree.nodes[i].path.to_string(), a, b)).collect()
    }

    /// The line boxes of `ranges` laid out in a measure's `nodes`, found there by path.
    pub(super) fn selection_boxes_in(&self, nodes: &[Node], ranges: &[SelectedRange]) -> Vec<[f32; 4]> {
        let mut out = Vec::new();
        for (path, a, b) in ranges {
            if let Some(j) = nodes.iter().position(|n| n.path == *path) { self.text_boxes(nodes, j, *a, *b, &mut out); }
        }
        out
    }

    /// Pushes the line boxes of bytes `a..b` of node `j`'s text onto `out`.
    fn text_boxes(&self, nodes: &[Node], j: usize, a: usize, b: usize, out: &mut Vec<[f32; 4]>) {
        let n = &nodes[j];
        let Some(spec) = n.text() else { return };
        if let Some(pt) = spec.positioned() {
            let len = pt.len();
            let (a, b) = (a.min(len), b.min(len));
            if a >= b { return; }
            let [x, y, w, h] = self.laid_out(nodes, j);
            let tf = super::selection::positioned::PositionedTransform::from_window_box(self.tree.tables.node_inset(n), pt, [x, y, x + w, y + h], 1.0);
            pt.for_each_range_box(a, b, |r| out.push(tf.rect_xywh(r)));
            return;
        }
        let Some(laid) = &n.text_layout() else { return };
        let flow = laid.view();
        let len = spec.display_str(n.input.as_deref()).len();
        let (a, b) = (a.min(len), b.min(len));
        if a >= b { return; }
        let (a, b) = n.elided.map_or((a, b), |e| e.range(a, b));
        let [x, y, w, h] = self.laid_out(nodes, j);
        let s = self.env.scale;
        let [ox, oy] = links::origin(self.tree.tables.node_inset(n), spec, flow, [x, y, x + w, y + h], s, 1.0);
        for (bb, _) in flow.range_boxes(a, b, true) {
            let (x0, y0) = (ox + bb.x0 / s, oy + bb.y0 / s);
            out.push([x0, y0, (bb.x1 - bb.x0) / s, (bb.y1 - bb.y0) / s]);
        }
    }

    /// The focused (or menu-held) non-secure text field's path and selection line boxes in `nodes`.
    pub(super) fn field_selection_boxes_in(&self, nodes: &[Node]) -> FieldSelection {
        let out = self.resolve_field_selection(nodes, true);
        if out.is_none() {
            self.commit.layout_seen.clear_field_selection_cache();
        }
        out
    }

    /// Uncached oracle matching [`Self::field_selection_boxes_in`] without reading or mutating
    /// `field_selection_cache` or counting `range_boxes` queries.
    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn field_selection_boxes_uncached(&self, nodes: &[Node]) -> FieldSelection {
        self.resolve_field_selection(nodes, false)
    }

    fn resolve_field_selection(&self, nodes: &[Node], use_cache: bool) -> FieldSelection {
        let live_tree = std::ptr::eq(nodes, self.tree.nodes.as_slice());
        let i = nodes
            .iter()
            .enumerate()
            .position(|(i, n)| {
                (!live_tree || !self.subtree_exiting(i))
                    && n.input.as_ref().is_some_and(|inp| inp.edit.focused)
            })
            .or_else(|| {
                let held = self.menu_held_input()?;
                if live_tree {
                    Some(held)
                } else {
                    let path = &self.tree.nodes[held].path;
                    nodes.iter().position(|n| n.path == *path)
                }
            })?;
        let n = &nodes[i];
        if n.is_secure() {
            return None;
        }
        let (Some(inp), Some(spec), Some(laid)) = (n.input.as_ref(), n.text(), n.text_layout())
        else {
            return None;
        };
        if inp.edit.preedit().is_some() {
            return None;
        }
        let mut single = [(0usize, 0usize); 1];
        let mut multi: Vec<(usize, usize)> = Vec::new();
        let displayed_ranges: &[(usize, usize)] = if !inp.edit.has_extra_carets() {
            let (a, b) = inp.edit.range();
            if a == b {
                return None;
            }
            let (da, db) = inp.edit.display_selection_range(a, b);
            if da >= db {
                return None;
            }
            single[0] = (da, db);
            &single
        } else {
            let secondary = inp.edit.secondary_carets();
            multi.reserve(1 + secondary.size_hint().0);
            let (a, b) = inp.edit.range();
            if a != b {
                multi.push((a, b));
            }
            for (sa, sf, _) in secondary {
                if sa != sf {
                    multi.push((sa.min(sf), sa.max(sf)));
                }
            }
            if multi.is_empty() {
                return None;
            }
            multi.sort_unstable();
            multi.retain_mut(|range| {
                let (da, db) = inp.edit.display_selection_range(range.0, range.1);
                *range = (da, db);
                da < db
            });
            if multi.is_empty() {
                return None;
            }
            &multi
        };
        let [ox, oy] = self.field_text_origin(nodes, i, inp, spec, laid);
        let s = self.env.scale;
        let origin_bits = [ox.to_bits(), oy.to_bits()];
        let scale_bits = s.to_bits();
        let path = n.path.as_str();
        let cache_id = (use_cache && ox.is_finite() && oy.is_finite() && s.is_finite() && s > 0.0)
            .then(|| FieldLayoutId::of(&self.text, laid))
            .flatten();
        if let Some(layout_id) = cache_id {
            let hit = self
                .commit
                .layout_seen
                .field_selection_cache
                .borrow()
                .as_ref()
                .and_then(|c| {
                    (c.layout_id == layout_id
                        && c.origin_bits == origin_bits
                        && c.scale_bits == scale_bits
                        && &*c.path == path
                        && &*c.displayed_ranges == displayed_ranges)
                        .then(|| (Rc::clone(&c.path), Rc::clone(&c.boxes)))
                });
            if let Some(hit) = hit {
                return Some(hit);
            }
        }
        let boxes = materialize_displayed_range_boxes(laid, displayed_ranges, ox, oy, s, use_cache);
        if boxes.is_empty() {
            return None;
        }
        if !use_cache {
            return Some((n.path.to_rc(), boxes));
        }
        let Some(layout_id) = cache_id else {
            self.commit.layout_seen.clear_field_selection_cache();
            return Some((n.path.to_rc(), boxes));
        };
        // Share the live `rects.field_selection` `Rc` when a reflowed layout produces bit-identical
        // boxes so the entry stays shared across `env_changed` / `flush_cold` / `shrink_tables`.
        let (path_rc, boxes) = match self.commit.layout_seen.rects.field_selection.as_ref() {
            Some((sp, sb)) if &**sp == path && boxes_bit_eq(sb, &boxes) => {
                (Rc::clone(sp), Rc::clone(sb))
            }
            _ => (n.path.to_rc(), boxes),
        };
        *self.commit.layout_seen.field_selection_cache.borrow_mut() = Some(FieldSelectionCache {
            path: Rc::clone(&path_rc),
            layout_id,
            origin_bits,
            scale_bits,
            displayed_ranges: displayed_ranges.into(),
            boxes: Rc::clone(&boxes),
            unmoved_seen: None,
        });
        Some((path_rc, boxes))
    }

    /// Once a frame: the selection moved since the view last read it (a drag, a click, code,
    /// scrolling). That isn't layout feedback, so the view re-runs as for a state change.
    pub(super) fn selection_read_moved(&self) -> bool {
        let seen = &self.commit.layout_seen.rects;
        seen.contains_key(SELECTION) && boxes_moved(&seen.selection, &self.selection_boxes())
    }

    /// Once a frame (or after scroll requests): a watched field selection moved since the view
    /// last read it. That isn't layout feedback, so the view re-runs as for a state change.
    pub(in crate::runtime) fn field_selection_read_moved(&self) -> bool {
        if self.touch_selection_read_moved() {
            return true;
        }
        let seen = &self.commit.layout_seen;
        let mut keys = seen.reads.iter().filter_map(|r| field_selection_read_key(&r.key)).peekable();
        if keys.peek().is_none() { return false; }
        let now = self.field_selection_boxes_in(&self.tree.nodes);
        seen.field_selection_changed_for_keys(&now, keys)
    }
}
