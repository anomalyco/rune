use super::*;
use super::layout_read::LayoutSeen;
#[doc(hidden)] pub use rune_el::runtime::selection_rects::*;

/// Monotonic, non-owning identity of a text field's laid-out text.
///
/// Holds no `Rc` or `Weak` to `ParagraphLayout` or `BrokenParagraph`, so sole-owner
/// `fill_paragraphs_in_place` and `BrokenParagraph` pool recycling remain unblocked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum FieldLayoutId {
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
#[doc(hidden)] pub struct FieldSelectionCache {
    #[doc(hidden)] pub path: Rc<str>,
    #[doc(hidden)] pub layout_id: FieldLayoutId,
    #[doc(hidden)] pub origin_bits: [u32; 2],
    #[doc(hidden)] pub scale_bits: u32,
    #[doc(hidden)] pub displayed_ranges: Box<[(usize, usize)]>,
    #[doc(hidden)] pub boxes: Rc<[[f32; 4]]>,
    /// `(addr, len)` of the `rects.field_selection` slice once `!boxes_moved(seen, &self.boxes)`
    /// was verified; cleared on every write to `rects.field_selection` so it never aliases a
    /// replaced allocation or requires dereferencing.
    #[doc(hidden)] pub unmoved_seen: Option<(usize, usize)>,
}

#[cfg(any(test, feature = "test-helpers"))]
thread_local! {
    static FIELD_SELECTION_RANGE_QUERIES: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
}

#[cfg(any(test, feature = "test-helpers"))]
#[inline]
fn note_field_selection_range_query() {
    FIELD_SELECTION_RANGE_QUERIES.with(|c| c.set(c.get() + 1));
}

#[cfg(not(any(test, feature = "test-helpers")))]
#[inline(always)]
fn note_field_selection_range_query() {}

/// Returns and resets the number of `TextFlow::range_boxes` calls issued by cached
/// `field_selection_boxes_in` on the current thread.
#[cfg(any(test, feature = "test-helpers"))]
#[allow(dead_code)]
#[doc(hidden)] pub fn take_field_selection_range_queries() -> usize {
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
    #[doc(hidden)] pub fn clear_field_selection_cache(&self) {
        *self.field_selection_cache.borrow_mut() = None;
    }

    /// Clears `unmoved_seen` after `rects.field_selection` changes so the stored `(addr, len)`
    /// always refers to the live slice currently held by `rects.field_selection`.
    #[inline]
    #[doc(hidden)] pub fn note_field_selection_seen_updated(&mut self) {
        if let Some(c) = self.field_selection_cache.get_mut() {
            c.unmoved_seen = None;
        }
    }

    /// Drops the cached entry unless its `boxes` allocation is shared with `rects.field_selection`.
    #[inline]
    #[doc(hidden)] pub fn drop_unshared_field_selection_cache(&mut self) {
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
    #[doc(hidden)] pub fn field_selection_changed_for_keys<'a>(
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
    #[doc(hidden)] pub fn selection_boxes(&self) -> Vec<[f32; 4]> {
        let mut out = Vec::new();
        for (i, a, b) in self.selection_ranges() { self.text_boxes(&self.tree.nodes, i, a, b, &mut out); }
        out
    }

    /// The selection's ranges by the path of each selected text. A measure reads them before it
    /// runs: reusing a `memo` moves its nodes out of the last commit's, leaving placeholders
    /// the selection can't be found in.
    #[doc(hidden)] pub fn selection_by_path(&self) -> Vec<SelectedRange> {
        self.selection_ranges().into_iter().map(|(i, a, b)| (self.tree.nodes[i].path.to_string(), a, b)).collect()
    }

    /// The line boxes of `ranges` laid out in a measure's `nodes`, found there by path.
    #[doc(hidden)] pub fn selection_boxes_in(&self, nodes: &[Node], ranges: &[SelectedRange]) -> Vec<[f32; 4]> {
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
    #[doc(hidden)] pub fn field_selection_boxes_in(&self, nodes: &[Node]) -> FieldSelection {
        let out = self.resolve_field_selection(nodes, true);
        if out.is_none() {
            self.commit.layout_seen.clear_field_selection_cache();
        }
        out
    }

    /// Uncached oracle matching [`Self::field_selection_boxes_in`] without reading or mutating
    /// `field_selection_cache` or counting `range_boxes` queries.
    #[cfg(any(test, feature = "test-helpers"))]
    #[allow(dead_code)]
    #[doc(hidden)] pub fn field_selection_boxes_uncached(&self, nodes: &[Node]) -> FieldSelection {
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
            rune_core::sort::small_sort_unstable_by(&mut multi, |a, b| a < b);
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
    #[doc(hidden)] pub fn selection_read_moved(&self) -> bool {
        let seen = &self.commit.layout_seen.rects;
        seen.contains_key(SELECTION) && boxes_moved(&seen.selection, &self.selection_boxes())
    }

    /// Once a frame (or after scroll requests): a watched field selection moved since the view
    /// last read it. That isn't layout feedback, so the view re-runs as for a state change.
    #[doc(hidden)] pub fn field_selection_read_moved(&self) -> bool {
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
