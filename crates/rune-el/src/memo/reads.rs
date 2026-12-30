//! Layout, caret, selection and [`Tracked`](crate::Tracked) reads recorded inside a memo build,
//! validated on reuse, and replayed toward the enclosing view.

use std::cell::Cell;
use std::rc::Rc;

use crate::runtime::layout_read::{
    LayoutRects, SELECTION, Same, TOUCH_SELECTION, anchor_key, boxes_moved, field_selection_key,
    field_selection_of, moved, note_read, seen_placement, seen_rect, touch_selection_moved,
};

use super::SCOPES;

mod api;
pub(super) mod dep_scratch;

#[doc(hidden)] pub use api::{
    read_a11y_active, read_anchor_placement, read_blur_allowed, read_caret, read_clock_generation, read_current_url, read_edr_headroom,
    read_external_generation,
    read_field_selection, read_keyboard_inset, read_keyboard_resizes_viewport, record_keyboard_shift, read_layout, read_layout_with,
    read_input_source, read_network_status, read_popup_open, read_selection, read_shader_status,
    read_shortcuts_inhibit_status, read_system_chrome, read_system_screen_reader, read_touch_selection,
    read_unoccluded_viewport_size, read_visible_viewport, read_wall_wake, read_window_focused,
    read_window_height, read_window_size, read_window_width,
};
pub use api::{
    anchor_placement, layout, layout_in, layout_in_with, layout_size, layout_size_in, layout_with,
    window_height, window_layout, window_layout_in, window_layout_in_with, window_layout_with,
    window_size, window_width,
};
#[doc(hidden)] pub use dep_scratch::{DepScratch, trim_dep_scratch_pool};

/// A `Cx` read made while a memo built, with what it returned.
#[derive(Clone)]
#[doc(hidden)] pub enum Read {
    Caret(Rc<str>, Option<[f32; 4]>),
    Layout(Rc<str>, Option<[f32; 4]>),
    /// A `Cx::layout_with` read: its function's check, and the rect it was given.
    LayoutWith(Rc<str>, Same, Option<[f32; 4]>),
    /// A `Cx::anchor_placement` read, and the resolved placement it returned.
    AnchorPlacement(Rc<str>, Option<(crate::Side, crate::Align)>),
    /// A `Cx::selection_rects` read, and the boxes it returned.
    Selection(Rc<[[f32; 4]]>),
    /// A `Cx::field_selection_rects` read: the key, and the boxes it returned.
    FieldSelection(Rc<str>, Rc<[[f32; 4]]>),
    /// A `Cx::touch_selection_snapshot` read, and the snapshot it returned.
    TouchSelection(Option<crate::TouchSelectionSnapshot>),
    /// A `Cx::window_size` read, and the content size in view points it returned.
    WindowSize((f32, f32)),
    /// A `Cx::window_width` read, and the width in view points it returned.
    WindowWidth(f32),
    /// A `Cx::window_height` read, and the height in view points it returned.
    WindowHeight(f32),
    /// A `Cx::visible_viewport` read, and the unoccluded rect in view points it returned.
    VisibleViewport([f32; 4]),
    /// A `Cx::keyboard_inset` or `Cx::keyboard_inset_target` read (invalidated via `languages_gen`).
    KeyboardInset,
    /// A `Cx::keyboard_shift` policy call replayed on memo reuse (last call wins).
    KeyboardShift(crate::KeyboardShift),
    /// A `Cx::unoccluded_viewport_size` read, and the pre-keyboard size in view points it returned.
    UnoccludedViewportSize((f32, f32)),
    /// A `Cx::keyboard_resizes_viewport` read, and the flag it returned.
    KeyboardResizesViewport(bool),
    /// A `Cx::window_focused` read, and the focused state it returned.
    WindowFocused(bool),
    /// A `Cx::a11y_active` read, and the active state it returned.
    A11yActive(bool),
    /// A `Cx::system_screen_reader` read: its live shared cell and the active state it returned.
    SystemScreenReader(Rc<Cell<bool>>, bool),
    /// A `Cx::popup_menu_fallback_open` or `PopupMenuRequest::is_open` read: its live shared flag
    /// and the open state it returned.
    PopupOpen(Rc<Cell<bool>>, bool),
    /// A `Cx::edr_headroom` read: its live shared cell and the sanitized headroom it returned.
    EdrHeadroom(Rc<Cell<crate::EdrHeadroom>>, crate::EdrHeadroom),
    /// A `Cx::shader_status` / `Cx::is_shader_ready` read: its live shared store, shader hash,
    /// and the status it returned.
    ShaderStatus(crate::runtime::ShaderStatusCell, u64, crate::ShaderStatus),
    /// A `Cx::network_status` read: its live shared cell and the sanitized status it returned.
    NetworkStatus(Rc<Cell<crate::NetworkStatus>>, crate::NetworkStatus), InputSource(Rc<Cell<u64>>, u64),
    /// A `Cx::clock_generation` read: its live shared generation cell and the value it returned.
    ClockGeneration(Rc<Cell<u64>>, u64),
    /// An external `memo::track_generation` read: its live shared generation cell and the value it returned.
    ExternalGeneration(Rc<Cell<u64>>, u64),
    /// A `Cx::wake_at_wall_time` / `Cx::wake_at_unix` request: the live wall-time cell and the
    /// armed wall-clock deadline (nanoseconds since `UNIX_EPOCH`). Holds until wall time reaches
    /// the deadline, and replays the deadline toward the enclosing view on memo reuse.
    WallWake(Rc<Cell<i128>>, i128),
    /// A `Cx::system_chrome` read: its live shared cell and the preferences it returned.
    SystemChrome(Rc<Cell<crate::SystemChrome>>, crate::SystemChrome),
    /// A `Cx::shortcuts_inhibit_status`, `Cx::blur_allowed`, or `Cx::current_url` read: its live shared cell and value/generation.
    ShortcutsInhibitStatus(Rc<Cell<crate::ShortcutsInhibitStatus>>, crate::ShortcutsInhibitStatus), BlurAllowed(Rc<Cell<bool>>, bool), CurrentUrl(Rc<Cell<u64>>, u64),
}

