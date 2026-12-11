//! Live rect, scroll-offset, and floating ghost offset registry for
//! [`SortableList`](super::SortableList).
//!
//! Uses [`El::drawn_rect_into`], [`El::chain_scroll_offset`], and [`El::live_offset`] so measured
//! item/header/body rects, viewport scroll position, and the floating drag ghost stay current on
//! every frame with zero extra view rebuilds.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use rune::{El, Live, ScrollPos};

use super::layout::{SortableGroupLayout, SortableItemLayout, SortableLayout};
use super::virtual_rows::VirtualMeasure;

/// Initial threshold for sweeping unreferenced list entries across views. Once reached, only dead
/// entries (`Rc::strong_count == 1`) are pruned and the next threshold grows with the surviving
/// live count so live sortable lists are never evicted.
const KEPT: usize = 64;

pub(crate) struct MeasuredItem {
    pub id: String,
    pub label: String,
    pub rect: Live<[f32; 4]>,
    pub allow_drop_onto: bool,
}

#[derive(Default)]
struct SnapshotCache {
    layout: SortableLayout,
    /// Per-group, per-item effective `allow_drop_onto` flags aligned with `layout.groups`.
    drop_onto: Vec<Vec<bool>>,
}

pub(crate) struct MeasuredGroup {
    pub id: Option<String>,
    pub label: String,
    pub collapsed: bool,
    pub header_rect: Option<Live<[f32; 4]>>,
    pub body_rect: Live<[f32; 4]>,
    pub items: Vec<MeasuredItem>,
}

/// Shared live measurement handles for one [`SortableList`](super::SortableList).
pub(crate) struct SortableMeasure {
    viewport_rect: Live<[f32; 4]>,
    host_rect: Live<[f32; 4]>,
    ghost_offset: Live<[f32; 2]>,
    ghost_window_pos: Cell<Option<[f32; 2]>>,
    scroll_pos: Cell<ScrollPos>,
    painted_scroll: Cell<[f32; 2]>,
    pointer_dragging: Cell<bool>,
    scroll_resync_pending: Cell<bool>,
    last_list_drawn_rect: Cell<Option<[f32; 4]>>,
    has_viewport: Cell<bool>,
    host_is_scrolled: Cell<bool>,
    groups: RefCell<Vec<MeasuredGroup>>,
    /// Plain-data mirror of `groups` and per-item drop-onto flags kept between pointer events.
    /// Its `id`/`label` strings and `Vec` capacities are built once per view build, then only the
    /// rects are refreshed in place on each frame or pointer move.
    cache: RefCell<SnapshotCache>,
    virtual_state: VirtualMeasure,
}

struct MeasureMap {
    entries: HashMap<String, Rc<SortableMeasure>>,
    next_prune_at: usize,
}

impl Default for MeasureMap {
    fn default() -> Self {
        Self { entries: HashMap::new(), next_prune_at: KEPT }
    }
}

#[cfg(test)]
impl MeasureMap {
    fn clear(&mut self) {
        self.entries.clear();
        self.next_prune_at = KEPT;
    }
}

fn measure_map() -> Rc<RefCell<MeasureMap>> {
    rune::runtime_slot(MeasureMap::default, None)
}

/// Returns the live measurement handle for the sortable list keyed `list_key` in the current
/// runtime.
pub(crate) fn for_list(list_key: &str) -> Rc<SortableMeasure> {
    let slot = measure_map();
    let mut guard = slot.borrow_mut();
    let map = &mut *guard;
    if let Some(existing) = map.entries.get(list_key) {
        return Rc::clone(existing);
    }
    if map.entries.len() >= map.next_prune_at {
        map.entries.retain(|_, measure| Rc::strong_count(measure) > 1);
        map.next_prune_at = map.entries.len().saturating_mul(2).max(KEPT);
        if map.entries.capacity() > map.next_prune_at.saturating_mul(2) {
            map.entries.shrink_to(map.next_prune_at);
        }
    }
    let measure = Rc::new(SortableMeasure {
        viewport_rect: Live::new([0.0; 4]),
        host_rect: Live::new([0.0; 4]),
        ghost_offset: Live::new([0.0; 2]),
        ghost_window_pos: Cell::new(None),
        scroll_pos: Cell::new(ScrollPos::default()),
        painted_scroll: Cell::new([0.0; 2]),
        pointer_dragging: Cell::new(false),
        scroll_resync_pending: Cell::new(false),
        last_list_drawn_rect: Cell::new(None),
        has_viewport: Cell::new(false),
        host_is_scrolled: Cell::new(false),
        groups: RefCell::new(Vec::new()),
        cache: RefCell::new(SnapshotCache::default()),
        virtual_state: VirtualMeasure::new(),
    });
    map.entries.insert(list_key.to_owned(), Rc::clone(&measure));
    measure
}

