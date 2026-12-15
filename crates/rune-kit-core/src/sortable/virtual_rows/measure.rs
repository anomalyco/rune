//! Bounded, O(mounted) measurement cache and drop-target resolution for virtualized
//! [`SortableList`](super::super::SortableList) rows.

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::ops::Range;

use rune::{El, Live};

use super::super::layout::{
    DROP_ONTO_EDGE_FRACTION, DragIdSet, HitApproach, ResolvedDragTarget, gap_to_destination_index,
    pointer_past_item_threshold, rect_contains_y, rect_has_height,
};
use super::super::machine::SortableTarget;
use super::super::types::SortableHitPolicy;

const DEFAULT_ESTIMATED_ROW_HEIGHT: f32 = 32.0;
const PRUNE_MIN_ROWS: usize = 256;
const PRUNE_MARGIN: usize = 128;
const FALLBACK_PAGE_STEP: usize = 10;

/// Live rect and metadata for one mounted virtual row.
pub(crate) struct VirtualRowEntry {
    pub id: String,
    pub rect: Live<[f32; 4]>,
    pub allow_drop_onto: bool,
    pub selected: bool,
    pub item_draggable: bool,
}

/// Plain-data viewport and scroll snapshot passed to [`SortableState`](super::super::SortableState)
/// during virtual pointer drags.
#[derive(Clone, Copy, Debug)]
pub(crate) struct VirtualDragSnapshot {
    pub viewport_rect: Option<[f32; 4]>,
    pub list_rect: Option<[f32; 4]>,
    pub scroll_offset: f32,
    pub max_scroll: f32,
    pub dragged_rect: Option<[f32; 4]>,
}

/// Per-list live measurement state for [`SortableList::virtual_rows`](super::super::SortableList::virtual_rows).
///
/// Tracks only mounted rows in a `BTreeMap<usize, VirtualRowEntry>` so view builds and pointer
/// moves never allocate `O(count)` buffers, while cooperating with scroll-only `Remount` commits
/// and `memo`/`region` row reuse.
pub(crate) struct VirtualMeasure {
    count: Cell<usize>,
    estimated_row_height: Cell<f32>,
    gap: Cell<f32>,
    view_gen: Cell<u64>,
    cleared_for_gen: Cell<bool>,
    body_rect: Live<[f32; 4]>,
    visible_range: RefCell<Option<Range<usize>>>,
    rows: RefCell<BTreeMap<usize, VirtualRowEntry>>,
    seed_rects: RefCell<HashMap<String, [f32; 4]>>,
    /// Sorted ascending original indices of `dragged_ids` captured on `Phase::Down` for O(log K)
    /// multi-item target resolution on `Phase::Move`.
    drag_indices: RefCell<Vec<usize>>,
    /// Cached `(item_id, content, is_custom)` of the actively pressed/dragged row so `Ghost` and
    /// offscreen `Lift` floating copies stay rendered after the original row scrolls out of the
    /// mounted window.
    drag_content: RefCell<Option<(String, El, bool)>>,
    /// Focus target `(item_id, handle_key)` captured when lifting a `SortableItem::with_handle`
    /// row via keyboard so commit or cancel restores focus to that row's handle instead of the
    /// outer slot. Stored per-list on `VirtualMeasure` rather than via TLS `runtime_slot` inside
    /// event handlers.
    lifted_focus_key: RefCell<Option<(String, String)>>,
    /// Commit generation ceiling during which omitted-container offscreen scroll transitions
    /// suppress transient focus-rescue cancellation while `focus_when_shown` mounts the target row.
    suppress_blur_cancel_until: Cell<u64>,
}

impl Default for VirtualMeasure {
    fn default() -> Self {
        Self::new()
    }
}