impl PartialEq for Read {
    fn eq(&self, other: &Read) -> bool {
        match (self, other) {
            (Read::Caret(a, x), Read::Caret(b, y)) | (Read::Layout(a, x), Read::Layout(b, y)) => a == b && x == y,
            (Read::LayoutWith(a, f, x), Read::LayoutWith(b, g, y)) => a == b && f.is(g) && x == y,
            (Read::AnchorPlacement(a, x), Read::AnchorPlacement(b, y)) => a == b && x == y,
            (Read::Selection(a), Read::Selection(b)) => a == b,
            (Read::FieldSelection(a, x), Read::FieldSelection(b, y)) => a == b && x == y,
            (Read::TouchSelection(a), Read::TouchSelection(b)) => a == b,
            (Read::WindowSize(a), Read::WindowSize(b)) => a == b,
            (Read::WindowWidth(a), Read::WindowWidth(b)) => a == b,
            (Read::WindowHeight(a), Read::WindowHeight(b)) => a == b,
            (Read::VisibleViewport(a), Read::VisibleViewport(b)) => a == b,
            (Read::KeyboardInset, Read::KeyboardInset) => true,
            (Read::KeyboardShift(a), Read::KeyboardShift(b)) => a == b,
            (Read::UnoccludedViewportSize(a), Read::UnoccludedViewportSize(b)) => a == b,
            (Read::KeyboardResizesViewport(a), Read::KeyboardResizesViewport(b)) => a == b,
            (Read::WindowFocused(a), Read::WindowFocused(b)) => a == b,
            (Read::A11yActive(a), Read::A11yActive(b)) => a == b,
            (Read::SystemScreenReader(a, x), Read::SystemScreenReader(b, y)) => Rc::ptr_eq(a, b) && x == y,
            (Read::PopupOpen(a, x), Read::PopupOpen(b, y)) => Rc::ptr_eq(a, b) && x == y,
            (Read::EdrHeadroom(a, x), Read::EdrHeadroom(b, y)) => Rc::ptr_eq(a, b) && x == y,
            (Read::ShaderStatus(a, ha, sa), Read::ShaderStatus(b, hb, sb)) => a.ptr_eq(b) && ha == hb && sa == sb,
            (Read::NetworkStatus(a, x), Read::NetworkStatus(b, y)) => Rc::ptr_eq(a, b) && x == y, (Read::InputSource(a, x), Read::InputSource(b, y)) => Rc::ptr_eq(a, b) && x == y,
            (Read::ClockGeneration(a, x), Read::ClockGeneration(b, y)) => Rc::ptr_eq(a, b) && x == y,
            (Read::ExternalGeneration(a, x), Read::ExternalGeneration(b, y)) => Rc::ptr_eq(a, b) && x == y,
            (Read::WallWake(a, x), Read::WallWake(b, y)) => Rc::ptr_eq(a, b) && x == y,
            (Read::SystemChrome(a, x), Read::SystemChrome(b, y)) => Rc::ptr_eq(a, b) && x == y,
            (Read::ShortcutsInhibitStatus(a, x), Read::ShortcutsInhibitStatus(b, y)) => Rc::ptr_eq(a, b) && x == y, (Read::BlurAllowed(a, x), Read::BlurAllowed(b, y)) => Rc::ptr_eq(a, b) && x == y, (Read::CurrentUrl(a, x), Read::CurrentUrl(b, y)) => Rc::ptr_eq(a, b) && x == y,
            _ => false,
        }
    }
}

/// What the `Cx` of the view being built would return now.
#[doc(hidden)] pub struct Seen {
    pub caret: Option<(String, [f32; 4])>,
    #[doc(hidden)] pub layout: LayoutRects,
    pub window_size: (f32, f32),
    #[doc(hidden)] pub viewport_metrics: crate::runtime::ViewportMetrics,
    pub window_focused: bool,
    pub a11y_active: bool,
}