/// Wires an external scroll viewport `scroll` so a [`SortableList`](super::SortableList) with key
/// `list_key` can read its drawn rect and scroll offset for edge auto-scroll.
///
/// Pair this with [`SortableList::scroll_viewport_key`](super::SortableList::scroll_viewport_key)
/// when the list lives inside an app-owned scroll container instead of using
/// [`SortableList::scrollable`](super::SortableList::scrollable).
pub fn watch_scroll_viewport(scroll: El, list_key: &str) -> El {
    let m = for_list(list_key);
    watch_scroll_inner(scroll, &m)
}

pub(crate) fn watch_scroll_inner(scroll: El, m: &Rc<SortableMeasure>) -> El {
    m.has_viewport.set(true);
    let rect = m.viewport_rect.clone();
    let shared = m.clone();
    scroll.drawn_rect_into(&rect).chain_scroll_offset(move |at| {
        shared.on_scroll_offset(at);
    })
}

impl SortableMeasure {
    /// Live drawn rect handle for the ghost's containing element.
    pub(crate) fn host_rect(&self) -> &Live<[f32; 4]> {
        &self.host_rect
    }

    /// Live parent-space `[x, y]` offset handle bound to the floating drag ghost.
    pub(crate) fn ghost_offset(&self) -> &Live<[f32; 2]> {
        &self.ghost_offset
    }

    /// Records whether the ghost's parent element moves with the enclosing scroll container
    /// (`true` when using an external [`watch_scroll_viewport`], `false` for built-in scrollable
    /// lists where the ghost sits outside the scroll clip).
    pub(crate) fn set_host_is_scrolled(&self, scrolled: bool) {
        self.host_is_scrolled.set(scrolled);
    }

    /// Handles a scroll offset update from [`watch_scroll_inner`], marking any active pointer drag
    /// for target resync and shifting [`Self::ghost_offset`] in the same frame when the ghost lives
    /// inside a scrolled external host.
    ///
    /// When no pointer drag is active, only the cached scroll position is updated so idle scrolling
    /// skips movement checks and leaves `scroll_resync_pending` untouched.
    fn on_scroll_offset(&self, at: ScrollPos) {
        if !self.pointer_dragging.get() {
            self.scroll_pos.set(at);
            self.painted_scroll.set(at.offset);
            return;
        }
        let prev_painted = self.painted_scroll.get();
        let scroll_moved = (at.offset[0] - prev_painted[0]).abs() > 1e-4
            || (at.offset[1] - prev_painted[1]).abs() > 1e-4;
        self.scroll_pos.set(at);
        self.painted_scroll.set(at.offset);
        if scroll_moved {
            self.scroll_resync_pending.set(true);
            if self.host_is_scrolled.get()
                && let Some([gx, gy]) = self.ghost_window_pos.get()
            {
                let host = self.host_rect.get();
                let adj_x = at.offset[0] - prev_painted[0];
                let adj_y = at.offset[1] - prev_painted[1];
                self.ghost_offset.set([gx - host[0] + adj_x, gy - host[1] + adj_y]);
            }
        }
    }

    /// Updates whether a pointer drag is currently active on this list, clearing scroll-resync
    /// tracking whenever no pointer drag is in flight.
    pub(crate) fn set_pointer_dragging(&self, active: bool) {
        if active {
            self.pointer_dragging.set(true);
        } else {
            self.reset_scroll_resync();
        }
    }

    /// Records the latest drawn rect of the list container during an active pointer drag and
    /// returns `true` if its origin moved since the previous observation.
    pub(crate) fn note_list_drawn_rect(&self, rect: [f32; 4]) -> bool {
        let prev = self.last_list_drawn_rect.replace(Some(rect));
        prev.is_some_and(|old| (old[0] - rect[0]).abs() > 1e-3 || (old[1] - rect[1]).abs() > 1e-3)
    }

