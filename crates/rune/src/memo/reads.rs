//! Layout, caret, selection and [`Tracked`](crate::Tracked) reads recorded inside a memo build,
//! validated on reuse, and replayed toward the enclosing view.

use std::cell::Cell;
use std::rc::Rc;

use crate::runtime::layout_read::{
    LayoutRects, SELECTION, Same, anchor_key, boxes_moved, field_selection_key,
    field_selection_of, moved, note_read, scoped_key, seen_placement, seen_rect, size, window_key,
};

use super::SCOPES;

/// A `Cx` read made while a memo built, with what it returned.
#[derive(Clone)]
pub(super) enum Read {
    Caret(String, Option<[f32; 4]>),
    Layout(String, Option<[f32; 4]>),
    /// A `Cx::layout_with` read: its function's check, and the rect it was given.
    LayoutWith(String, Same, Option<[f32; 4]>),
    /// A `Cx::anchor_placement` read, and the resolved placement it returned.
    AnchorPlacement(String, Option<(crate::Side, crate::Align)>),
    /// A `Cx::selection_rects` read, and the boxes it returned.
    Selection(Rc<[[f32; 4]]>),
    /// A `Cx::field_selection_rects` read: the key, and the boxes it returned.
    FieldSelection(String, Rc<[[f32; 4]]>),
    /// A `Cx::window_size` read, and the content size in view points it returned.
    WindowSize((f32, f32)),
    /// A `Cx::visible_viewport` read, and the unoccluded rect in view points it returned.
    VisibleViewport([f32; 4]),
    /// A `Cx::unoccluded_viewport_size` read, and the pre-keyboard size in view points it returned.
    UnoccludedViewportSize((f32, f32)),
    /// A `Cx::keyboard_resizes_viewport` read, and the flag it returned.
    KeyboardResizesViewport(bool),
    /// A `Cx::popup_menu_fallback_open` or `PopupMenuRequest::is_open` read: its live shared flag
    /// and the open state it returned.
    PopupOpen(Rc<Cell<bool>>, bool),
    /// A `Cx::edr_headroom` read: its live shared cell and the sanitized headroom it returned.
    EdrHeadroom(Rc<Cell<crate::EdrHeadroom>>, crate::EdrHeadroom),
}

impl PartialEq for Read {
    fn eq(&self, other: &Read) -> bool {
        match (self, other) {
            (Read::Caret(a, x), Read::Caret(b, y)) | (Read::Layout(a, x), Read::Layout(b, y)) => a == b && x == y,
            (Read::LayoutWith(a, f, x), Read::LayoutWith(b, g, y)) => a == b && f.is(g) && x == y,
            (Read::AnchorPlacement(a, x), Read::AnchorPlacement(b, y)) => a == b && x == y,
            (Read::Selection(a), Read::Selection(b)) => a == b,
            (Read::FieldSelection(a, x), Read::FieldSelection(b, y)) => a == b && x == y,
            (Read::WindowSize(a), Read::WindowSize(b)) => a == b,
            (Read::VisibleViewport(a), Read::VisibleViewport(b)) => a == b,
            (Read::UnoccludedViewportSize(a), Read::UnoccludedViewportSize(b)) => a == b,
            (Read::KeyboardResizesViewport(a), Read::KeyboardResizesViewport(b)) => a == b,
            (Read::PopupOpen(a, x), Read::PopupOpen(b, y)) => Rc::ptr_eq(a, b) && x == y,
            (Read::EdrHeadroom(a, x), Read::EdrHeadroom(b, y)) => Rc::ptr_eq(a, b) && x == y,
            _ => false,
        }
    }
}

/// What the `Cx` of the view being built would return now.
pub(super) struct Seen {
    pub(super) caret: Option<(String, [f32; 4])>,
    pub(super) layout: LayoutRects,
    pub(super) window_size: (f32, f32),
    pub(super) viewport_metrics: crate::runtime::ViewportMetrics,
}