impl Seen {
    #[doc(hidden)] pub fn holds(&self, read: &Read) -> bool {
        match read {
            Read::Caret(key, rect) => crate::runtime::caret_of(&self.caret, key) == *rect,
            Read::Layout(key, rect) => !moved(*rect, seen_rect(&self.layout, key)),
            Read::LayoutWith(key, same, rect) => !same.moved(*rect, seen_rect(&self.layout, key)),
            Read::AnchorPlacement(key, p) => seen_placement(&self.layout, key) == *p,
            Read::Selection(boxes) => !boxes_moved(boxes, &self.layout.selection),
            Read::FieldSelection(key, boxes) => !boxes_moved(boxes, field_selection_of(&self.layout.field_selection, key)),
            Read::TouchSelection(snap) => !touch_selection_moved(snap.as_ref(), self.layout.touch_selection.as_deref()),
            Read::WindowSize(size) => self.window_size == *size,
            Read::WindowWidth(width) => self.window_size.0 == *width,
            Read::WindowHeight(height) => self.window_size.1 == *height,
            Read::VisibleViewport(rect) => self.viewport_metrics.visible == *rect,
            Read::KeyboardInset => true,
            Read::KeyboardShift(_) => true,
            Read::UnoccludedViewportSize(size) => self.viewport_metrics.unoccluded == *size,
            Read::KeyboardResizesViewport(resizes) => self.viewport_metrics.keyboard_resizes == *resizes,
            Read::WindowFocused(focused) => self.window_focused == *focused,
            Read::A11yActive(active) => self.a11y_active == *active,
            Read::SystemScreenReader(cell, active) => cell.get() == *active,
            Read::PopupOpen(flag, open) => flag.get() == *open,
            Read::EdrHeadroom(cell, value) => cell.get() == *value,
            Read::ShaderStatus(cell, hash, status) => cell.get(*hash) == *status,
            Read::NetworkStatus(cell, value) => cell.get() == *value, Read::InputSource(cell, generation) => cell.get() == *generation,
            Read::ClockGeneration(cell, generation) => cell.get() == *generation,
            Read::ExternalGeneration(cell, generation) => cell.get() == *generation,
            Read::WallWake(cell, deadline_ns) => cell.get() < *deadline_ns,
            Read::SystemChrome(cell, value) => cell.get() == *value,
            Read::ShortcutsInhibitStatus(cell, value) => cell.get() == *value, Read::BlurAllowed(cell, value) => cell.get() == *value, Read::CurrentUrl(cell, generation) => cell.get() == *generation,
        }
    }
}

/// Each cell once, at the latest version a frame recorded for it.
#[doc(hidden)] pub fn dedup_states(states: &mut Vec<(u64, u64)>) {
    if states.len() < 2 || states.windows(2).all(|w| w[0].0 < w[1].0) {
        return;
    }
    rune_core::sort::small_sort_unstable_by(states, |a, b| (a.0, b.1) < (b.0, a.1));
    states.dedup_by_key(|(id, _)| *id);
}

/// Replays `Cx` reads from a reused memo toward the enclosing view's `Replayed` set.
#[doc(hidden)] pub fn replay_cx(cx: &[Read], replayed: &mut Replayed) {
    for read in cx {
        match read {
            Read::Caret(..) => replayed.caret = true,
            Read::Layout(k, _) => note_read(&mut replayed.layout, k, None),
            Read::LayoutWith(k, same, _) => note_read(&mut replayed.layout, k, Some(same.clone())),
            Read::AnchorPlacement(k, _) => note_read(&mut replayed.layout, &anchor_key(k), None),
            Read::Selection(_) => note_read(&mut replayed.layout, SELECTION, None),
            Read::FieldSelection(k, _) => note_read(&mut replayed.layout, &field_selection_key(k), None),
            Read::TouchSelection(_) => note_read(&mut replayed.layout, TOUCH_SELECTION, None),
            Read::WindowWidth(_) => replayed.window_size.width = true,
            Read::WindowHeight(_) => replayed.window_size.height = true,
            Read::WindowSize(_) | Read::UnoccludedViewportSize(_) | Read::KeyboardResizesViewport(_) => {
                replayed.window_size = crate::runtime::WindowSizeRead::BOTH;
            }
            Read::VisibleViewport(_) => { replayed.window_size = crate::runtime::WindowSizeRead::BOTH; replayed.keyboard_inset = true; }
            Read::KeyboardInset => replayed.keyboard_inset = true,
            Read::KeyboardShift(policy) => replayed.keyboard_shift = Some(*policy),
            Read::WindowFocused(..) => replayed.window_focused = true,
            Read::A11yActive(..) => replayed.a11y_active = true,
            Read::SystemScreenReader(..) => replayed.system_screen_reader = true,
            Read::PopupOpen(..) => {}
            Read::EdrHeadroom(..) => replayed.edr_headroom = true,
            Read::ShaderStatus(_, hash, _) => crate::runtime::note_shader_read(&mut replayed.shader_statuses, *hash),
            Read::NetworkStatus(..) => replayed.network_status = true, Read::InputSource(..) => replayed.input_source = true,
            Read::ClockGeneration(..) => replayed.clock_generation = true,
            Read::ExternalGeneration(..) => {}
            Read::WallWake(_, deadline_ns) => {
                replayed.wall_wake = Some(match replayed.wall_wake {
                    Some(cur) => cur.min(*deadline_ns),
                    None => *deadline_ns,
                });
            }
            Read::SystemChrome(..) | Read::CurrentUrl(..) => {}
            Read::ShortcutsInhibitStatus(..) => replayed.shortcuts_inhibit_status = true, Read::BlurAllowed(..) => replayed.blur_allowed = true,
        }
    }
}