    /// Marks the active drag as needing a target resync once the current frame's painted rects land.
    pub(crate) fn mark_scroll_resync_pending(&self) {
        if self.pointer_dragging.get() {
            self.scroll_resync_pending.set(true);
        }
    }

    /// Consumes the pending scroll-resync flag, returning `true` if a scroll or virtual remount
    /// occurred since the last resync.
    pub(crate) fn take_scroll_resync_pending(&self) -> bool {
        self.scroll_resync_pending.replace(false)
    }

    /// Clears scroll-resync tracking and cached ghost window coordinates when no pointer drag is
    /// active so idle scrolling incurs zero wakes or extra work.
    pub(crate) fn reset_scroll_resync(&self) {
        self.pointer_dragging.set(false);
        self.scroll_resync_pending.set(false);
        self.last_list_drawn_rect.set(None);
        self.ghost_window_pos.set(None);
    }

    #[cfg(test)]
    pub(crate) fn scroll_resync_pending(&self) -> bool {
        self.scroll_resync_pending.get()
    }

    #[cfg(test)]
    pub(crate) fn is_pointer_dragging(&self) -> bool {
        self.pointer_dragging.get()
    }

    /// Updates [`Self::ghost_offset`] from a window-space `[x, y]` top-left position, keeping
    /// the floating ghost glued to the pointer even during same-frame auto-scroll steps.
    pub(crate) fn update_ghost_offset(&self, ghost_window_pos: Option<[f32; 2]>) {
        let Some([gx, gy]) = ghost_window_pos else {
            self.ghost_window_pos.set(None);
            return;
        };
        if !gx.is_finite() || !gy.is_finite() {
            self.ghost_window_pos.set(None);
            return;
        }
        self.ghost_window_pos.set(Some([gx, gy]));
        let host = self.host_rect.get();
        let (adj_x, adj_y) = if self.host_is_scrolled.get() {
            let cur = self.scroll_pos.get().offset;
            let painted = self.painted_scroll.get();
            (cur[0] - painted[0], cur[1] - painted[1])
        } else {
            (0.0, 0.0)
        };
        self.ghost_offset.set([gx - host[0] + adj_x, gy - host[1] + adj_y]);
    }

    /// Replaces the tracked group/item handles for the current view build, seeding each new
    /// `Live<[f32; 4]>` with the previous rect for that key so already-measured rects stay valid
    /// immediately before the next paint completes.
    ///
    /// The plain-data mirror is rebuilt in place, so only a view build pays for the `id`/`label`
    /// strings; pointer moves never reallocate it.
    pub(crate) fn sync_groups(&self, next: Vec<MeasuredGroup>) {
        let mut cache = self.cache.borrow_mut();

        // A rebuild can arrive before any input handler ran `with_snapshot`, so refresh the
        // mirror from the live handles first: seeding from a stale mirror would reset every rect
        // to zero or restore pre-scroll rects after a paint.
        self.refresh_rects(&mut cache.layout);

        // Unchanged order (every 120 Hz `Lift` drag frame) resolves positionally, O(1) per item
        // with no allocation; a lookup built on the first positional miss keeps reorders and
        // insertions O(N) rather than O(N²).
        {
            let mut item_rects: Option<HashMap<&str, [f32; 4]>> = None;
            for (g_idx, g) in next.iter().enumerate() {
                let positional = cache.layout.groups.get(g_idx).filter(|old| old.id == g.id);
                let old =
                    positional.or_else(|| cache.layout.groups.iter().find(|old| old.id == g.id));
                if let Some(old) = old {
                    if let (Some(hr), Some(r)) = (&g.header_rect, old.header_rect) {
                        hr.set(r);
                    }
                    if let Some(r) = old.body_rect {
                        g.body_rect.set(r);
                    }
                }
                for (i_idx, it) in g.items.iter().enumerate() {
                    // An item that moved groups still keeps its measured rect: the same slot
                    // first, then any item with that id in the previous layout.
                    let rect = positional
                        .and_then(|old| old.items.get(i_idx))
                        .filter(|cand| cand.id == it.id)
                        .map(|cand| cand.rect)
                        .or_else(|| {
                            item_rects
                                .get_or_insert_with(|| {
                                    cache
                                        .layout
                                        .groups
                                        .iter()
                                        .flat_map(|group| group.items.iter())
                                        .map(|item| (item.id.as_str(), item.rect))
                                        .collect()
                                })
                                .get(it.id.as_str())
                                .copied()
                        });
                    if let Some(rect) = rect {
                        it.rect.set(rect);
                    }
                }
            }
        }

        let SnapshotCache { layout, drop_onto } = &mut *cache;
        rebuild_layout(&mut layout.groups, drop_onto, &next);
        *self.groups.borrow_mut() = next;
    }