impl VirtualMeasure {
    pub(crate) fn new() -> Self {
        Self {
            count: Cell::new(0),
            estimated_row_height: Cell::new(DEFAULT_ESTIMATED_ROW_HEIGHT),
            gap: Cell::new(4.0),
            view_gen: Cell::new(0),
            cleared_for_gen: Cell::new(false),
            body_rect: Live::new([0.0; 4]),
            visible_range: RefCell::new(None),
            rows: RefCell::new(BTreeMap::new()),
            seed_rects: RefCell::new(HashMap::new()),
            drag_indices: RefCell::new(Vec::new()),
            drag_content: RefCell::new(None),
            lifted_focus_key: RefCell::new(None),
            suppress_blur_cancel_until: Cell::new(0),
        }
    }

    pub(crate) fn set_suppress_blur_cancel_until(&self, commit_gen: u64) {
        self.suppress_blur_cancel_until.set(commit_gen);
    }

    pub(crate) fn suppress_blur_cancel_until(&self) -> u64 {
        self.suppress_blur_cancel_until.get()
    }

    pub(crate) fn clear_suppress_blur_cancel(&self) {
        self.suppress_blur_cancel_until.set(0);
    }

    pub(crate) fn body_rect(&self) -> &Live<[f32; 4]> {
        &self.body_rect
    }

    pub(crate) fn count(&self) -> usize {
        self.count.get()
    }

    /// Starts a new view build without eagerly dropping existing entries (in case an outer `memo`
    /// or `region` reuses the mounted window via `keeps_mounted`). The first `register_row` call
    /// for the returned generation snapshots previous rects for seeding and clears stale entries.
    pub(crate) fn begin_view_build(
        &self,
        count: usize,
        estimated_row_height: f32,
        gap: f32,
        is_held: bool,
    ) -> u64 {
        let est = if estimated_row_height.is_finite() {
            estimated_row_height.max(1.0)
        } else {
            DEFAULT_ESTIMATED_ROW_HEIGHT
        };
        self.count.set(count);
        self.estimated_row_height.set(est);
        self.gap.set(if gap.is_finite() { gap.max(0.0) } else { 0.0 });
        let next_gen = self.view_gen.get().wrapping_add(1);
        self.view_gen.set(next_gen);
        self.cleared_for_gen.set(false);
        {
            let mut rows = self.rows.borrow_mut();
            rows.retain(|&idx, _| idx < count);
        }
        {
            let mut visible = self.visible_range.borrow_mut();
            if let Some(range) = visible.as_mut() {
                range.start = range.start.min(count);
                range.end = range.end.min(count);
            }
        }
        if !is_held {
            self.drag_content.borrow_mut().take();
            self.drag_indices.borrow_mut().clear();
        }
        next_gen
    }

    /// Registers a lazily built row and returns `(rect, newly_mounted)`, seeding `rect` with its
    /// last known rect so hit-testing remains valid before the next paint completes.
    pub(crate) fn register_row(
        &self,
        build_gen: u64,
        index: usize,
        id: String,
        allow_drop_onto: bool,
        selected: bool,
        item_draggable: bool,
    ) -> (Live<[f32; 4]>, bool) {
        let mut rows = self.rows.borrow_mut();
        if build_gen == self.view_gen.get() && !self.cleared_for_gen.get() {
            let mut seeds = self.seed_rects.borrow_mut();
            seeds.clear();
            for entry in rows.values() {
                let r = entry.rect.get();
                if rect_has_height(r) {
                    seeds.insert(entry.id.clone(), r);
                }
            }
            rows.clear();
            self.cleared_for_gen.set(true);
        }

        let prev_same_slot = rows
            .get(&index)
            .filter(|old| old.id == id)
            .map(|old| old.rect.get())
            .filter(|&r| rect_has_height(r));
        let prev_seeded = self.seed_rects.borrow().get(&id).copied().filter(|&r| rect_has_height(r));
        let newly_mounted = prev_same_slot.is_none() && prev_seeded.is_none();
        let seeded = prev_same_slot.or(prev_seeded).unwrap_or([0.0; 4]);
        let rect = Live::new(seeded);
        rows.insert(
            index,
            VirtualRowEntry { id, rect: rect.clone(), allow_drop_onto, selected, item_draggable },
        );
        (rect, newly_mounted)
    }