/// Deduplicates recorded pull-validated selector deps, keeping the latest revision per `(id, key)`.
#[doc(hidden)] pub fn dedup_deps(deps: &mut Vec<crate::tracked::RecordedDep>) {
    crate::tracked::dedup_deps(deps);
}

/// Appends `cx`, `states`, `deps`, and `deferred` reads to the innermost building memo/region frame, if any.
#[doc(hidden)] pub fn note_reads(
    frames: &mut [Reads],
    cx: &[Read],
    states: &[(u64, u64)],
    deps: &[crate::tracked::RecordedDep],
    deferred: &[super::deferred::Deferred],
) {
    let (frame_len, Some(frame)) = (frames.len(), frames.last_mut()) else { return };
    if !states.is_empty() {
        frame.states.extend_from_slice(states);
    }
    if !deps.is_empty() {
        if super::deferred::forwards_deps_to_tracked(frame_len) {
            // Append directly into the active `tracked` read frame so nested-region selector
            // reads stay interleaved in exact chronological order with the parent's own reads.
            crate::tracked::record_deps(deps);
        } else {
            frame.deps.extend_from_slice(deps);
        }
    }
    for read in deferred {
        if !frame.deferred.iter().any(|r| r.same(read)) {
            frame.deferred.push(read.clone());
        }
    }
    for read in cx {
        if let Read::KeyboardShift(policy) = read {
            if let Some(slot) = frame.cx.iter_mut().find_map(|r| match r { Read::KeyboardShift(p) => Some(p), _ => None }) { *slot = *policy; } else { frame.cx.push(Read::KeyboardShift(*policy)); }
        } else if !frame.cx.contains(read) {
            frame.cx.push(read.clone());
        }
    }
}

/// `Cx` reads made by memos this build reused, which the view's `Cx` didn't see.
#[derive(Default)]
#[doc(hidden)] pub struct Replayed {
    pub caret: bool,
    #[doc(hidden)] pub window_size: crate::runtime::WindowSizeRead,
    pub window_focused: bool,
    #[doc(hidden)] pub a11y_active: bool,
    #[doc(hidden)] pub system_screen_reader: bool,
    #[doc(hidden)] pub edr_headroom: bool,
    pub shader_statuses: Vec<u64>,
    #[doc(hidden)] pub network_status: bool, #[doc(hidden)] pub input_source: bool,
    pub shortcuts_inhibit_status: bool, pub blur_allowed: bool,
    #[doc(hidden)] pub clock_generation: bool, #[doc(hidden)] pub keyboard_inset: bool,
    pub wall_wake: Option<i128>, #[doc(hidden)] pub keyboard_shift: Option<crate::KeyboardShift>,
    #[doc(hidden)] pub retained_seen: bool,
    pub layout: crate::runtime::layout_read::LayoutReads,
}

/// What a build read, as a region's reads: its [`Tracked`](crate::Tracked) values, pull-validated
/// [`Selector`](crate::Selector) outputs, layout rects and caret, and those of the memos it built
/// or reused.
#[derive(Default, Clone)]
#[doc(hidden)] pub struct Reads {
    pub cx: Vec<Read>,
    #[doc(hidden)] pub states: Vec<(u64, u64)>,
    pub deps: Vec<crate::tracked::RecordedDep>,
    #[doc(hidden)] pub deferred: Vec<super::deferred::Deferred>,
}

impl crate::cold::Empty for Reads {
    const EMPTY: &'static Self = &Reads {
        cx: Vec::new(),
        states: Vec::new(),
        deps: Vec::new(),
        deferred: Vec::new(),
    };
    const RECYCLES: bool = true;

    #[inline]
    fn alloc_cold_rc() -> Rc<Self> { pop_reads_pool(|p| p.rcs.pop()).unwrap_or_default() }

    #[inline]
    fn recycle_cold_rc(rc: Rc<Self>) { recycle_reads_rc(rc); }
}

impl std::fmt::Debug for Reads {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Reads({})", self.cx.len() + self.states.len() + self.deps.len())
    }
}

const MAX_POOLED_READS: usize = 8;
const MAX_POOLED_READ_CAP: usize = 64;
const READS_RC_BYTES: usize = std::mem::size_of::<Reads>() + 2 * std::mem::size_of::<usize>();

static READS_POOL_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.runtime.memo.reads_pool");

struct ReadsPool {
    bufs: Vec<Reads>,
    rcs: Vec<Rc<Reads>>,
    lease: procwatch::Lease,
}