    /// Copies the live handles' current rects into the plain-data mirror, in place.
    fn refresh_rects(&self, layout: &mut SortableLayout) {
        let groups = self.groups.borrow();
        for (group, measured) in layout.groups.iter_mut().zip(groups.iter()) {
            group.header_rect = measured.header_rect.as_ref().map(Live::get);
            group.body_rect = Some(measured.body_rect.get());
            for (item, measured_item) in group.items.iter_mut().zip(measured.items.iter()) {
                item.rect = measured_item.rect.get();
            }
        }
    }

    /// Refreshes the cached plain-data layout from the live rect handles and lends it to `f`
    /// without cloning any `id`/`label` strings or reallocating its vectors.
    pub(crate) fn with_snapshot<R>(&self, f: impl FnOnce(&SortableLayout) -> R) -> R {
        self.with_drag_snapshot(|layout, _| f(layout))
    }

    /// Like [`Self::with_snapshot`], also lending the per-group, per-item `allow_drop_onto` mask
    /// from the latest view build.
    pub(crate) fn with_drag_snapshot<R>(
        &self,
        f: impl FnOnce(&SortableLayout, &[Vec<bool>]) -> R,
    ) -> R {
        let mut cache = self.cache.borrow_mut();
        self.refresh_rects(&mut cache.layout);

        let pos = self.scroll_pos.get();
        let vr = self.viewport_rect.get();
        cache.layout.viewport_rect = (self.has_viewport.get() && vr[3] > 0.0).then_some(vr);
        cache.layout.scroll_offset = pos.offset[1];
        cache.layout.max_scroll = pos.max[1];
        f(&cache.layout, &cache.drop_onto)
    }

    /// Updates the cached vertical scroll offset immediately after an auto-scroll step, before
    /// the next paint's `on_scroll_offset` arrives.
    pub(crate) fn set_scroll_y(&self, y: f32) {
        let mut pos = self.scroll_pos.get();
        pos.offset[1] = y;
        self.scroll_pos.set(pos);
    }

    /// Updates the cached horizontal scroll offset immediately after an auto-scroll step, before
    /// the next paint's `on_scroll_offset` arrives.
    pub(crate) fn set_scroll_x(&self, x: f32) {
        let mut pos = self.scroll_pos.get();
        pos.offset[0] = x;
        self.scroll_pos.set(pos);
    }

    /// Current horizontal `(scroll_offset, max_scroll)` for an enclosing `scroll_x` / `scroll_xy`
    /// container.
    pub(crate) fn scroll_x_bounds(&self) -> (f32, f32) {
        let pos = self.scroll_pos.get();
        (pos.offset[0], pos.max[0])
    }

    /// Per-list bounded measurement state used when rendering via [`SortableList::virtual_rows`].
    pub(crate) fn virtual_measure(&self) -> &VirtualMeasure {
        &self.virtual_state
    }

    /// Reads `(viewport_rect, scroll_offset_y, max_scroll_y)` without touching group snapshots.
    pub(crate) fn viewport_snapshot(&self) -> (Option<[f32; 4]>, f32, f32) {
        let pos = self.scroll_pos.get();
        let vr = self.viewport_rect.get();
        let viewport = (self.has_viewport.get() && vr[3] > 0.0).then_some(vr);
        (viewport, pos.offset[1], pos.max[1])
    }

    /// Reads a plain-data [`SortableLayout`] snapshot, cloning the cached layout.
    #[allow(dead_code)]
    pub(crate) fn snapshot(&self) -> SortableLayout {
        self.with_snapshot(|layout| layout.clone())
    }
}