impl Seen {
    pub(super) fn holds(&self, read: &Read) -> bool {
        match read {
            Read::Caret(key, rect) => crate::runtime::caret_of(&self.caret, key) == *rect,
            Read::Layout(key, rect) => !moved(*rect, seen_rect(&self.layout, key)),
            Read::LayoutWith(key, same, rect) => !same.moved(*rect, seen_rect(&self.layout, key)),
            Read::AnchorPlacement(key, p) => seen_placement(&self.layout, key) == *p,
            Read::Selection(boxes) => !boxes_moved(boxes, &self.layout.selection),
            Read::FieldSelection(key, boxes) => !boxes_moved(boxes, field_selection_of(&self.layout.field_selection, key)),
            Read::WindowSize(size) => self.window_size == *size,
            Read::VisibleViewport(rect) => self.viewport_metrics.visible == *rect,
            Read::UnoccludedViewportSize(size) => self.viewport_metrics.unoccluded == *size,
            Read::KeyboardResizesViewport(resizes) => self.viewport_metrics.keyboard_resizes == *resizes,
            Read::PopupOpen(flag, open) => flag.get() == *open,
            Read::EdrHeadroom(cell, value) => cell.get() == *value,
        }
    }
}

/// Each cell once, at the latest version a frame recorded for it.
pub(super) fn dedup_states(states: &mut Vec<(u64, u64)>) {
    if states.len() < 2 || states.windows(2).all(|w| w[0].0 < w[1].0) {
        return;
    }
    states.sort_unstable_by_key(|&(id, v)| (id, std::cmp::Reverse(v)));
    states.dedup_by_key(|(id, _)| *id);
}

/// Replays `Cx` reads from a reused memo toward the enclosing view's `Replayed` set.
pub(super) fn replay_cx(cx: &[Read], replayed: &mut Replayed) {
    for read in cx {
        match read {
            Read::Caret(..) => replayed.caret = true,
            Read::Layout(k, _) => note_read(&mut replayed.layout, k, None),
            Read::LayoutWith(k, same, _) => note_read(&mut replayed.layout, k, Some(same.clone())),
            Read::AnchorPlacement(k, _) => note_read(&mut replayed.layout, &anchor_key(k), None),
            Read::Selection(_) => note_read(&mut replayed.layout, SELECTION, None),
            Read::FieldSelection(k, _) => note_read(&mut replayed.layout, &field_selection_key(k), None),
            Read::WindowSize(_)
            | Read::VisibleViewport(_)
            | Read::UnoccludedViewportSize(_)
            | Read::KeyboardResizesViewport(_) => replayed.window_size = true,
            Read::PopupOpen(..) => {}
            Read::EdrHeadroom(..) => replayed.edr_headroom = true,
        }
    }
}

/// Deduplicates recorded pull-validated selector deps, keeping the latest revision per `(id, key)`.
pub(super) fn dedup_deps(deps: &mut Vec<crate::tracked::RecordedDep>) {
    crate::tracked::dedup_deps(deps);
}