impl ReadsPool {
    fn retained_bytes(&self) -> usize {
        let meta = self
            .bufs
            .capacity()
            .saturating_mul(std::mem::size_of::<Reads>())
            .saturating_add(self.rcs.capacity().saturating_mul(std::mem::size_of::<Rc<Reads>>()))
            .saturating_add(self.rcs.len().saturating_mul(READS_RC_BYTES));
        self.bufs.iter().fold(meta, |acc, r| acc.saturating_add(reads_vec_bytes(r)))
    }

    fn sync_gauge(&mut self) {
        if procwatch::gauges_enabled() {
            let bytes = self.retained_bytes();
            self.lease.set(bytes);
        }
    }
}

rune_core::tls::thread_local! {
    static READS_POOL: std::cell::RefCell<ReadsPool> = std::cell::RefCell::new(ReadsPool {
        bufs: Vec::new(),
        rcs: Vec::new(),
        lease: procwatch::Lease::empty(&READS_POOL_GAUGE),
    });
}

#[inline]
fn reads_vec_bytes(r: &Reads) -> usize {
    r.cx.capacity()
        .saturating_mul(std::mem::size_of::<Read>())
        .saturating_add(
            r.states
                .capacity()
                .saturating_mul(std::mem::size_of::<(u64, u64)>()),
        )
        .saturating_add(
            r.deps
                .capacity()
                .saturating_mul(std::mem::size_of::<crate::tracked::RecordedDep>()),
        )
        .saturating_add(
            r.deferred
                .capacity()
                .saturating_mul(std::mem::size_of::<super::deferred::Deferred>()),
        )
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn reads_pool_bytes() -> usize {
    READS_POOL.try_with(|p| p.try_borrow().map_or(0, |p| p.retained_bytes())).unwrap_or(0)
}

#[cfg(test)]
pub(super) fn reads_pool_lease_bytes() -> usize {
    READS_POOL.try_with(|p| p.try_borrow().map_or(0, |p| p.lease.bytes())).unwrap_or(0)
}

#[cfg(test)]
pub(super) fn reads_pool_counts() -> (usize, usize) {
    READS_POOL
        .try_with(|p| p.try_borrow().map_or((0, 0), |p| (p.bufs.len(), p.rcs.len())))
        .unwrap_or((0, 0))
}

/// Drops pooled `Reads` scratch buffers and empty `Rc<Reads>` shells on rest or active trim.
#[doc(hidden)] pub fn trim_reads_pool() {
    let drained = READS_POOL
        .try_with(|pool| {
            let mut p = pool.try_borrow_mut().ok()?;
            let bufs = std::mem::take(&mut p.bufs);
            let rcs = std::mem::take(&mut p.rcs);
            p.lease.set(0);
            Some((bufs, rcs))
        })
        .ok()
        .flatten();
    drop(drained);
}

#[inline]
fn pop_reads_pool<T>(pop: impl FnOnce(&mut ReadsPool) -> Option<T>) -> Option<T> {
    READS_POOL
        .try_with(|pool| {
            let mut p = pool.try_borrow_mut().ok()?;
            let item = pop(&mut p)?;
            p.sync_gauge();
            Some(item)
        })
        .ok()
        .flatten()
}

/// Pops a recycled `Reads` buffer from the thread-local pool, or returns an empty `Reads`.
#[doc(hidden)] pub fn take_pooled_reads() -> Reads {
    pop_reads_pool(|p| p.bufs.pop()).unwrap_or_default()
}

#[inline]
fn poolable_reads(r: &Reads) -> bool {
    let caps = [r.cx.capacity(), r.states.capacity(), r.deps.capacity(), r.deferred.capacity()];
    caps.into_iter().any(|c| c > 0) && caps.into_iter().all(|c| c <= MAX_POOLED_READ_CAP)
}

fn park_reads(mut buf: Option<Reads>, mut rc: Option<Rc<Reads>>) {
    READS_POOL
        .try_with(|pool| {
            if let Ok(mut p) = pool.try_borrow_mut() {
                let mut changed = false;
                if p.bufs.len() < MAX_POOLED_READS && let Some(b) = buf.take() {
                    p.bufs.push(b);
                    changed = true;
                }
                if p.rcs.len() < MAX_POOLED_READS && let Some(r) = rc.take() {
                    p.rcs.push(r);
                    changed = true;
                }
                if changed {
                    p.sync_gauge();
                }
            }
        })
        .ok();
    drop((buf, rc));
}

/// Clears and returns a `Reads` buffer to the bounded thread-local pool if it holds reusable
/// capacity within `MAX_POOLED_READ_CAP`, avoiding per-memo / per-row vec allocations.
#[doc(hidden)] pub fn recycle_reads(mut reads: Reads) {
    reads.clear();
    if poolable_reads(&reads) {
        park_reads(Some(reads), None);
    }
}

fn recycle_reads_rc(mut rc: Rc<Reads>) {
    let Some(slot) = Rc::get_mut(&mut rc) else { return };
    // Clear payloads strictly outside `READS_POOL`'s borrow so nested drops cannot re-enter it.
    let mut inner = std::mem::take(slot);
    inner.clear();
    park_reads(poolable_reads(&inner).then_some(inner), Some(rc));
}