    /// Updates the currently visible index range reported by `El::on_visible_rows`, pruning entries
    /// far outside the viewport once the cache exceeds [`PRUNE_MIN_ROWS`].
    pub(crate) fn set_visible_range(&self, range: Range<usize>) {
        let limit = range.len().saturating_mul(10).max(PRUNE_MIN_ROWS);
        let lo = range.start.saturating_sub(PRUNE_MARGIN);
        let hi = range.end.saturating_add(PRUNE_MARGIN);
        *self.visible_range.borrow_mut() = Some(range);
        let mut rows = self.rows.borrow_mut();
        if rows.len() > limit {
            rows.retain(|&idx, _| idx >= lo && idx < hi);
        }
    }

    /// The last non-empty visible range `El::on_visible_rows` reported, copied out so no
    /// `RefCell` borrow spans the caller's branch.
    fn reported_visible_range(&self) -> Option<Range<usize>> {
        self.visible_range.borrow().clone().filter(|range| !range.is_empty())
    }

    /// Returns whether `index` is currently inside the visible scroll viewport (or mounted when no
    /// visible range has been reported yet).
    pub(crate) fn is_row_visible(&self, index: usize) -> bool {
        if let Some(range) = self.reported_visible_range() {
            return range.contains(&index);
        }
        self.rows.borrow().contains_key(&index)
    }

    /// Computes a single PageUp/PageDown step size in rows from the visible range or viewport height.
    pub(crate) fn page_step(&self, viewport_h: Option<f32>) -> usize {
        if let Some(range) = self.reported_visible_range() {
            return range.len().max(1);
        }
        if let Some(vh) = viewport_h
            && vh.is_finite()
            && vh > 0.0
        {
            let pitch = (self.estimated_row_height.get() + self.gap.get()).max(1.0);
            return (vh / pitch).floor().max(1.0) as usize;
        }
        FALLBACK_PAGE_STEP
    }

    /// Reads the latest measured `[x, y, w, h]` rect for `item_id` (preferring `index`).
    pub(crate) fn item_rect(&self, index: usize, item_id: &str) -> Option<[f32; 4]> {
        let rows = self.rows.borrow();
        if let Some(entry) = rows.get(&index)
            && entry.id == item_id
        {
            let r = entry.rect.get();
            if rect_has_height(r) {
                return Some(r);
            }
        }
        rows.values().find_map(|entry| {
            if entry.id == item_id {
                let r = entry.rect.get();
                if rect_has_height(r) {
                    return Some(r);
                }
            }
            None
        })
    }

    /// Returns `false` only when `index` is currently mounted with matching `id` and its
    /// [`SortableItem::draggable`](super::super::SortableItem::draggable) flag was set to `false`.
    pub(crate) fn is_mounted_item_draggable(&self, index: usize, id: &str) -> bool {
        self.rows
            .borrow()
            .get(&index)
            .filter(|entry| entry.id == id)
            .is_none_or(|entry| entry.item_draggable)
    }

    /// Collects deduplicated `(index, id)` pairs of mounted rows marked `selected` and draggable
    /// in index order (fallback when no `.virtual_selected` predicate was supplied).
    pub(crate) fn selected_mounted_where(
        &self,
        is_draggable: impl Fn(usize) -> bool,
    ) -> (Vec<usize>, Vec<String>) {
        let rows = self.rows.borrow();
        let mut indices = Vec::new();
        let mut id_refs: Vec<&str> = Vec::new();
        let mut seen: Option<std::collections::HashSet<&str>> = None;
        for (&idx, entry) in rows.iter() {
            if !entry.selected || !entry.item_draggable || !is_draggable(idx) {
                continue;
            }
            let id = entry.id.as_str();
            let unique = if let Some(set) = &mut seen {
                set.insert(id)
            } else if id_refs.contains(&id) {
                false
            } else {
                if id_refs.len() >= 15 {
                    let mut set: std::collections::HashSet<&str> = id_refs.iter().copied().collect();
                    set.insert(id);
                    seen = Some(set);
                }
                true
            };
            if unique {
                indices.push(idx);
                id_refs.push(id);
            }
        }
        let ids = id_refs.into_iter().map(str::to_owned).collect();
        (indices, ids)
    }

