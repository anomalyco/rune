//! Scrolling a [`TabStrip`](super::TabStrip) while a tab is dragged near its ends, as dnd-kit's
//! `AutoScroller` does for Desktop's tab strips (`tab-strip.tsx`: `acceleration: 8`, a threshold
//! of 5% of the strip along its axis): within that band of an end that has more to show, the
//! strip scrolls every frame by up to 8 points, faster the nearer the pointer is to the end.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::time::Duration;

use rune::{Anim, Direction, Drag, El, Live, ScrollPos, Transition, Tx, el};

use super::layout::SlotRef;

/// Points a frame at the very end (dnd-kit's `acceleration`).
const ACCELERATION: f32 = 8.0;
/// The band at each end that scrolls, as a share of the strip's length (`threshold`).
const THRESHOLD: f32 = 0.05;
/// How far past the strip's sides the pointer may be (dnd-kit's default `tolerance`).
const TOLERANCE: f32 = 10.0;
/// One frame at 60 Hz, as a browser's animation frame schedules each step.
pub(super) const FRAME: Duration = Duration::from_micros(16_667);
/// The most strips kept between views; past it unreferenced entries are dropped first, clearing
/// the map only if `KEPT` live strips are still held.
const KEPT: usize = 64;

/// Live normalized metadata for one tab group in [`DropOntoSnapshot`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct GroupSnapshot {
    pub id: String,
    pub range: Range<usize>,
    /// Resolved member tab IDs (explicit [`TabGroup::tab_ids`](super::TabGroup::tab_ids) when set,
    /// otherwise the tab IDs across `range`, or empty when `range` is empty with no explicit IDs).
    pub tab_ids: Vec<String>,
    /// Half-open tab-slot partition `(lo_slot, hi_slot)` allowed for reorder, bounded by pinned
    /// tabs and live [`TabBreak`](super::TabBreak) barriers.
    pub slot_partition: (usize, usize),
    /// Half-open group-index partition `(lo_group, hi_group)` allowed for reorder, bounded by live
    /// [`TabBreak`](super::TabBreak) barriers.
    pub group_partition: (usize, usize),
}

/// Latest strip metadata published on each build so in-flight drag handlers observe current tab
/// IDs, per-tab drop-onto eligibility (including lazy `> BAND_PAST` overrides), and partition
/// membership even if the strip mutates mid-drag.
#[derive(Clone, Debug, Default)]
pub(super) struct DropOntoSnapshot {
    pub ids: Vec<String>,
    pub allow: Vec<bool>,
    pub partitions: Vec<(usize, usize)>,
    pub pinned: Vec<bool>,
    pub hidden: Vec<bool>,
    pub groups: Vec<GroupSnapshot>,
    pub pinned_count: usize,
    pub tear_lone: bool,
}

/// Where one strip's scroll viewport is and how far it has scrolled, plus its incoming-drag
/// drop-onto dwell timer live source and latest drop-onto snapshot. Found while the view builds,
/// where the runtime that draws it is known, and kept by the strip's handlers.
pub(super) struct View {
    pos: Cell<ScrollPos>,
    reported_dir: Cell<Option<rune::Direction>>,
    rect: Live<[f32; 4]>,
    #[cfg(test)]
    raw_rect: Cell<Option<[f32; 4]>>,
    dwell_live: Live<f32>,
    dwell_seq: Cell<u64>,
    dwell_running: Cell<bool>,
    drop_onto: RefCell<DropOntoSnapshot>,
}

#[derive(Default)]
struct ViewMap(HashMap<String, Rc<View>>);

fn view_map() -> Rc<RefCell<ViewMap>> {
    rune::runtime_slot(ViewMap::default, None)
}

pub(super) fn view(key: &str) -> Rc<View> {
    let slot = view_map();
    let mut guard = slot.borrow_mut();
    let views = &mut guard.0;
    // Every build looks its strip up: a hit borrows `key` and never allocates one.
    if let Some(hit) = views.get(key) {
        return Rc::clone(hit);
    }
    if views.len() >= KEPT {
        views.retain(|_, view| Rc::strong_count(view) > 1);
        if views.len() >= KEPT {
            views.clear();
        }
    }
    let created = Rc::new(View {
        pos: Cell::new(ScrollPos::default()),
        reported_dir: Cell::new(None),
        rect: Live::new([0.0; 4]),
        #[cfg(test)]
        raw_rect: Cell::new(None),
        dwell_live: Live::new(1.0),
        dwell_seq: Cell::new(0),
        dwell_running: Cell::new(false),
        drop_onto: RefCell::new(DropOntoSnapshot::default()),
    });
    views.insert(key.to_owned(), Rc::clone(&created));
    created
}