/// Approximate Rust-heap bytes owned by `r`'s vectors and recorded `Cx` read payloads.
///
/// Shared `Rc<str>` keys and `Rc<[[f32; 4]]>` slices divide their `RcBox` allocation across
/// `Rc::strong_count` so reads propagated into ancestor memos are never double-charged.
#[doc(hidden)] pub fn reads_heap_bytes(r: &Reads) -> usize {
    let rc_hdr = 2 * std::mem::size_of::<usize>();
    let rc_str_share = |k: &Rc<str>| rc_hdr.saturating_add(k.len()) / Rc::strong_count(k).max(1);
    let rc_boxes_share = |s: &Rc<[[f32; 4]]>| {
        rc_hdr.saturating_add(s.len().saturating_mul(std::mem::size_of::<[f32; 4]>()))
            / Rc::strong_count(s).max(1)
    };
    let mut b = reads_vec_bytes(r);
    for read in &r.cx {
        b = b.saturating_add(match read {
            Read::Caret(k, _)
            | Read::Layout(k, _)
            | Read::LayoutWith(k, _, _)
            | Read::AnchorPlacement(k, _) => rc_str_share(k),
            Read::FieldSelection(k, s) => rc_str_share(k).saturating_add(rc_boxes_share(s)),
            Read::Selection(s) => rc_boxes_share(s),
            _ => 0,
        });
    }
    b
}

/// Whether [`reads_heap_bytes`] for `r` includes any `Rc::strong_count`-divided payload.
#[inline] pub(super) fn reads_has_shared_rc(r: &Reads) -> bool {
    r.cx.iter().any(|read| matches!(read, Read::Caret(..) | Read::Layout(..) | Read::LayoutWith(..) | Read::AnchorPlacement(..) | Read::FieldSelection(..) | Read::Selection(..)))
}

impl Reads {
    /// Whether no `Cx`, `Tracked`, `Selector`, or deferred reads are recorded.
    #[inline]
    #[doc(hidden)] pub fn is_empty(&self) -> bool {
        self.cx.is_empty()
            && self.states.is_empty()
            && self.deps.is_empty()
            && self.deferred.is_empty()
    }

    /// Clears all recorded reads while keeping vector capacities for reuse.
    #[inline]
    #[doc(hidden)] pub fn clear(&mut self) {
        self.cx.clear();
        self.states.clear();
        self.deps.clear();
        self.deferred.clear();
    }

    /// Whether this read set recorded at least one `Tracked` cell, `Selector` dependency, or
    /// deferred virtual-row tracked read.
    #[inline]
    #[doc(hidden)] pub fn has_tracked(&self) -> bool {
        !self.states.is_empty()
            || !self.deps.is_empty()
            || self.deferred.iter().any(super::deferred::Deferred::has_tracked)
    }

    /// Whether everything read still reads the same. Checks clean selector dependencies inline
    /// with zero allocation and releases `SCOPES` only when a selector requires pull-validation.
    #[doc(hidden)] pub fn hold(&self) -> bool {
        let mut deps = DepScratch::Empty;
        let resolved = SCOPES.with_borrow(|scopes| {
            if !self.holds_sync(scopes.last().map(|s| &s.seen)) {
                return Some(false);
            }
            match self.check_deps_inline() {
                crate::tracked::DepsCheck::Hold => Some(true),
                crate::tracked::DepsCheck::Missed(..) => Some(false),
                crate::tracked::DepsCheck::NeedsPull => {
                    self.collect_deps(&mut deps);
                    None
                }
            }
        });
        resolved.unwrap_or_else(|| deps.find_missed().is_none())
    }

    /// Pure inline check of direct and deferred pull-validated selector dependencies without
    /// invoking any user closures or allocating.
    #[inline]
    #[doc(hidden)] pub fn check_deps_inline(&self) -> crate::tracked::DepsCheck {
        if self.deps.is_empty() && self.deferred.is_empty() {
            return crate::tracked::DepsCheck::Hold;
        }
        let mut now = None;
        self.check_deps_inline_with(&mut now)
    }

    #[doc(hidden)] pub fn check_deps_inline_with(
        &self,
        now: &mut Option<(u64, u64)>,
    ) -> crate::tracked::DepsCheck {
        if !self.deps.is_empty() {
            let epoch = *now.get_or_insert_with(crate::tracked::current_mutation_epoch);
            match crate::tracked::check_deps_inline(&self.deps, epoch) {
                crate::tracked::DepsCheck::Hold => {}
                other => return other,
            }
        }
        for deferred in &self.deferred {
            match deferred.check_deps_inline_with(now) {
                crate::tracked::DepsCheck::Hold => {}
                other => return other,
            }
        }
        crate::tracked::DepsCheck::Hold
    }

    #[doc(hidden)] pub fn collect_deps(&self, out: &mut DepScratch) {
        out.extend_from_slice(&self.deps);
        for deferred in &self.deferred {
            deferred.collect_deps(out);
        }
    }

    /// Checks raw `Tracked` and `Cx` reads without invoking any pull-validated selector closures.
    #[doc(hidden)] pub fn holds_sync(&self, seen: Option<&Seen>) -> bool {
        crate::tracked::all_hold_generational(&self.states)
            && seen.is_none_or(|s| self.cx.iter().all(|r| s.holds(r)))
            && self.deferred.iter().all(|r| r.holds_sync(seen))
    }

    #[doc(hidden)] pub fn replay_cx(&self, replayed: &mut Replayed) {
        replay_cx(&self.cx, replayed);
        for read in &self.deferred { read.replay_cx(replayed); }
    }

    /// Releases doubling slack on read vectors and any deferred virtual-row read maps.
    /// Deferred to cold parking, `trim_unused()`, and `rest()` instead of hot memo builds.
    #[doc(hidden)] pub fn shrink_to_fit(&mut self) {
        if self.cx.capacity() > self.cx.len() {
            self.cx.shrink_to_fit();
        }
        if self.states.capacity() > self.states.len() {
            self.states.shrink_to_fit();
        }
        if self.deps.capacity() > self.deps.len() {
            self.deps.shrink_to_fit();
        }
        if self.deferred.capacity() > self.deferred.len() {
            self.deferred.shrink_to_fit();
        }
        for deferred in &self.deferred {
            deferred.shrink_to_fit();
        }
    }

    /// Counts the reads as made again, as a reused memo's are: what was built from them is
    /// used again without being built.
    #[doc(hidden)] pub fn replay(&self) {
        SCOPES.with_borrow_mut(|scopes| {
            let Some(s) = scopes.last_mut().filter(|s| !s.verifying) else { return };
            self.replay_cx(&mut s.replayed);
            note_reads(&mut s.reads, &self.cx, &self.states, &self.deps, &self.deferred);
        });
    }
}