    pub(crate) fn set_drag_indices(&self, indices: Vec<usize>) {
        *self.drag_indices.borrow_mut() = indices;
    }

    pub(crate) fn clear_drag_indices(&self) {
        self.drag_indices.borrow_mut().clear();
    }

    pub(crate) fn cache_drag_content(&self, item_id: &str, content: El, is_custom: bool) {
        *self.drag_content.borrow_mut() = Some((item_id.to_owned(), content, is_custom));
    }

    pub(crate) fn has_cached_drag_content(&self, item_id: &str) -> bool {
        self.drag_content.borrow().as_ref().is_some_and(|(id, _, _)| id == item_id)
    }

    pub(crate) fn cached_drag_content(&self, item_id: &str) -> Option<(El, bool)> {
        self.drag_content
            .borrow()
            .as_ref()
            .filter(|(id, _, _)| id == item_id)
            .map(|(_, el, is_custom)| (el.clone(), *is_custom))
    }

    pub(crate) fn clear_drag_content(&self) {
        self.drag_content.borrow_mut().take();
    }

    pub(crate) fn set_lifted_focus_key(&self, item_id: &str, focus_key: Option<&str>) {
        *self.lifted_focus_key.borrow_mut() =
            focus_key.map(|fk| (item_id.to_owned(), fk.to_owned()));
    }

    pub(crate) fn take_lifted_focus_key(&self, item_id: &str) -> Option<String> {
        let mut slot = self.lifted_focus_key.borrow_mut();
        if slot.as_ref().is_some_and(|(id, _)| id == item_id) {
            slot.take().map(|(_, fk)| fk)
        } else {
            None
        }
    }

    pub(crate) fn clear_lifted_focus_key(&self) {
        self.lifted_focus_key.borrow_mut().take();
    }

