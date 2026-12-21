//! Live rect, scroll-offset, and floating ghost offset registry for
//! [`SortableList`](super::SortableList).
//!
//! Uses [`El::drawn_rect_into`], [`El::chain_scroll_offset`], and [`El::live_offset`] so measured
//! item/header/body rects, viewport scroll position, and the floating drag ghost stay current on
//! every frame with zero extra view rebuilds.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use rune::{El, LayoutHandler, Live, ScrollPos};

use super::confinement::ActionMask;
use super::ghost::{GhostAnchor, GhostOptions, PendingGhost, clamp_ghost_window_pos_with_grab};
use super::layout::{SortableGroupLayout, SortableItemLayout, SortableLayout};
use super::virtual_rows::VirtualMeasure;

#[inline]
fn rect_has_size(r: [f32; 4]) -> bool {
    r[0].is_finite() && r[1].is_finite() && r[2].is_finite() && r[3].is_finite() && r[2] > 0.0 && r[3] > 0.0
}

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

/// Flat CSR storage for per-group, per-item effective `allow_drop_onto` flags.
#[derive(Default)]
pub(crate) struct DropOntoCsr {
    flags: Vec<bool>,
    group_offs: Vec<usize>,
}

/// Borrowed CSR view over [`DropOntoCsr`] aligned with `SortableLayout::groups`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct DropOntoFlags<'a> {
    flags: &'a [bool],
    group_offs: &'a [usize],
}

impl DropOntoCsr {
    /// Packs nested per-group flag vectors into a flat CSR buffer (zero allocation if empty).
    pub(crate) fn from_nested(nested: &[Vec<bool>]) -> Self {
        let mut csr = Self::default();
        if !csr.begin(nested.len(), nested.iter().map(Vec::len).sum()) { return csr; }
        for group in nested {
            csr.flags.extend_from_slice(group);
            csr.group_offs.push(csr.flags.len());
        }
        csr
    }

    /// Rebuilds the CSR buffer from `groups`, reusing existing `Vec` capacity across rebuilds.
    fn rebuild(&mut self, groups: &[MeasuredGroup]) {
        if !self.begin(groups.len(), groups.iter().map(|g| g.items.len()).sum()) { return; }
        for group in groups {
            self.flags.extend(group.items.iter().map(|it| it.allow_drop_onto));
            self.group_offs.push(self.flags.len());
        }
    }

    fn begin(&mut self, group_count: usize, total_flags: usize) -> bool {
        self.flags.clear();
        self.group_offs.clear();
        if group_count == 0 { return false; }
        self.flags.reserve(total_flags);
        self.group_offs.reserve(group_count + 1);
        self.group_offs.push(0);
        true
    }

    #[inline]
    pub(crate) fn as_flags(&self) -> DropOntoFlags<'_> {
        DropOntoFlags { flags: &self.flags, group_offs: &self.group_offs }
    }
}

impl<'a> DropOntoFlags<'a> {
    pub(crate) const EMPTY: Self = Self { flags: &[], group_offs: &[] };

    #[inline]
    pub(crate) fn len(self) -> usize { self.group_offs.len().saturating_sub(1) }

    #[inline]
    pub(crate) fn is_empty(self) -> bool { self.len() == 0 }

    #[inline]
    pub(crate) fn group(self, g_idx: usize) -> &'a [bool] {
        let next = g_idx.checked_add(1).and_then(|i| self.group_offs.get(i));
        let (Some(&start), Some(&end)) = (self.group_offs.get(g_idx), next) else { return &[] };
        self.flags.get(start..end).unwrap_or(&[])
    }
}

#[derive(Default)]
struct SnapshotCache {
    layout: SortableLayout,
    /// Per-group, per-item effective `allow_drop_onto` flags aligned with `layout.groups`.
    drop_onto: DropOntoCsr,
    /// Per-group `SortableGroup::locked` flags aligned with `layout.groups`.
    group_locked: Vec<bool>,
}

pub(crate) struct MeasuredGroup {
    pub id: Option<String>,
    pub label: String,
    pub collapsed: bool,
    pub locked: bool,
    pub header_rect: Option<Live<[f32; 4]>>,
    pub body_rect: Live<[f32; 4]>,
    pub items: Vec<MeasuredItem>,
}