/// Has the strip's scroll viewport report where it is and how far it scrolled into `v`.
pub(super) fn watch(scroll: El, v: &Rc<View>) -> El {
    let (rect, v) = (v.rect.clone(), v.clone());
    scroll.drawn_rect_into(&rect).chain_scroll_offset(move |at| {
        v.reported_dir.set(Some(at.direction));
        v.pos.set(at);
    })
}

/// Where the strip's scroll viewport drew, `[x, y, w, h]` in window points.
pub(super) fn rect(v: &View) -> [f32; 4] {
    #[cfg(test)]
    if let Some(raw) = v.raw_rect.get() {
        return raw;
    }
    v.rect.get()
}

/// How far the strip has scrolled along its axis, in points.
pub(super) fn offset(v: &View, vertical: bool) -> f32 {
    v.pos.get().offset[usize::from(vertical)]
}

/// Whether the strip's scroll viewport has reported right-to-left layout direction, or `None`
/// before the first `on_scroll_offset` callback runs.
pub(super) fn reported_rtl(v: &View) -> Option<bool> {
    v.reported_dir.get().map(|d| d == Direction::Rtl)
}

/// Logical distance along the strip's axis (from tab 0) corresponding to window `point`.
pub(super) fn along_at_point(v: &View, point: [f32; 2], vertical: bool, rtl_x: bool) -> f32 {
    let vp = rect(v);
    let a = usize::from(vertical);
    let local = if !vertical && rtl_x { vp[0] + vp[2] - point[0] } else { point[a] - vp[a] };
    local + offset(v, vertical)
}

/// Inputs for [`publish_strip_snapshot`], borrowing scratch slices so callers keep capacity.
pub(super) struct StripSnapshot<'a, 'b> {
    pub slots: SlotRef<'a, 'b>,
    pub allow: &'b [bool],
    pub partitions: &'b [(usize, usize)],
    pub hidden: Vec<bool>,
    pub groups: Vec<GroupSnapshot>,
    pub pinned_count: usize,
    pub tear_lone: bool,
}

#[inline]
fn trim_snapshot_vec<T>(buf: &mut Vec<T>) {
    if buf.capacity() > buf.len().saturating_mul(2).max(256) {
        buf.shrink_to(buf.len().max(256));
    }
}

/// Publishes the latest strip snapshot for held drag handlers and release revalidation.
pub(super) fn publish_strip_snapshot(v: &View, snap: StripSnapshot<'_, '_>) {
    let mut dst = v.drop_onto.borrow_mut();
    let count = snap.slots.len();
    let same_ids = dst.ids.len() == count && (0..count).all(|i| dst.ids[i].as_str() == snap.slots.id(i));
    if !same_ids {
        dst.ids.clear();
        dst.ids.extend((0..count).map(|i| snap.slots.id(i).to_owned()));
        trim_snapshot_vec(&mut dst.ids);
    }
    dst.allow.clear();
    dst.allow.extend_from_slice(snap.allow);
    trim_snapshot_vec(&mut dst.allow);
    dst.partitions.clear();
    dst.partitions.extend_from_slice(snap.partitions);
    trim_snapshot_vec(&mut dst.partitions);
    dst.pinned.clear();
    dst.pinned.extend((0..count).map(|i| snap.slots.pinned(i)));
    trim_snapshot_vec(&mut dst.pinned);
    dst.hidden = snap.hidden;
    dst.groups = snap.groups;
    dst.pinned_count = snap.pinned_count;
    dst.tear_lone = snap.tear_lone;
}

/// Borrows the latest published strip drop-onto snapshot.
pub(super) fn with_drop_onto_snapshot<R>(v: &View, f: impl FnOnce(&DropOntoSnapshot) -> R) -> R {
    let guard = v.drop_onto.borrow();
    f(&guard)
}

/// Allocates a fresh non-zero completion token for an incoming drop-onto dwell timer.
pub(super) fn next_dwell_token(v: &View) -> u64 {
    let next = v.dwell_seq.get().wrapping_add(1).max(1);
    v.dwell_seq.set(next);
    next
}

/// Flips the dwell sentinel's live opacity target so `latch_live` arms the delayed completion.
pub(super) fn start_dwell(v: &View) {
    let next = if v.dwell_live.get() > 0.5 { 0.0 } else { 1.0 };
    v.dwell_running.set(true);
    v.dwell_live.set(next);
}

/// Cancels any running incoming drop-onto dwell timer so the sentinel returns to idle immediately.
pub(super) fn cancel_dwell(v: &View) {
    if v.dwell_running.replace(false) {
        v.dwell_live.snap(v.dwell_live.get());
    }
}