    /// Resolves drop-onto or gap target from only the currently visible (or measured mounted) rows.
    ///
    /// Never jumps to gap `0` when leading rows `0..first_visible` are unmounted: a pointer above
    /// the first visible row's midpoint lands at `first_visible`.
    pub(crate) fn resolve_drag_target(
        &self,
        from_index: usize,
        primary_id: &str,
        dragged_ids: &[String],
        viewport_rect: Option<[f32; 4]>,
        pointer_y: f32,
        check_drop_onto: bool,
        hit_policy: SortableHitPolicy,
    ) -> ResolvedDragTarget {
        let count = self.count.get();
        if count == 0 || !pointer_y.is_finite() {
            return ResolvedDragTarget::Gap { target: None, noop: true };
        }
        let rows = self.rows.borrow();
        let vis = self.visible_range.borrow().clone();

        let use_visible = vis.as_ref().is_some_and(|range| {
            rows.range(range.start.min(count)..range.end.min(count))
                .any(|(_, e)| rect_has_height(e.rect.get()))
        });

        let range = if use_visible {
            let r = vis.expect("checked Some");
            r.start.min(count)..r.end.min(count)
        } else {
            0..count
        };

        let in_viewport = viewport_rect
            .filter(|&vr| rect_has_height(vr))
            .is_none_or(|vr| rect_contains_y(vr, pointer_y));

        let drag_set = (check_drop_onto && in_viewport).then(|| DragIdSet::new(dragged_ids));

        if let Some(ref drag_set) = drag_set {
            for (_, entry) in rows.range(range.clone()) {
                if !entry.allow_drop_onto {
                    continue;
                }
                let r = entry.rect.get();
                if !rect_has_height(r) {
                    continue;
                }
                let mid_start = r[1] + r[3] * DROP_ONTO_EDGE_FRACTION;
                let mid_end = r[1] + r[3] * (1.0 - DROP_ONTO_EDGE_FRACTION);
                if pointer_y >= mid_start && pointer_y < mid_end {
                    if entry.id == primary_id || drag_set.contains(&entry.id) {
                        break;
                    }
                    return ResolvedDragTarget::OntoItem {
                        target_id: entry.id.clone(),
                        target_group: None,
                    };
                }
            }
        }

        let mut first_measured = false;
        let mut gap = 0usize;
        for (&idx, entry) in rows.range(range) {
            let r = entry.rect.get();
            if !rect_has_height(r) {
                continue;
            }
            if !first_measured {
                first_measured = true;
                gap = idx;
            }
            let approach = match idx.cmp(&from_index) {
                std::cmp::Ordering::Greater => HitApproach::FromAbove,
                std::cmp::Ordering::Less => HitApproach::FromBelow,
                std::cmp::Ordering::Equal => HitApproach::Midpoint,
            };
            // Preserve the full 25% (before) / 50% (drop-onto) / 25% (after) split on drop-onto
            // rows rather than letting `EdgeBand` flip either outer quarter across the item.
            let item_policy = if entry.allow_drop_onto
                && drag_set
                    .as_ref()
                    .is_some_and(|set| entry.id != primary_id && !set.contains(&entry.id))
            {
                SortableHitPolicy::Midpoint
            } else {
                hit_policy
            };
            if pointer_past_item_threshold(r[1], r[3], pointer_y, item_policy, approach) {
                gap = idx + 1;
            }
        }

        let gap = gap.min(count);
        if dragged_ids.len() <= 1 {
            let index = gap_to_destination_index(None, from_index, None, gap, count);
            let noop = index == from_index;
            return ResolvedDragTarget::Gap {
                target: Some(SortableTarget { group: None, index, gap, on_header: false }),
                noop,
            };
        }

        let indices = self.drag_indices.borrow();
        let (index, noop) = multi_move_from_indices(&indices, gap, count);
        ResolvedDragTarget::Gap {
            target: Some(SortableTarget { group: None, index, gap, on_header: false }),
            noop,
        }
    }
}

/// Computes `(post_removal_to_index, is_noop)` for a multi-item drag from sorted, strictly
/// ascending unique source `indices` in O(log K) time with zero allocations.
pub(crate) fn multi_move_from_indices(indices: &[usize], gap: usize, count: usize) -> (usize, bool) {
    let clamped = gap.min(count);
    let removed_before = indices.partition_point(|&idx| idx < clamped);
    let to_index = clamped.saturating_sub(removed_before);
    let k = indices.len();
    let noop = k == 0
        || (indices[0] == to_index
            && to_index.checked_add(k - 1).is_some_and(|end| indices[k - 1] == end));
    (to_index, noop)
}

/// Recomputes exact `(post_removal_to_index, is_noop)` on `Phase::Up` against the live state `s`
/// using `id_fn` so even mid-drag insertions or removals outside the viewport commit accurately.
pub(crate) fn multi_move_from_ids<S>(
    s: &S,
    count: usize,
    gap: usize,
    dragged_ids: &[String],
    id_fn: &dyn for<'a> Fn(&'a S, usize) -> Cow<'a, str>,
) -> (usize, bool) {
    if dragged_ids.is_empty() {
        return (gap.min(count), true);
    }
    let clamped = gap.min(count);
    let set = DragIdSet::new(dragged_ids);
    let mut removed_before = 0usize;
    let mut total_matches = 0usize;
    for i in 0..count {
        let id = id_fn(s, i);
        if set.contains(&id) {
            total_matches += 1;
            if i < clamped {
                removed_before += 1;
            }
        }
    }
    let to_index = clamped.saturating_sub(removed_before);
    let end = to_index.checked_add(dragged_ids.len());
    let matches_slice = end.is_some_and(|e| {
        e <= count
            && dragged_ids
                .iter()
                .enumerate()
                .all(|(k, wanted)| id_fn(s, to_index + k) == wanted.as_str())
    });
    let noop = matches_slice && total_matches == dragged_ids.len();
    (to_index, noop)
}