/// Shared live measurement handles for one [`SortableList`](super::SortableList).
pub(crate) struct SortableMeasure {
    viewport_rect: Live<[f32; 4]>,
    list_rect: Live<[f32; 4]>,
    host_rect: Live<[f32; 4]>,
    ghost_rect: Live<[f32; 4]>,
    ghost_offset: Live<[f32; 2]>,
    ghost_raw_pos: Cell<Option<[f32; 2]>>,
    ghost_drag_geom: Cell<Option<([f32; 2], [f32; 2])>>,
    ghost_locked_x: Cell<Option<f32>>,
    ghost_fallback_size: Cell<[f32; 2]>,
    ghost_last_clamped_size: Cell<[f32; 2]>,
    ghost_last_clamp_bounds: Cell<Option<[f32; 4]>>,
    ghost_options: Cell<GhostOptions>,
    ghost_is_custom: Cell<bool>,
    detached_ghost: RefCell<Option<PendingGhost>>,
    scroll_pos: Cell<ScrollPos>,
    painted_scroll: Cell<[f32; 2]>,
    pointer_dragging: Cell<bool>,
    scroll_resync_pending: Cell<bool>,
    last_list_drawn_rect: Cell<Option<[f32; 4]>>,
    has_viewport: Cell<bool>,
    has_external_host: Cell<bool>,
    builtin_host_attached: Cell<bool>,
    host_uses_list_rect: Cell<bool>,
    host_is_scrolled: Cell<bool>,
    cross_group: Cell<bool>,
    can_move_actions: RefCell<Option<ActionMask>>,
    can_move_built: RefCell<ActionMask>,
    can_move_rebuilt_from_sync: Cell<bool>,
    can_move_probe_gen: Cell<u64>,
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
        Self { entries: HashMap::default(), next_prune_at: KEPT }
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
        list_rect: Live::new([0.0; 4]),
        host_rect: Live::new([0.0; 4]),
        ghost_rect: Live::new([0.0; 4]),
        ghost_offset: Live::new([0.0; 2]),
        ghost_raw_pos: Cell::new(None),
        ghost_drag_geom: Cell::new(None),
        ghost_locked_x: Cell::new(None),
        ghost_fallback_size: Cell::new([0.0; 2]),
        ghost_last_clamped_size: Cell::new([0.0; 2]),
        ghost_last_clamp_bounds: Cell::new(None),
        ghost_options: Cell::new(GhostOptions::default()),
        ghost_is_custom: Cell::new(false),
        detached_ghost: RefCell::new(None),
        scroll_pos: Cell::new(ScrollPos::default()),
        painted_scroll: Cell::new([0.0; 2]),
        pointer_dragging: Cell::new(false),
        scroll_resync_pending: Cell::new(false),
        last_list_drawn_rect: Cell::new(None),
        has_viewport: Cell::new(false),
        has_external_host: Cell::new(false),
        builtin_host_attached: Cell::new(false),
        host_uses_list_rect: Cell::new(false),
        host_is_scrolled: Cell::new(false),
        cross_group: Cell::new(true),
        can_move_actions: RefCell::new(None),
        can_move_built: RefCell::new(ActionMask::default()),
        can_move_rebuilt_from_sync: Cell::new(false),
        can_move_probe_gen: Cell::new(0),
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

/// Wires an outer host container `host` so a detached drag ghost returned by
/// [`SortableList::build_with_ghost`](super::SortableList::build_with_ghost) or
/// [`SortableList::build_ghost`](super::SortableList::build_ghost) aligns accurately when `host`
/// is positioned away from the window origin `(0, 0)`.
///
/// Mount the detached ghost as a direct child of `host` (outside any scroll viewport clip). When
/// mounting the ghost at the window root (such as [`crate::root`]), calling `watch_ghost_host` is
/// optional because detached ghosts default to window origin `(0, 0)`.
pub fn watch_ghost_host(host: El, list_key: &str) -> El {
    let m = for_list(list_key);
    m.has_external_host.set(true);
    host.drawn_rect_into(m.host_rect())
}

pub(crate) fn watch_scroll_inner(scroll: El, m: &Rc<SortableMeasure>) -> El {
    m.has_viewport.set(true);
    let rect = m.viewport_rect.clone();
    let scroll_shared = m.clone();
    let layout_shared = m.clone();
    scroll
        .drawn_rect_into(&rect)
        .chain_scroll_offset(move |at| {
            scroll_shared.on_scroll_offset(at);
        })
        .chain_on_drawn_layout_handler(LayoutHandler::any(move |_, tx| {
            layout_shared.refresh_clamped_ghost_if_resized();
            tx.live_only();
        }))
}

impl SortableMeasure {
    /// Live drawn rect handle for the list container element itself.
    pub(crate) fn list_rect(&self) -> &Live<[f32; 4]> {
        &self.list_rect
    }

