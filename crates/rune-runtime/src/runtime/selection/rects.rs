use super::*;
use super::layout_read::LayoutSeen;
use crate::runtime::input::focus::set::fallback::find_node_at_path;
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

/// Single-entry cache for the active text field's unclipped selection union in text-local device
/// pixels (independent of scroll origin and scale) plus its incremental paragraph summary.
#[derive(Debug)]
#[doc(hidden)] pub struct FieldSelectionBoundsCache {
    #[doc(hidden)] pub path: Rc<str>,
    #[doc(hidden)] pub layout_id: FieldLayoutId,
    #[doc(hidden)] pub displayed_ranges: Box<[(usize, usize)]>,
    #[doc(hidden)] pub bounds_px: crate::text::BoundingBox,
    edges: crate::text::RangeEdgeBounds,
    projected: Option<([u32; 3], [f32; 4])>,
    #[doc(hidden)] pub index: Option<Box<crate::text::RangeBoundsCache>>,
}

#[cfg(any(test, feature = "test-helpers"))]
rune_core::tls::thread_local! {
    static FIELD_SELECTION_RANGE_QUERIES: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
    static FIELD_SELECTION_BOUNDS_QUERIES: std::cell::Cell<usize> =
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

#[cfg(any(test, feature = "test-helpers"))]
#[inline]
fn note_field_selection_bounds_query() {
    FIELD_SELECTION_BOUNDS_QUERIES.with(|c| c.set(c.get() + 1));
}

#[cfg(not(any(test, feature = "test-helpers")))]
#[inline(always)]
fn note_field_selection_bounds_query() {}

/// Returns and resets the number of `TextFlow::range_boxes` calls issued by cached
/// `field_selection_boxes_in` on the current thread.
#[cfg(any(test, feature = "test-helpers"))]
#[allow(dead_code)]
#[doc(hidden)] pub fn take_field_selection_range_queries() -> usize {
    FIELD_SELECTION_RANGE_QUERIES.with(|c| c.replace(0))
}

/// Returns and resets the number of `TextFlow::range_bounds*` calls issued by cached
/// `field_selection_bounds_in` on the current thread.
#[cfg(any(test, feature = "test-helpers"))]
#[allow(dead_code)]
#[doc(hidden)] pub fn take_field_selection_bounds_queries() -> usize {
    FIELD_SELECTION_BOUNDS_QUERIES.with(|c| c.replace(0))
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

fn fold_projected_range_boxes(
    flow: crate::text::TextFlow<'_>,
    displayed_ranges: &[(usize, usize)],
    ox: f32,
    oy: f32,
    s: f32,
) -> Option<[f32; 4]> {
    let mut out: Option<(f32, f32, f32, f32)> = None;
    for &(da, db) in displayed_ranges {
        for (bb, _) in flow.range_boxes(da, db, true) {
            let rx = ox + bb.x0 / s;
            let ry = oy + bb.y0 / s;
            let rw = (bb.x1 - bb.x0) / s;
            let rh = (bb.y1 - bb.y0) / s;
            let (rx1, ry1) = (rx + rw, ry + rh);
            out = Some(match out {
                Some((x0, y0, x1, y1)) => (x0.min(rx), y0.min(ry), x1.max(rx1), y1.max(ry1)),
                None => (rx, ry, rx1, ry1),
            });
        }
    }
    out.map(|(x0, y0, x1, y1)| [x0, y0, x1 - x0, y1 - y0])
}

fn project_window_bounds(
    edges: crate::text::RangeEdgeBounds,
    laid: &crate::text::TextLayout,
    displayed_ranges: &[(usize, usize)],
    ox: f32,
    oy: f32,
    s: f32,
) -> Option<[f32; 4]> {
    if let Some(rect) = edges.project_exact(ox, oy, s) {
        return Some(rect);
    }
    fold_projected_range_boxes(laid.view(), displayed_ranges, ox, oy, s)
}

fn materialize_displayed_range_edge_bounds(
    laid: &crate::text::TextLayout,
    displayed_ranges: &[(usize, usize)],
    count_queries: bool,
) -> Option<crate::text::RangeEdgeBounds> {
    let flow = laid.view();
    let mut out: Option<crate::text::RangeEdgeBounds> = None;
    for &(da, db) in displayed_ranges {
        if count_queries {
            note_field_selection_bounds_query();
        }
        let Some(eb) = flow.range_edge_bounds_with_cache(da, db, true, None) else {
            continue;
        };
        out = Some(match out {
            Some(acc) => acc.union_disjoint(eb),
            None => eb,
        });
    }
    out
}