fn begin_recording(seed: Option<Reads>) -> (bool, Option<Reads>) {
    let mut buf = seed.map_or_else(take_pooled_reads, |mut r| {
        r.clear();
        r
    });
    let pushed = SCOPES.with_borrow_mut(|scopes| {
        if let Some(s) = scopes.last_mut().filter(|s| !s.verifying) {
            s.reads.push(std::mem::take(&mut buf));
            true
        } else {
            false
        }
    });
    (pushed, (!pushed).then_some(buf))
}

fn end_recording(
    framed: bool,
    fallback: Option<Reads>,
    tracked_scope: Option<crate::tracked::ReadScope>,
) -> Reads {
    let mut reads = if framed {
        SCOPES
            .with_borrow_mut(|scopes| scopes.last_mut().and_then(|s| s.reads.pop()))
            .unwrap_or_default()
    } else {
        fallback.unwrap_or_default()
    };
    if let Some(tracked_scope) = tracked_scope {
        tracked_scope.finish_generational_into(&mut reads.states, &mut reads.deps);
    }
    dedup_states(&mut reads.states);
    dedup_deps(&mut reads.deps);
    if !reads.is_empty() {
        SCOPES.with_borrow_mut(|scopes| {
            if let Some(s) = scopes.last_mut().filter(|s| !s.verifying) {
                note_reads(&mut s.reads, &reads.cx, &reads.states, &reads.deps, &reads.deferred);
            }
        });
    }
    reads
}

/// Per-retained-region reads isolated from the enclosing view so `CommitKind::Retained` splices
/// can both latch and release them without a full rebuild.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct RetainedRegionReads {
    pub window_size: crate::runtime::WindowSizeRead,
    #[doc(hidden)] pub window_focused: bool, #[doc(hidden)] pub system_screen_reader: bool,
    pub clock_generation: bool, #[doc(hidden)] pub keyboard_inset: bool, #[doc(hidden)] pub blur_allowed: bool,
    #[doc(hidden)] pub wall_wake: Option<i128>, #[doc(hidden)] pub keyboard_shift: Option<crate::KeyboardShift>,
}

impl RetainedRegionReads {
    #[doc(hidden)] pub const NONE: Self = Self {
        window_size: crate::runtime::WindowSizeRead::NONE,
        window_focused: false, system_screen_reader: false,
        clock_generation: false, keyboard_inset: false, blur_allowed: false,
        wall_wake: None, keyboard_shift: None,
    };

    #[inline]
    #[doc(hidden)] pub fn merge(self, other: Self) -> Self {
        Self {
            window_size: self.window_size.merge(other.window_size),
            window_focused: self.window_focused || other.window_focused, system_screen_reader: self.system_screen_reader || other.system_screen_reader,
            clock_generation: self.clock_generation || other.clock_generation, keyboard_inset: self.keyboard_inset || other.keyboard_inset, blur_allowed: self.blur_allowed || other.blur_allowed, keyboard_shift: other.keyboard_shift.or(self.keyboard_shift),
            wall_wake: match (self.wall_wake, other.wall_wake) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            },
        }
    }

    #[inline]
    #[doc(hidden)] pub fn is_empty(self) -> bool {
        self.window_size == crate::runtime::WindowSizeRead::NONE
            && !self.window_focused && !self.system_screen_reader
            && !self.clock_generation && !self.keyboard_inset && !self.blur_allowed && self.keyboard_shift.is_none()
            && self.wall_wake.is_none()
    }
}