    /// Live drawn rect handle for the ghost's containing element (built-in host or external
    /// [`watch_ghost_host`]).
    pub(crate) fn host_rect(&self) -> &Live<[f32; 4]> {
        &self.host_rect
    }

    /// Live drawn rect handle attached to the mounted floating drag ghost.
    pub(crate) fn ghost_rect(&self) -> &Live<[f32; 4]> {
        &self.ghost_rect
    }

    /// Live parent-space `[x, y]` offset handle bound to the floating drag ghost.
    pub(crate) fn ghost_offset(&self) -> &Live<[f32; 2]> {
        &self.ghost_offset
    }

    /// Latest measured list container rect when non-empty.
    pub(crate) fn list_rect_snapshot(&self) -> Option<[f32; 4]> {
        let r = self.list_rect.get();
        rect_has_size(r).then_some(r)
    }

    /// Configures whether items may move across groups in this list.
    pub(crate) fn set_cross_group(&self, allow: bool) {
        self.cross_group.set(allow);
    }

    pub(crate) fn clear_can_move_actions(&self) {
        self.can_move_actions.borrow_mut().take();
        self.can_move_built.borrow_mut().clear();
        self.can_move_rebuilt_from_sync.set(false);
    }

    pub(crate) fn cached_can_move_action(&self, group_id: Option<&str>, item_id: &str) -> Option<(bool, bool)> {
        let guard = self.can_move_actions.borrow();
        let map = guard.as_ref()?;
        map.iter().find_map(|((g, id), &flags)| (g.as_deref() == group_id && id == item_id).then_some(flags))
    }

    pub(crate) fn record_built_can_move_actions(&self, built: ActionMask) {
        *self.can_move_built.borrow_mut() = built;
    }

    pub(crate) fn apply_synced_can_move_actions(&self, next: ActionMask) -> bool {
        let changed = *self.can_move_built.borrow() != next;
        *self.can_move_actions.borrow_mut() = Some(next);
        if changed {
            self.can_move_rebuilt_from_sync.set(true);
        }
        changed
    }

    pub(crate) fn take_can_move_rebuilt_from_sync(&self) -> bool {
        self.can_move_rebuilt_from_sync.replace(false)
    }

    pub(crate) fn next_can_move_probe_gen(&self) -> u64 {
        let next = self.can_move_probe_gen.get().wrapping_add(1);
        self.can_move_probe_gen.set(next);
        next
    }

    /// Configures ghost positioning options (horizontal axis lock and viewport clamping).
    pub(crate) fn set_ghost_options(&self, opts: GhostOptions) {
        self.ghost_options.set(opts);
    }

    /// Current ghost positioning options.
    pub(crate) fn ghost_options(&self) -> GhostOptions {
        self.ghost_options.get()
    }

    /// Records whether the active ghost uses custom content and its fallback `[w, h]` dimensions
    /// before the ghost element's first paint populates [`Self::ghost_rect`].
    pub(crate) fn set_ghost_meta(&self, is_custom: bool, fallback_size: [f32; 2]) {
        self.ghost_is_custom.set(is_custom);
        self.ghost_fallback_size.set(fallback_size);
    }

    /// Caches or clears the detached ghost payload produced by `.inline_ghost(false).build(...)`.
    pub(crate) fn set_detached_ghost(&self, pending: Option<PendingGhost>) {
        *self.detached_ghost.borrow_mut() = pending;
    }

    /// Clones the cached detached ghost payload when it matches `item_id`.
    pub(crate) fn detached_ghost_for(&self, item_id: &str) -> Option<PendingGhost> {
        self.detached_ghost.borrow().as_ref().filter(|g| g.item_id == item_id).cloned()
    }

    /// Configures how the ghost's containing host is tracked for this build.
    pub(crate) fn configure_host_mode(
        &self,
        inline_ghost: bool,
        has_builtin_scroll: bool,
        has_external_scroll: bool,
    ) {
        if inline_ghost {
            self.has_external_host.set(false);
            if has_builtin_scroll {
                self.builtin_host_attached.set(true);
                self.host_uses_list_rect.set(false);
                self.host_is_scrolled.set(false);
            } else {
                self.builtin_host_attached.set(false);
                self.host_uses_list_rect.set(true);
                self.host_is_scrolled.set(has_external_scroll);
            }
        } else {
            self.host_uses_list_rect.set(false);
            self.host_is_scrolled.set(false);
            if self.builtin_host_attached.replace(false) && !self.has_external_host.get() {
                self.host_rect.set([0.0; 4]);
            }
        }
    }