/// Appends `cx`, `states`, `deps`, and `deferred` reads to the innermost building memo/region frame, if any.
pub(super) fn note_reads(
    frames: &mut [Reads],
    cx: &[Read],
    states: &[(u64, u64)],
    deps: &[crate::tracked::RecordedDep],
    deferred: &[super::deferred::Deferred],
) {
    let Some(frame) = frames.last_mut() else { return };
    if !states.is_empty() {
        frame.states.extend_from_slice(states);
    }
    if !deps.is_empty() {
        if crate::tracked::is_recording() {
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
        if !frame.cx.contains(read) {
            frame.cx.push(read.clone());
        }
    }
}

/// `Cx` reads made by memos this build reused, which the view's `Cx` didn't see.
#[derive(Default)]
pub(crate) struct Replayed {
    pub(crate) caret: bool,
    pub(crate) window_size: bool,
    pub(crate) edr_headroom: bool,
    pub(crate) retained_seen: bool,
    pub(crate) layout: crate::runtime::layout_read::LayoutReads,
}

/// Records a `Cx::window_size` read for the memo building, if any.
pub(crate) fn read_window_size(size: (f32, f32)) {
    record(|| Read::WindowSize(size));
}

/// Records a `Cx::visible_viewport` read for the memo building, if any.
pub(crate) fn read_visible_viewport(rect: [f32; 4]) {
    record(|| Read::VisibleViewport(rect));
}

/// Records a `Cx::unoccluded_viewport_size` read for the memo building, if any.
pub(crate) fn read_unoccluded_viewport_size(size: (f32, f32)) {
    record(|| Read::UnoccludedViewportSize(size));
}

/// Records a `Cx::keyboard_resizes_viewport` read for the memo building, if any.
pub(crate) fn read_keyboard_resizes_viewport(resizes: bool) {
    record(|| Read::KeyboardResizesViewport(resizes));
}

/// Records a `Cx::popup_menu_fallback_open` or `PopupMenuRequest::is_open` read for the memo
/// building, if any.
pub(crate) fn read_popup_open(flag: &Rc<Cell<bool>>, open: bool) {
    record(|| Read::PopupOpen(Rc::clone(flag), open));
}

/// Records a `Cx::edr_headroom` read for the memo building, if any.
pub(crate) fn read_edr_headroom(cell: &Rc<Cell<crate::EdrHeadroom>>, value: crate::EdrHeadroom) {
    record(|| Read::EdrHeadroom(Rc::clone(cell), value));
}

/// Records a `Cx::caret` read for the memo building, if any.
pub(crate) fn read_caret(key: &str, rect: Option<[f32; 4]>) {
    record(|| Read::Caret(key.to_owned(), rect));
}

/// Records a `Cx::layout` read for the memo building, if any.
pub(crate) fn read_layout(key: &str, rect: Option<[f32; 4]>) {
    record(|| Read::Layout(key.to_owned(), rect));
}

/// Records a `Cx::selection_rects` read for the memo building, if any.
pub(crate) fn read_selection(boxes: &Rc<[[f32; 4]]>) {
    record(|| Read::Selection(boxes.clone()));
}

/// Records a `Cx::field_selection_rects` read for the memo building, if any.
pub(crate) fn read_field_selection(key: &str, boxes: &Rc<[[f32; 4]]>) {
    record(|| Read::FieldSelection(key.to_owned(), boxes.clone()));
}

/// Records a `Cx::layout_with` read for the memo building, if any.
pub(crate) fn read_layout_with(key: &str, same: &Same, rect: Option<[f32; 4]>) {
    record(|| Read::LayoutWith(key.to_owned(), same.clone(), rect));
}

/// Records a `Cx::anchor_placement` read for the memo building, if any.
pub(crate) fn read_anchor_placement(key: &str, placement: Option<(crate::Side, crate::Align)>) {
    record(|| Read::AnchorPlacement(key.to_owned(), placement));
}

/// [`Cx::layout`](crate::Cx::layout) for a component that builds inside a view without taking
/// [`Cx`](crate::Cx); `None` outside a view build.
pub fn layout(key: &str) -> Option<[f32; 4]> {
    read_outside_cx(key, |rect| Read::Layout(key.to_owned(), rect)).flatten()
}

/// [`Cx::layout_with`](crate::Cx::layout_with) for a component that builds inside a view
/// without taking [`Cx`](crate::Cx); `None` outside a view build.
pub fn layout_with<T: PartialEq + 'static>(key: &str, f: impl Fn([f32; 4]) -> T + 'static) -> Option<T> {
    let mut value = None;
    let found = read_outside_cx(key, |rect| {
        value = rect.map(&f);
        let same = Same::new(f);
        Read::LayoutWith(key.to_owned(), same, rect)
    });
    found.and(value)
}

/// [`Cx::layout_size`](crate::Cx::layout_size) for a component that builds inside a view
/// without taking [`Cx`](crate::Cx); `None` outside a view build.
pub fn layout_size(key: &str) -> Option<[f32; 2]> {
    layout_with(key, size)
}

/// [`Cx::window_layout`](crate::Cx::window_layout) for a component that builds inside a view
/// without taking [`Cx`](crate::Cx); `None` outside a view build.
pub fn window_layout(key: &str) -> Option<[f32; 4]> {
    layout(&window_key(key))
}

/// [`Cx::window_layout_with`](crate::Cx::window_layout_with) for a component that builds
/// inside a view without taking [`Cx`](crate::Cx); `None` outside a view build.
pub fn window_layout_with<T: PartialEq + 'static>(key: &str, f: impl Fn([f32; 4]) -> T + 'static) -> Option<T> {
    layout_with(&window_key(key), f)
}

/// [`Cx::layout_in`](crate::Cx::layout_in) for a component that builds inside a view without
/// taking [`Cx`](crate::Cx); `None` outside a view build.
pub fn layout_in(scope: &str, key: &str) -> Option<[f32; 4]> {
    layout(&scoped_key(scope, key))
}