enum DisplayedRanges {
    Single((usize, usize)),
    Multi(Vec<(usize, usize)>),
}

impl DisplayedRanges {
    #[inline]
    fn as_slice(&self) -> &[(usize, usize)] {
        match self {
            Self::Single(r) => std::slice::from_ref(r),
            Self::Multi(v) => v.as_slice(),
        }
    }
}

struct ActiveFieldSelection<'a> {
    node: &'a Node,
    laid: &'a crate::text::TextLayout,
    ranges: DisplayedRanges,
    ox: f32,
    oy: f32,
    s: f32,
}

impl LayoutSeen {
    #[inline]
    #[doc(hidden)] pub fn clear_field_selection_cache(&self) {
        *self.field_selection_cache.borrow_mut() = None;
    }

    #[inline]
    #[doc(hidden)] pub fn clear_field_selection_bounds_cache(&self) {
        *self.field_selection_bounds_cache.borrow_mut() = None;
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

    /// Drops the cached device-pixel bounds and incremental paragraph summary while leaving
    /// `rects.field_selection_bounds` intact as the drift baseline.
    #[inline]
    #[doc(hidden)] pub fn drop_field_selection_bounds_cache(&mut self) {
        *self.field_selection_bounds_cache.get_mut() = None;
    }

    /// Heap bytes owned by `field_selection_bounds_cache`.
    #[doc(hidden)] pub fn field_selection_bounds_cache_bytes(&self) -> usize {
        self.field_selection_bounds_cache.borrow().as_ref().map_or(0, |c| {
            let ranges = c.displayed_ranges.len().saturating_mul(std::mem::size_of::<(usize, usize)>());
            let index = c.index.as_deref().map_or(0, |idx| {
                std::mem::size_of::<crate::text::RangeBoundsCache>().saturating_add(idx.heap_bytes())
            });
            ranges.saturating_add(index)
        })
    }

    /// Whether any watched field-selection-bounds key in `keys` observes a move from the stored
    /// `field_selection_bounds` baseline in `self.rects` to `now`.
    #[doc(hidden)] pub fn field_selection_bounds_changed_for_keys<'a>(
        &self,
        now: &FieldSelectionBounds,
        mut keys: impl Iterator<Item = &'a str>,
    ) -> bool {
        match (seen_field_selection_bounds(&self.rects), now) {
            (None, None) => false,
            (Some((sp, _)), None) => keys.any(|k| field_path_matches(sp, k)),
            (None, Some((np, _))) => keys.any(|k| field_path_matches(np, k)),
            (Some((sp, sb)), Some((np, nb))) if sp != &**np => keys.any(|k| {
                match (field_path_matches(sp, k), field_path_matches(np, k)) {
                    (false, false) => false,
                    (true, true) => super::layout_read::moved(Some(sb), Some(*nb)),
                    (true, false) | (false, true) => true,
                }
            }),
            (Some((sp, sb)), Some((_, nb))) => {
                super::layout_read::moved(Some(sb), Some(*nb))
                    && keys.any(|k| field_path_matches(sp, k))
            }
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
        for (i, a, b) in self.selection_ranges() { self.text_boxes(None, i, a, b, &mut out); }
        out
    }

    /// The selection's ranges by the path of each selected text. A measure reads them before it
    /// runs: reusing a `memo` moves its nodes out of the last commit's, leaving placeholders
    /// the selection can't be found in.
    #[doc(hidden)] pub fn selection_by_path(&self) -> Vec<SelectedRange> {
        self.selection_ranges().into_iter().map(|(i, a, b)| (self.tree.node(i).path.to_string(), a, b)).collect()
    }

    /// [`Self::selection_boxes_in`] on the committed `TreeState`.
    #[doc(hidden)] pub fn selection_boxes_in_tree(&self, ranges: &[SelectedRange]) -> Vec<[f32; 4]> {
        self.selection_boxes_opt(None, ranges)
    }

    /// The line boxes of `ranges` laid out in a measure's `nodes`, found there by path.
    #[doc(hidden)] pub fn selection_boxes_in(&self, nodes: &[Node], ranges: &[SelectedRange]) -> Vec<[f32; 4]> {
        self.selection_boxes_opt(self.normalize_slice_nodes(nodes), ranges)
    }

    fn selection_boxes_opt(&self, nodes: Option<&[Node]>, ranges: &[SelectedRange]) -> Vec<[f32; 4]> {
        let mut out = Vec::new();
        for (path, a, b) in ranges {
            let found = nodes.map_or_else(|| self.find_path_in_tree(path), |ns| find_node_at_path(&self.tree, ns, path));
            if let Some(j) = found { self.text_boxes(nodes, j, *a, *b, &mut out); }
        }
        out
    }

    /// Pushes the line boxes of bytes `a..b` of node `j`'s text onto `out`.
    fn text_boxes(&self, nodes: Option<&[Node]>, j: usize, a: usize, b: usize, out: &mut Vec<[f32; 4]>) {
        let n = nodes.map_or_else(|| self.tree.node(j), |ns| &ns[j]);
        let Some(spec) = n.text() else { return };
        let laid_out = || nodes.map_or_else(|| self.placed_tree(j, true), |ns| self.laid_out(ns, j));
        if let Some(pt) = spec.positioned() {
            let len = pt.len();
            let (a, b) = (a.min(len), b.min(len));
            if a >= b { return; }
            let [x, y, w, h] = laid_out();
            let tf = super::selection::positioned::PositionedTransform::from_window_box(self.node_inset(n), pt, [x, y, x + w, y + h], 1.0);
            pt.for_each_range_box(a, b, |r| out.push(tf.rect_xywh(r)));
            return;
        }
        let Some(laid) = &n.text_layout() else { return };
        let flow = laid.view();
        let len = spec.display_str(n.input.as_deref()).len();
        let (a, b) = (a.min(len), b.min(len));
        if a >= b { return; }
        let (a, b) = n.elided.map_or((a, b), |e| e.range(a, b));
        let [x, y, w, h] = laid_out();
        let s = self.env.scale;
        let [ox, oy] = links::origin(self.node_inset(n), spec, flow, [x, y, x + w, y + h], s, 1.0);
        for (bb, _) in flow.range_boxes(a, b, true) {
            let (x0, y0) = (ox + bb.x0 / s, oy + bb.y0 / s);
            out.push([x0, y0, (bb.x1 - bb.x0) / s, (bb.y1 - bb.y0) / s]);
        }
    }

    /// The focused (or menu-held) non-secure text field's path and selection line boxes in `nodes`.
    #[doc(hidden)] pub fn field_selection_boxes_in_tree(&self) -> FieldSelection {
        self.field_selection_boxes_opt(None)
    }

    #[doc(hidden)] pub fn field_selection_boxes_in(&self, nodes: &[Node]) -> FieldSelection {
        self.field_selection_boxes_opt(self.normalize_slice_nodes(nodes))
    }

    fn field_selection_boxes_opt(&self, nodes: Option<&[Node]>) -> FieldSelection {
        let out = self.resolve_field_selection(nodes, true);
        if out.is_none() { self.commit.layout_seen.clear_field_selection_cache(); }
        out
    }

    /// Uncached oracle matching [`Self::field_selection_boxes_in`] without reading or mutating
    /// `field_selection_cache` or counting `range_boxes` queries.
    #[cfg(any(test, feature = "test-helpers"))]
    #[allow(dead_code)]
    #[doc(hidden)] pub fn field_selection_boxes_uncached(&self, nodes: &[Node]) -> FieldSelection {
        self.resolve_field_selection(self.normalize_slice_nodes(nodes), false)
    }

    /// [`Self::field_selection_boxes_uncached`] on the committed `TreeState`.
    #[cfg(any(test, feature = "test-helpers"))]
    #[allow(dead_code)]
    #[doc(hidden)] pub fn field_selection_boxes_uncached_tree(&self) -> FieldSelection {
        self.resolve_field_selection(None, false)
    }

    /// [`Self::field_selection_bounds_in`] on the committed `TreeState`.
    #[doc(hidden)] pub fn field_selection_bounds_in_tree(&self) -> FieldSelectionBounds {
        self.field_selection_bounds_opt(None)
    }

    /// The focused (or menu-held) non-secure text field's path and unclipped selection union in
    /// `nodes`, cached in device pixels so scrolls re-project in O(1) and single-endpoint moves on
    /// `ParagraphLayout` reuse the unchanged interior.
    #[doc(hidden)] pub fn field_selection_bounds_in(&self, nodes: &[Node]) -> FieldSelectionBounds {
        self.field_selection_bounds_opt(self.normalize_slice_nodes(nodes))
    }

    fn field_selection_bounds_opt(&self, nodes: Option<&[Node]>) -> FieldSelectionBounds {
        let out = self.resolve_field_selection_bounds(nodes, true);
        if out.is_none() { self.commit.layout_seen.clear_field_selection_bounds_cache(); }
        out
    }

    /// Uncached oracle matching [`Self::field_selection_bounds_in`] without reading or mutating
    /// `field_selection_bounds_cache` or counting bounds queries.
    #[cfg(any(test, feature = "test-helpers"))]
    #[allow(dead_code)]
    #[doc(hidden)] pub fn field_selection_bounds_uncached(&self, nodes: &[Node]) -> FieldSelectionBounds {
        self.resolve_field_selection_bounds(self.normalize_slice_nodes(nodes), false)
    }

    /// [`Self::field_selection_bounds_uncached`] on the committed `TreeState`.
    #[cfg(any(test, feature = "test-helpers"))]
    #[allow(dead_code)]
    #[doc(hidden)] pub fn field_selection_bounds_uncached_tree(&self) -> FieldSelectionBounds {
        self.resolve_field_selection_bounds(None, false)
    }

    /// Uncached oracle folding each per-rect projected [`crate::text::TextFlow::range_boxes`] box
    /// in window points so tests can assert 0-ULP window-space parity.
    #[cfg(any(test, feature = "test-helpers"))]
    #[allow(dead_code)]
    #[doc(hidden)] pub fn field_selection_bounds_from_boxes(&self, nodes: &[Node]) -> FieldSelectionBounds {
        let target = self.active_field_selection(self.normalize_slice_nodes(nodes))?;
        let rect = fold_projected_range_boxes(target.laid.view(), target.ranges.as_slice(), target.ox, target.oy, target.s)?;
        Some((target.node.path.to_rc(), rect))
    }

    /// [`Self::field_selection_bounds_from_boxes`] on the committed `TreeState`.
    #[cfg(any(test, feature = "test-helpers"))]
    #[allow(dead_code)]
    #[doc(hidden)] pub fn field_selection_bounds_from_boxes_tree(&self) -> FieldSelectionBounds {
        let target = self.active_field_selection(None)?;
        let rect = fold_projected_range_boxes(target.laid.view(), target.ranges.as_slice(), target.ox, target.oy, target.s)?;
        Some((target.node.path.to_rc(), rect))
    }

    fn active_field_selection<'a>(&'a self, nodes: Option<&'a [Node]>) -> Option<ActiveFieldSelection<'a>> {
        let i = match nodes {
            None => self.tree.walk_nodes()
                .find_map(|(i, n)| (!self.subtree_exiting(i) && n.input.as_ref().is_some_and(|inp| inp.edit.focused)).then_some(i))
                .or_else(|| self.menu_held_input())?,
            Some(ns) => ns.iter()
                .position(|n| n.input.as_ref().is_some_and(|inp| inp.edit.focused))
                .or_else(|| {
                    let held = self.menu_held_input()?;
                    find_node_at_path(&self.tree, ns, &self.tree.node(held).path)
                })?,
        };
        let node = nodes.map_or_else(|| self.tree.node(i), |ns| &ns[i]);
        if node.is_secure() {
            return None;
        }
        let (Some(inp), Some(spec), Some(laid)) = (node.input.as_ref(), node.text(), node.text_layout())
        else {
            return None;
        };
        if inp.edit.preedit().is_some() {
            return None;
        }
        let ranges = if !inp.edit.has_extra_carets() {
            let (a, b) = inp.edit.range();
            if a == b {
                return None;
            }
            let (da, db) = inp.edit.display_selection_range(a, b);
            if da >= db {
                return None;
            }
            DisplayedRanges::Single((da, db))
        } else {
            let secondary = inp.edit.secondary_carets();
            let mut multi = Vec::with_capacity(1 + secondary.size_hint().0);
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
            DisplayedRanges::Multi(multi)
        };
        let [ox, oy] = self.field_text_origin_opt(nodes, i, inp, spec, laid);
        Some(ActiveFieldSelection { node, laid, ranges, ox, oy, s: self.env.scale })
    }

    fn resolve_field_selection(&self, nodes: Option<&[Node]>, use_cache: bool) -> FieldSelection {
        let target = self.active_field_selection(nodes)?;
        let (n, laid, ox, oy, s) = (target.node, target.laid, target.ox, target.oy, target.s);
        let displayed_ranges = target.ranges.as_slice();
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

    fn resolve_field_selection_bounds(&self, nodes: Option<&[Node]>, use_cache: bool) -> FieldSelectionBounds {
        let target = self.active_field_selection(nodes)?;
        let (n, laid, ox, oy, s) = (target.node, target.laid, target.ox, target.oy, target.s);
        let displayed_ranges = target.ranges.as_slice();
        let path = n.path.as_str();
        let shared_path = |fallback: Option<&Rc<str>>| -> Rc<str> {
            fallback.map_or_else(|| n.path.to_rc(), Rc::clone)
        };
        let cache_id = (use_cache && ox.is_finite() && oy.is_finite() && s.is_finite() && s > 0.0)
            .then(|| FieldLayoutId::of(&self.text, laid))
            .flatten();
        if let Some(layout_id) = cache_id {
            let mut slot = self.commit.layout_seen.field_selection_bounds_cache.borrow_mut();
            if let Some(c) = slot.as_mut()
                && c.layout_id == layout_id
                && &*c.path == path
            {
                let proj_key = [ox.to_bits(), oy.to_bits(), s.to_bits()];
                if &*c.displayed_ranges == displayed_ranges {
                    let rect = match c.projected {
                        Some((k, rect)) if k == proj_key => rect,
                        _ => {
                            let rect = project_window_bounds(c.edges, laid, displayed_ranges, ox, oy, s)?;
                            c.projected = Some((proj_key, rect));
                            rect
                        }
                    };
                    let path_rc = shared_path(Some(&c.path));
                    c.path = Rc::clone(&path_rc);
                    return Some((path_rc, rect));
                }
                if let &DisplayedRanges::Single((da, db)) = &target.ranges
                    && matches!(laid, crate::text::TextLayout::Paragraphs(_))
                {
                    note_field_selection_bounds_query();
                    let mut index = c.index.take();
                    let Some(edges) = laid.view().range_edge_bounds_with_cache(da, db, true, Some(&mut index)) else {
                        *slot = None;
                        return None;
                    };
                    let Some(rect) = project_window_bounds(edges, laid, displayed_ranges, ox, oy, s) else {
                        *slot = None;
                        return None;
                    };
                    if c.displayed_ranges.len() == 1 {
                        c.displayed_ranges[0] = (da, db);
                    } else {
                        c.displayed_ranges = Box::from([(da, db)]);
                    }
                    c.bounds_px = edges.bounds;
                    c.edges = edges;
                    c.projected = Some((proj_key, rect));
                    c.index = index;
                    let path_rc = shared_path(Some(&c.path));
                    c.path = Rc::clone(&path_rc);
                    return Some((path_rc, rect));
                }
            }
            let mut index = None;
            let edges = match &target.ranges {
                &DisplayedRanges::Single((da, db)) => {
                    note_field_selection_bounds_query();
                    laid.view().range_edge_bounds_with_cache(da, db, true, Some(&mut index))
                }
                &DisplayedRanges::Multi(_) => {
                    materialize_displayed_range_edge_bounds(laid, displayed_ranges, true)
                }
            };
            let Some(edges) = edges else {
                *slot = None;
                return None;
            };
            let Some(rect) = project_window_bounds(edges, laid, displayed_ranges, ox, oy, s) else {
                *slot = None;
                return None;
            };
            let proj_key = [ox.to_bits(), oy.to_bits(), s.to_bits()];
            let path_rc = shared_path(None);
            *slot = Some(FieldSelectionBoundsCache {
                path: Rc::clone(&path_rc),
                layout_id,
                displayed_ranges: displayed_ranges.into(),
                bounds_px: edges.bounds,
                edges,
                projected: Some((proj_key, rect)),
                index,
            });
            return Some((path_rc, rect));
        }
        let edges = materialize_displayed_range_edge_bounds(laid, displayed_ranges, use_cache)?;
        let rect = project_window_bounds(edges, laid, displayed_ranges, ox, oy, s)?;
        if use_cache {
            self.commit.layout_seen.clear_field_selection_bounds_cache();
        }
        Some((shared_path(None), rect))
    }

    /// Once a frame (or after scroll requests): a watched field selection moved since the view
    /// last read it. That isn't layout feedback, so the view re-runs as for a state change.
    #[doc(hidden)] pub fn field_selection_read_moved(&self) -> bool {
        if self.touch_selection_read_moved() {
            return true;
        }
        let seen = &self.commit.layout_seen;
        let mut keys = seen.reads.iter().filter_map(|r| field_selection_read_key(&r.key)).peekable();
        if keys.peek().is_some() {
            let now = self.field_selection_boxes_in_tree();
            if seen.field_selection_changed_for_keys(&now, keys) {
                return true;
            }
        }
        let mut bkeys = seen.reads.iter().filter_map(|r| field_selection_bounds_read_key(&r.key)).peekable();
        if bkeys.peek().is_none() {
            return false;
        }
        let now = self.field_selection_bounds_in_tree();
        seen.field_selection_bounds_changed_for_keys(&now, bkeys)
    }
}