    fn effective_host_rect(&self) -> [f32; 4] {
        if self.host_uses_list_rect.get() {
            self.list_rect.get()
        } else {
            self.host_rect.get()
        }
    }

    pub(crate) fn clamp_bounds_rect(&self) -> Option<[f32; 4]> {
        if self.has_viewport.get() {
            let vr = self.viewport_rect.get();
            if rect_has_size(vr) {
                return Some(vr);
            }
        }
        let lr = self.list_rect.get();
        rect_has_size(lr).then_some(lr)
    }

    fn current_ghost_size(&self) -> [f32; 2] {
        let gr = self.ghost_rect.get();
        if rect_has_size(gr) {
            [gr[2], gr[3]]
        } else if !self.ghost_is_custom.get() {
            self.ghost_fallback_size.get()
        } else {
            [0.0, 0.0]
        }
    }

    fn scroll_compensation(&self) -> (f32, f32) {
        if self.host_is_scrolled.get() {
            let cur = self.scroll_pos.get().offset;
            let painted = self.painted_scroll.get();
            (cur[0] - painted[0], cur[1] - painted[1])
        } else {
            (0.0, 0.0)
        }
    }

    fn apply_ghost_offset(&self, raw: [f32; 2], locked_x: Option<f32>, adj_x: f32, adj_y: f32) {
        let opts = self.ghost_options.get();
        let clamp_bounds = if opts.clamp_to_viewport { self.clamp_bounds_rect() } else { None };
        let ghost_size = if opts.clamp_to_viewport {
            let size = self.current_ghost_size();
            self.ghost_last_clamped_size.set(size);
            self.ghost_last_clamp_bounds.set(clamp_bounds);
            size
        } else {
            self.ghost_last_clamp_bounds.set(None);
            [0.0, 0.0]
        };
        let (ptr, grab) = match self.ghost_drag_geom.get() {
            Some((p, g)) => (Some(p), Some(g)),
            None => (None, None),
        };
        let [gx, gy] = clamp_ghost_window_pos_with_grab(raw, ptr, grab, locked_x, clamp_bounds, ghost_size, opts);
        let host = self.effective_host_rect();
        self.ghost_offset.set([gx - host[0] + adj_x, gy - host[1] + adj_y]);
    }