/// Runs `f` scoped to retained region `region_id`, isolating and returning window-size,
/// clock-generation, and wall-wake reads replayed by memos reused inside `f` without leaking
/// them into the enclosing scope's `Replayed`.
#[doc(hidden)] pub fn in_retained_region_reads<R>(
    region_id: u64,
    f: impl FnOnce() -> R,
) -> (R, RetainedRegionReads) {
    struct Restore(Option<RetainedRegionReads>);
    impl Drop for Restore {
        fn drop(&mut self) {
            if let Some(prev) = self.0.take() {
                SCOPES.with_borrow_mut(|scopes| {
                    if let Some(s) = scopes.last_mut() {
                        s.replayed.window_size = prev.window_size;
                        s.replayed.window_focused = prev.window_focused; s.replayed.system_screen_reader = prev.system_screen_reader;
                        s.replayed.clock_generation = prev.clock_generation; s.replayed.keyboard_inset = prev.keyboard_inset; s.replayed.blur_allowed = prev.blur_allowed;
                        s.replayed.wall_wake = prev.wall_wake; s.replayed.keyboard_shift = prev.keyboard_shift;
                    }
                });
            }
        }
    }
    let prev = SCOPES.with_borrow_mut(|scopes| {
        scopes.last_mut().map(|s| RetainedRegionReads {
            window_size: std::mem::replace(
                &mut s.replayed.window_size,
                crate::runtime::WindowSizeRead::NONE,
            ),
            window_focused: std::mem::replace(&mut s.replayed.window_focused, false), system_screen_reader: std::mem::replace(&mut s.replayed.system_screen_reader, false),
            clock_generation: std::mem::replace(&mut s.replayed.clock_generation, false), keyboard_inset: std::mem::replace(&mut s.replayed.keyboard_inset, false), blur_allowed: std::mem::replace(&mut s.replayed.blur_allowed, false),
            wall_wake: s.replayed.wall_wake.take(), keyboard_shift: s.replayed.keyboard_shift.take(),
        })
    });
    let mut restore = Restore(prev);
    let out = super::in_retained_region(region_id, f);
    let inner = SCOPES.with_borrow_mut(|scopes| {
        if let Some(s) = scopes.last_mut() {
            let prev = restore.0.take().unwrap_or(RetainedRegionReads::NONE);
            RetainedRegionReads {
                window_size: std::mem::replace(&mut s.replayed.window_size, prev.window_size),
                window_focused: std::mem::replace(&mut s.replayed.window_focused, prev.window_focused), system_screen_reader: std::mem::replace(&mut s.replayed.system_screen_reader, prev.system_screen_reader),
                clock_generation: std::mem::replace(
                    &mut s.replayed.clock_generation,
                    prev.clock_generation,
                ), keyboard_inset: std::mem::replace(&mut s.replayed.keyboard_inset, prev.keyboard_inset), blur_allowed: std::mem::replace(&mut s.replayed.blur_allowed, prev.blur_allowed),
                wall_wake: std::mem::replace(&mut s.replayed.wall_wake, prev.wall_wake), keyboard_shift: std::mem::replace(&mut s.replayed.keyboard_shift, prev.keyboard_shift),
            }
        } else {
            RetainedRegionReads::NONE
        }
    });
    (out, inner)
}

/// Runs `f` recording what it reads, for a caller that reuses what `f` built while the reads hold.
#[inline]
#[doc(hidden)] pub fn recording<R>(f: impl FnOnce() -> R) -> (R, Reads) {
    recording_into(true, None, f)
}

/// Runs `f` recording its reads into `seed` (or a pooled `Reads` buffer) without calling
/// `shrink_to_fit()` on the hot path.
#[doc(hidden)] pub fn recording_into<R>(
    tracked: bool,
    seed: Option<Reads>,
    f: impl FnOnce() -> R,
) -> (R, Reads) {
    let (framed, fallback) = begin_recording(seed);
    let scope = Recording { framed, fallback };
    let tracked_scope = tracked.then(crate::tracked::ReadScope::new);
    let paused = (!tracked).then(crate::tracked::Paused::new);
    let out = f();
    drop(paused);
    (out, scope.finish(tracked_scope))
}

struct Recording {
    framed: bool,
    fallback: Option<Reads>,
}

impl Recording {
    fn finish(mut self, tracked_scope: Option<crate::tracked::ReadScope>) -> Reads {
        let framed = std::mem::take(&mut self.framed);
        let fallback = self.fallback.take();
        end_recording(framed, fallback, tracked_scope)
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        if self.framed {
            let popped = SCOPES.with_borrow_mut(|scopes| scopes.last_mut().and_then(|s| s.reads.pop()));
            if let Some(reads) = popped {
                recycle_reads(reads);
            }
        } else if let Some(reads) = self.fallback.take() {
            recycle_reads(reads);
        }
    }
}