fn hidden_sentinel(key: String) -> El {
    el().key(key).absolute(0.0, 0.0).size(1.0, 1.0).transition(Transition::none()).a11y_hidden().inert()
}

/// Builds the strip's incoming drop-onto dwell sentinel with its live opacity binding attached.
pub(super) fn watch_dwell(list_key: &str, v: &View, anim: Anim) -> El {
    hidden_sentinel([list_key, "-incoming-dwell"].concat()).live_opacity(v.dwell_live.smooth_with(anim))
}

/// Builds the one-shot sentinel used to reconcile stale app-owned drag state on mount.
pub(super) fn reconcile_sentinel(list_key: &str) -> El {
    hidden_sentinel([list_key, "-reconcile"].concat())
}

/// During a drag: scrolls the strip keyed `key` a frame's step when the pointer is near an end
/// that has more to show, and asks for the next frame's step while it stays there. Returns `true`
/// when it scrolled and scheduled a next-frame repeat.
pub(super) fn step(v: &View, key: &str, vertical: bool, d: &Drag, tx: &mut Tx) -> bool {
    step_point(v, key, vertical, d.window_point(), d.direction() == Direction::Rtl, tx)
}

pub(super) fn step_point(v: &View, key: &str, vertical: bool, p: [f32; 2], drag_rtl: bool, tx: &mut Tx) -> bool {
    let (at, [x, y, w, h]) = (v.pos.get(), rect(v));
    let a = usize::from(vertical);
    let (start, len, across, side) = if vertical { (y, h, p[0], (x, w)) } else { (x, w, p[1], (y, h)) };
    if !(p[0].is_finite()
        && p[1].is_finite()
        && at.offset[a].is_finite()
        && at.max[a].is_finite()
        && start.is_finite()
        && len.is_finite()
        && side.0.is_finite()
        && side.1.is_finite())
    {
        return false;
    }
    let within = (side.0 - TOLERANCE..=side.0 + side.1 + TOLERANCE).contains(&across);
    let band = len * THRESHOLD;
    let rtl_x = !vertical && (at.direction == Direction::Rtl || drag_rtl);
    let pos = if rtl_x { start + len - p[0] } else { p[a] - start };
    let max_offset = at.max[a].max(0.0);
    let speed = match () {
        _ if !within || band <= 0.0 => 0.0,
        _ if pos <= band && at.offset[a] > 0.0 => -ACCELERATION * ((band - pos) / band),
        _ if pos >= len - band && at.offset[a] < max_offset => ACCELERATION * ((pos - (len - band)) / band),
        _ => 0.0,
    };
    if speed == 0.0 || !speed.is_finite() {
        return false;
    }
    let to = (at.offset[a] + speed).clamp(0.0, max_offset);
    if (to - at.offset[a]).abs() <= f32::EPSILON {
        return false;
    }
    let mut moved = at;
    moved.offset[a] = to;
    v.pos.set(moved);
    if vertical { tx.scroll_to_instant(key, 0.0, to) } else { tx.scroll_to_instant(key, to, 0.0) }
    tx.drag_repeat_after(FRAME);
    true
}

#[cfg(test)]
pub(super) fn seed_for_test(v: &View, pos: ScrollPos, rect: [f32; 4]) {
    v.pos.set(pos);
    if rect.into_iter().all(f32::is_finite) {
        v.raw_rect.set(None);
        v.rect.set(rect);
    } else {
        // `Live::set` ignores NaN and clamps ±inf to ±`f32::MAX`, so store non-finite rects out of
        // band instead of letting a prior finite rect or clamped `f32::MAX` stand in.
        v.raw_rect.set(Some(rect));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn views_retains_live_handles_before_falling_back_to_clear() {
        let map = view_map();
        map.borrow_mut().0.clear();
        let live = view("live-strip");
        for i in 0..KEPT {
            let stale = view(&format!("stale-{i}"));
            drop(stale);
        }
        assert!(
            Rc::ptr_eq(&view("live-strip"), &live),
            "live watched View handle must survive stale eviction"
        );
        assert!(
            map.borrow().0.len() < KEPT,
            "stale unreferenced entries should be pruned"
        );

        // When KEPT live handles are held simultaneously, fall back to clear() to stay bounded.
        map.borrow_mut().0.clear();
        let held: Vec<Rc<View>> = (0..KEPT).map(|i| view(&format!("held-{i}"))).collect();
        let overflow = view("overflow-strip");
        assert_eq!(map.borrow().0.len(), 1);
        assert!(Rc::ptr_eq(&view("overflow-strip"), &overflow));
        assert!(!Rc::ptr_eq(&view("held-0"), &held[0]));
        drop(held);
    }
}