    /// Recomputes [`Self::ghost_offset`] if viewport clamping is active and either the rendered
    /// ghost dimensions or the active clamp bounds rect (`viewport_rect` / `list_rect`) changed
    /// since the previous clamp (such as after a custom ghost's first paint, or when the viewport
    /// shrinks or moves under a stationary pointer during drag).
    pub(crate) fn refresh_clamped_ghost_if_resized(&self) {
        if !self.ghost_options.get().clamp_to_viewport {
            return;
        }
        let Some(raw) = self.ghost_raw_pos.get() else {
            return;
        };
        let cur_size = self.current_ghost_size();
        let prev_size = self.ghost_last_clamped_size.get();
        let size_changed = (cur_size[0] - prev_size[0]).abs() > 0.5 || (cur_size[1] - prev_size[1]).abs() > 0.5;
        let cur_bounds = self.clamp_bounds_rect();
        let prev_bounds = self.ghost_last_clamp_bounds.get();
        let bounds_changed = match (cur_bounds, prev_bounds) {
            (Some(a), Some(b)) => {
                (a[0] - b[0]).abs() > 1e-3
                    || (a[1] - b[1]).abs() > 1e-3
                    || (a[2] - b[2]).abs() > 1e-3
                    || (a[3] - b[3]).abs() > 1e-3
            }
            (None, None) => false,
            _ => true,
        };
        if size_changed || bounds_changed {
            let (adj_x, adj_y) = self.scroll_compensation();
            self.apply_ghost_offset(raw, self.ghost_locked_x.get(), adj_x, adj_y);
        }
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
                && let Some(raw) = self.ghost_raw_pos.get()
            {
                let adj_x = at.offset[0] - prev_painted[0];
                let adj_y = at.offset[1] - prev_painted[1];
                self.apply_ghost_offset(raw, self.ghost_locked_x.get(), adj_x, adj_y);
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
        self.ghost_raw_pos.set(None);
        self.ghost_drag_geom.set(None);
        self.ghost_locked_x.set(None);
        self.ghost_rect.set([0.0; 4]);
        self.ghost_fallback_size.set([0.0; 2]);
        self.ghost_last_clamped_size.set([0.0; 2]);
        self.ghost_last_clamp_bounds.set(None);
        self.ghost_is_custom.set(false);
    }

    #[cfg(test)]
    pub(crate) fn scroll_resync_pending(&self) -> bool {
        self.scroll_resync_pending.get()
    }

    #[cfg(test)]
    pub(crate) fn is_pointer_dragging(&self) -> bool {
        self.pointer_dragging.get()
    }

    /// Updates [`Self::ghost_offset`] from a window-space `[x, y]` top-left position (and optional
    /// column-locked `x` origin), keeping the floating ghost glued to the pointer even during
    /// same-frame auto-scroll steps while honouring opt-in axis lock and viewport clamping.
    pub(crate) fn update_ghost_offset(&self, anchor: Option<GhostAnchor>) {
        let Some(anchor) = anchor else {
            self.ghost_raw_pos.set(None);
            self.ghost_drag_geom.set(None);
            self.ghost_locked_x.set(None);
            return;
        };
        let [gx, gy] = anchor.raw;
        if !gx.is_finite() || !gy.is_finite() {
            self.ghost_raw_pos.set(None);
            self.ghost_drag_geom.set(None);
            self.ghost_locked_x.set(None);
            return;
        }
        let lx = anchor.locked_x.filter(|x| x.is_finite());
        self.ghost_raw_pos.set(Some([gx, gy]));
        self.ghost_drag_geom.set(Some((anchor.pointer, anchor.grab_offset)));
        self.ghost_locked_x.set(lx);
        let (adj_x, adj_y) = self.scroll_compensation();
        self.apply_ghost_offset([gx, gy], lx, adj_x, adj_y);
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
            let (gs, mut gmap) = (cache.layout.groups.as_slice(), None::<HashMap<Option<&str>, usize>>);
            let mut item_rects: Option<HashMap<&str, [f32; 4]>> = None;
            for (g_idx, g) in next.iter().enumerate() {
                let positional = gs.get(g_idx).filter(|old| old.id == g.id);
                let old = positional.or_else(|| if gs.len() <= 8 { gs.iter().find(|old| old.id == g.id) } else {
                    gmap.get_or_insert_with(|| gs.iter().enumerate().rev().map(|(i, o)| (o.id.as_deref(), i)).collect())
                        .get(&g.id.as_deref()).map(|&i| &gs[i])
                });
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

        let SnapshotCache { layout, drop_onto, group_locked } = &mut *cache;
        rebuild_layout(&mut layout.groups, drop_onto, group_locked, &next);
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
        f: impl FnOnce(&SortableLayout, DropOntoFlags<'_>) -> R,
    ) -> R {
        self.with_confinement_snapshot(|layout, drop_onto, _, _| f(layout, drop_onto))
    }

    /// Like [`Self::with_drag_snapshot`], also lending the list's `cross_group` flag and per-group
    /// `SortableGroup::locked` flags from the latest view build.
    pub(crate) fn with_confinement_snapshot<R>(
        &self,
        f: impl FnOnce(&SortableLayout, DropOntoFlags<'_>, bool, &[bool]) -> R,
    ) -> R {
        let mut cache = self.cache.borrow_mut();
        self.refresh_rects(&mut cache.layout);

        let pos = self.scroll_pos.get();
        let vr = self.viewport_rect.get();
        cache.layout.viewport_rect = (self.has_viewport.get() && vr[3] > 0.0).then_some(vr);
        cache.layout.scroll_offset = pos.offset[1];
        cache.layout.max_scroll = pos.max[1];
        f(&cache.layout, cache.drop_onto.as_flags(), self.cross_group.get(), &cache.group_locked)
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
    drop_onto: &mut DropOntoCsr,
    group_locked: &mut Vec<bool>,
    next: &[MeasuredGroup],
) {
    group_locked.clear();
    group_locked.extend(next.iter().map(|g| g.locked));
    drop_onto.rebuild(next);
    for (idx, measured) in next.iter().enumerate() {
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