fn rebuild_layout(
    out: &mut Vec<SortableGroupLayout>,
    drop_onto: &mut Vec<Vec<bool>>,
    next: &[MeasuredGroup],
) {
    for (idx, measured) in next.iter().enumerate() {
        if idx >= drop_onto.len() {
            drop_onto.push(measured.items.iter().map(|it| it.allow_drop_onto).collect());
        } else {
            let flags = &mut drop_onto[idx];
            flags.clear();
            flags.extend(measured.items.iter().map(|it| it.allow_drop_onto));
        }
        if idx >= out.len() {
            out.push(SortableGroupLayout {
                id: measured.id.clone(),
                label: measured.label.clone(),
                header_rect: measured.header_rect.as_ref().map(Live::get),
                body_rect: Some(measured.body_rect.get()),
                collapsed: measured.collapsed,
                items: measured
                    .items
                    .iter()
                    .map(|it| SortableItemLayout {
                        id: it.id.clone(),
                        label: it.label.clone(),
                        rect: it.rect.get(),
                    })
                    .collect(),
            });
            continue;
        }
        let slot = &mut out[idx];
        slot.id.clone_from(&measured.id);
        slot.label.clone_from(&measured.label);
        slot.header_rect = measured.header_rect.as_ref().map(Live::get);
        slot.body_rect = Some(measured.body_rect.get());
        slot.collapsed = measured.collapsed;
        for (item_idx, it) in measured.items.iter().enumerate() {
            if item_idx >= slot.items.len() {
                slot.items.push(SortableItemLayout {
                    id: it.id.clone(),
                    label: it.label.clone(),
                    rect: it.rect.get(),
                });
                continue;
            }
            let item_slot = &mut slot.items[item_idx];
            item_slot.id.clone_from(&it.id);
            item_slot.label.clone_from(&it.label);
            item_slot.rect = it.rect.get();
        }
        slot.items.truncate(measured.items.len());
    }
    out.truncate(next.len());
    drop_onto.truncate(next.len());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measures_prunes_only_dead_handles_and_preserves_live_entries_past_cap() {
        let map = measure_map();
        map.borrow_mut().clear();

        // Stale unreferenced entries are swept at the threshold while live handles survive.
        let live = for_list("live-list");
        for i in 0..KEPT {
            let stale = for_list(&format!("stale-{i}"));
            drop(stale);
        }
        assert!(
            Rc::ptr_eq(&for_list("live-list"), &live),
            "live watched SortableMeasure handle must survive stale eviction"
        );
        assert!(
            map.borrow().entries.len() < KEPT,
            "stale unreferenced entries should be pruned"
        );

        // When more than KEPT live handles are held simultaneously, none are evicted (so a
        // rebuild during a keyboard lift never loses lifted_focus_key on a live list).
        map.borrow_mut().clear();
        let held: Vec<Rc<SortableMeasure>> =
            (0..KEPT).map(|i| for_list(&format!("held-{i}"))).collect();
        held[0].virtual_measure().set_lifted_focus_key("row-0", Some("handle-0"));

        let overflow = for_list("overflow-list");
        assert_eq!(map.borrow().entries.len(), KEPT + 1);
        assert!(Rc::ptr_eq(&for_list("overflow-list"), &overflow));
        for (i, handle) in held.iter().enumerate() {
            assert!(
                Rc::ptr_eq(&for_list(&format!("held-{i}")), handle),
                "live handle held-{i} must not be evicted past KEPT ({KEPT})"
            );
        }
        assert_eq!(
            for_list("held-0").virtual_measure().take_lifted_focus_key("row-0").as_deref(),
            Some("handle-0"),
            "lifted_focus_key on a live list must survive past KEPT live lists"
        );

        // Stale entries created above KEPT are still swept on the amortized threshold without
        // evicting any live handle.
        let prune_at = map.borrow().next_prune_at;
        let extra_stale = prune_at.saturating_sub(map.borrow().entries.len()) + 1;
        for i in 0..extra_stale {
            let stale = for_list(&format!("stale-over-cap-{i}"));
            drop(stale);
        }
        assert_eq!(
            map.borrow().entries.len(),
            KEPT + 2,
            "dead entries past KEPT should be pruned while all live handles remain"
        );
        assert!(Rc::ptr_eq(&for_list("held-0"), &held[0]));
        assert!(Rc::ptr_eq(&for_list("overflow-list"), &overflow));

        // Once all live handles drop, the next sweep reclaims them and resets the threshold.
        drop(held);
        drop(overflow);
        let prune_after_drop = map.borrow().next_prune_at;
        let trigger_sweep = prune_after_drop.saturating_sub(map.borrow().entries.len()) + 1;
        for i in 0..trigger_sweep {
            let stale = for_list(&format!("stale-reclaim-{i}"));
            drop(stale);
        }
        assert_eq!(map.borrow().entries.len(), 1);
        assert_eq!(map.borrow().next_prune_at, KEPT);
    }
}