/// [`Cx::layout_in_with`](crate::Cx::layout_in_with) for a component that builds inside a view
/// without taking [`Cx`](crate::Cx); `None` outside a view build.
pub fn layout_in_with<T: PartialEq + 'static>(scope: &str, key: &str, f: impl Fn([f32; 4]) -> T + 'static) -> Option<T> {
    layout_with(&scoped_key(scope, key), f)
}

/// [`Cx::layout_size_in`](crate::Cx::layout_size_in) for a component that builds inside a view
/// without taking [`Cx`](crate::Cx); `None` outside a view build.
pub fn layout_size_in(scope: &str, key: &str) -> Option<[f32; 2]> {
    layout_with(&scoped_key(scope, key), size)
}

/// [`Cx::window_layout_in`](crate::Cx::window_layout_in) for a component that builds inside a
/// view without taking [`Cx`](crate::Cx); `None` outside a view build.
pub fn window_layout_in(scope: &str, key: &str) -> Option<[f32; 4]> {
    layout(&window_key(&scoped_key(scope, key)))
}

/// [`Cx::window_layout_in_with`](crate::Cx::window_layout_in_with) for a component that builds
/// inside a view without taking [`Cx`](crate::Cx); `None` outside a view build.
pub fn window_layout_in_with<T: PartialEq + 'static>(scope: &str, key: &str, f: impl Fn([f32; 4]) -> T + 'static) -> Option<T> {
    layout_with(&window_key(&scoped_key(scope, key)), f)
}

/// [`Cx::anchor_placement`](crate::Cx::anchor_placement) for a component that builds inside a
/// view without taking [`Cx`](crate::Cx); `None` outside a view build.
///
/// ```no_run
/// use rune::{Side, memo};
/// let side = memo::anchor_placement("parent-menu").map_or(Side::Right, |(s, _)| s);
/// ```
pub fn anchor_placement(key: &str) -> Option<(crate::Side, crate::Align)> {
    SCOPES.with_borrow_mut(|scopes| {
        let s = scopes.last_mut()?;
        let placement = seen_placement(&s.seen.layout, key);
        if s.verifying { return placement; }
        note_read(&mut s.replayed.layout, &anchor_key(key), None);
        if !s.reads.is_empty() {
            note_reads(&mut s.reads, &[Read::AnchorPlacement(key.to_owned(), placement)], &[], &[], &[]);
        }
        placement
    })
}

/// A layout read of `key` made without a `Cx`, counted toward the view and the memo building,
/// if any: `read` turns the rect the view sees into its record. The rect, or `None` outside a
/// view build.
fn read_outside_cx(key: &str, read: impl FnOnce(Option<[f32; 4]>) -> Read) -> Option<Option<[f32; 4]>> {
    SCOPES.with_borrow_mut(|scopes| {
        let s = scopes.last_mut()?;
        let rect = seen_rect(&s.seen.layout, key);
        let made = read(rect);
        if s.verifying { return Some(rect); }
        let same = match &made { Read::LayoutWith(_, same, _) => Some(same.clone()), _ => None };
        note_read(&mut s.replayed.layout, key, same);
        if !s.reads.is_empty() {
            note_reads(&mut s.reads, &[made], &[], &[], &[]);
        }
        Some(rect)
    })
}

fn record(read: impl FnOnce() -> Read) {
    SCOPES.with_borrow_mut(|scopes| {
        if let Some(s) = scopes.last_mut().filter(|s| !s.verifying)
            && !s.reads.is_empty()
        {
            note_reads(&mut s.reads, &[read()], &[], &[], &[]);
        }
    });
}

/// What a build read, as a region's reads: its [`Tracked`](crate::Tracked) values, pull-validated
/// [`Selector`](crate::Selector) outputs, layout rects and caret, and those of the memos it built
/// or reused.
#[derive(Default, Clone)]
pub(crate) struct Reads {
    pub(super) cx: Vec<Read>,
    pub(super) states: Vec<(u64, u64)>,
    pub(super) deps: Vec<crate::tracked::RecordedDep>,
    pub(super) deferred: Vec<super::deferred::Deferred>,
}

impl std::fmt::Debug for Reads {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Reads({})", self.cx.len() + self.states.len() + self.deps.len())
    }
}

const INLINE_DEP_CAP: usize = 8;
const POOLED_DEP_CAP: usize = 64;
const MAX_POOLED_DEP_VECS: usize = 4;

thread_local! {
    static DEP_SCRATCH_POOL: std::cell::RefCell<Vec<Vec<crate::tracked::RecordedDep>>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Drops any pooled overflow validation buffers when a window enters idle rest.
pub(super) fn trim_dep_scratch_pool() {
    DEP_SCRATCH_POOL
        .try_with(|pool| {
            if let Ok(mut pool) = pool.try_borrow_mut() {
                pool.clear();
                pool.shrink_to_fit();
            }
        })
        .ok();
}

fn take_pooled_dep_vec(needed: usize) -> Vec<crate::tracked::RecordedDep> {
    let mut vec = DEP_SCRATCH_POOL
        .try_with(|pool| pool.try_borrow_mut().ok().and_then(|mut p| p.pop()))
        .ok()
        .flatten()
        .unwrap_or_default();
    vec.clear();
    if vec.capacity() < needed {
        vec.reserve(needed);
    }
    vec
}

/// Zero-allocation scratch buffer for pull-validating [`Selector`](crate::Selector) dependencies
/// outside the `SCOPES` borrow.
///
/// Starts as `Empty` (a single tag write on the fast path), holds up to `INLINE_DEP_CAP` edges
/// inline on the stack with zero heap allocations, and spills into a bounded thread-local pool
/// (at most `MAX_POOLED_DEP_VECS` buffers capped at `POOLED_DEP_CAP` entries each) for larger
/// dependency lists. Dropping immediately clears every `Weak` edge and returns pooled storage,
/// even during unwinding.
pub(super) enum DepScratch {
    Empty,
    Inline {
        buf: [Option<crate::tracked::RecordedDep>; INLINE_DEP_CAP],
        len: usize,
    },
    Heap(Vec<crate::tracked::RecordedDep>),
}

impl DepScratch {
    #[inline]
    pub(super) fn extend_from_slice(&mut self, slice: &[crate::tracked::RecordedDep]) {
        if slice.is_empty() {
            return;
        }
        match self {
            Self::Empty if slice.len() <= INLINE_DEP_CAP => {
                let mut buf = [const { None }; INLINE_DEP_CAP];
                for (slot, dep) in buf.iter_mut().zip(slice.iter()) {
                    *slot = Some(dep.clone());
                }
                *self = Self::Inline { buf, len: slice.len() };
            }
            Self::Empty => {
                let mut vec = take_pooled_dep_vec(slice.len());
                vec.extend_from_slice(slice);
                *self = Self::Heap(vec);
            }
            Self::Inline { buf, len } if *len + slice.len() <= INLINE_DEP_CAP => {
                for dep in slice {
                    buf[*len] = Some(dep.clone());
                    *len += 1;
                }
            }
            Self::Inline { buf, len } => {
                let needed = *len + slice.len();
                let mut vec = take_pooled_dep_vec(needed);
                for slot in &mut buf[..*len] {
                    if let Some(dep) = slot.take() {
                        vec.push(dep);
                    }
                }
                vec.extend_from_slice(slice);
                *self = Self::Heap(vec);
            }
            Self::Heap(vec) => vec.extend_from_slice(slice),
        }
    }

    /// Pull-validates dependencies strictly in first-read order, returning the first mismatch
    /// `(selector_id, recorded_rev)` if any.
    pub(super) fn find_missed(&self) -> Option<(u64, u64)> {
        match self {
            Self::Empty => None,
            Self::Inline { buf, len } => buf[..*len]
                .iter()
                .flatten()
                .find(|d| !d.holds())
                .map(|d| (d.id(), d.rev())),
            Self::Heap(vec) => vec.iter().find(|d| !d.holds()).map(|d| (d.id(), d.rev())),
        }
    }
}

impl Drop for DepScratch {
    fn drop(&mut self) {
        if let Self::Heap(vec) = self {
            vec.clear();
            if vec.capacity() > POOLED_DEP_CAP {
                vec.shrink_to(POOLED_DEP_CAP);
            }
            let recycled = std::mem::take(vec);
            if recycled.capacity() > 0 {
                DEP_SCRATCH_POOL
                    .try_with(|pool| {
                        if let Ok(mut pool) = pool.try_borrow_mut()
                            && pool.len() < MAX_POOLED_DEP_VECS
                        {
                            pool.push(recycled);
                        }
                    })
                    .ok();
            }
        }
    }
}

impl Reads {
    /// Whether everything read still reads the same. Checks clean selector dependencies inline
    /// with zero allocation and releases `SCOPES` only when a selector requires pull-validation.
    pub(crate) fn hold(&self) -> bool {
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
    pub(super) fn check_deps_inline(&self) -> crate::tracked::DepsCheck {
        if self.deps.is_empty() && self.deferred.is_empty() {
            return crate::tracked::DepsCheck::Hold;
        }
        let mut now = None;
        self.check_deps_inline_with(&mut now)
    }

    pub(super) fn check_deps_inline_with(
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

    pub(super) fn collect_deps(&self, out: &mut DepScratch) {
        out.extend_from_slice(&self.deps);
        for deferred in &self.deferred {
            deferred.collect_deps(out);
        }
    }

    /// Checks raw `Tracked` and `Cx` reads without invoking any pull-validated selector closures.
    pub(super) fn holds_sync(&self, seen: Option<&Seen>) -> bool {
        crate::tracked::all_hold_generational(&self.states)
            && seen.is_none_or(|s| self.cx.iter().all(|r| s.holds(r)))
            && self.deferred.iter().all(|r| r.holds_sync(seen))
    }

    pub(super) fn replay_cx(&self, replayed: &mut Replayed) {
        replay_cx(&self.cx, replayed);
        for read in &self.deferred { read.replay_cx(replayed); }
    }

    /// Counts the reads as made again, as a reused memo's are: what was built from them is
    /// used again without being built.
    pub(crate) fn replay(&self) {
        SCOPES.with_borrow_mut(|scopes| {
            let Some(s) = scopes.last_mut().filter(|s| !s.verifying) else { return };
            self.replay_cx(&mut s.replayed);
            note_reads(&mut s.reads, &self.cx, &self.states, &self.deps, &self.deferred);
        });
    }
}

fn begin_recording() -> bool {
    SCOPES.with_borrow_mut(|scopes| scopes.last_mut().filter(|s| !s.verifying).map(|s| s.reads.push(Reads::default())).is_some())
}

fn end_recording(
    framed: bool,
    states: Vec<(u64, u64)>,
    deps: Vec<crate::tracked::RecordedDep>,
) -> Reads {
    let mut reads = SCOPES.with_borrow_mut(|scopes| scopes.last_mut().filter(|_| framed).and_then(|s| s.reads.pop())).unwrap_or_default();
    reads.states.extend(states);
    dedup_states(&mut reads.states);
    reads.deps.extend(deps);
    dedup_deps(&mut reads.deps);
    SCOPES.with_borrow_mut(|scopes| if let Some(s) = scopes.last_mut().filter(|s| !s.verifying) { note_reads(&mut s.reads, &reads.cx, &reads.states, &reads.deps, &reads.deferred) });
    reads
}

/// Runs `f` recording what it reads, for a caller that reuses what `f` built while the reads hold.
#[inline]
pub(crate) fn recording<R>(f: impl FnOnce() -> R) -> (R, Reads) {
    recording_with(true, f)
}

/// Plain memos pause raw state reads, but still collect Cx and nested-region dependencies.
pub(crate) fn recording_with<R>(tracked: bool, f: impl FnOnce() -> R) -> (R, Reads) {
    let scope = Recording(begin_recording());
    let tracked_scope = tracked.then(crate::tracked::ReadScope::new);
    let paused = (!tracked).then(crate::tracked::Paused::new);
    let out = f();
    let (states, deps) = tracked_scope
        .map(crate::tracked::ReadScope::finish_generational_with_deps)
        .unwrap_or_default();
    drop(paused);
    (out, scope.finish(states, deps))
}

struct Recording(bool);

impl Recording {
    fn finish(
        mut self,
        states: Vec<(u64, u64)>,
        deps: Vec<crate::tracked::RecordedDep>,
    ) -> Reads {
        end_recording(std::mem::take(&mut self.0), states, deps)
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        if self.0 {
            SCOPES.with_borrow_mut(|scopes| {
                if let Some(s) = scopes.last_mut() { s.reads.pop(); }
            });
        }
    }
}
