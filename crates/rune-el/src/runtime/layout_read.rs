//! Reading an element's laid-out rect: `Cx::layout` (or only what a view computes from it,
//! `Cx::layout_with` and `Cx::layout_size`) for views, `El::on_layout` for handlers, and
//! `El::on_screen_layout` for handlers in global screen points (the rect plus the window origin
//! its host reports through `Runtime::set_window_origin`).
//!
//! A `layout_with` read keeps its function, and re-runs its view only when the function gives
//! the new rect something other than it gave the old one, so a size read doesn't re-run when
//! the element only moves, and a "scrolled past the top" flag only when it flips.
//!
//! All of them see where layout puts an element, never a frame of its spring, so they don't
//! re-run through animations. View reads see it unscrolled (window points with every viewport
//! at its origin), so scrolling re-runs no view. None of them apply an ancestor's visual
//! transform (`El::scale`): they're layout points. `Cx::window_layout` and
//! `Cx::window_layout_with` read it after scrolling, under a key no element can have
//! ([`window_key`]), and handlers hear it after scrolling. A view reading something its own
//! output resizes (its own size, say) can feed back into itself; that settles instead of
//! looping:
//! - Inside a commit, the view re-runs while what it read moved, at most [`PASSES`] more times.
//!   The values it is given next are then the final layout's, so nothing re-runs by itself.
//! - Between commits, only scrolling moves a window read, which re-runs readers next frame.
//! - Commits caused only by layout reads or `on_layout`, with no scroll moving, count up; past
//!   [`ECHOES`] in a row, reads and `on_layout` stop causing commits until anything else
//!   commits or a scroll moves. Reads get the current rects at the next commit.
//!
//! What a view is given for each key stays what its reads last saw until a read of the key
//! moves or a commit runs the view again, so movement below a read's threshold adds up until
//! it counts.
use std::any::TypeId;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use super::{HashMap, cx, selection_rects, touch_ui};

mod cx_reads;
#[doc(hidden)] pub use selection_rects::{
    FieldSelection, FieldSelectionBounds, SELECTION, SelectedRange, boxes_moved,
    field_selection_bounds_key, field_selection_bounds_of, field_selection_bounds_read_key,
    field_selection_key, field_selection_of, field_selection_read_key, is_field_selection_read_key,
    seen_field_selection_bounds, seen_field_selection_bounds_for, set_field_selection_bounds,
};
#[doc(hidden)] pub use touch_ui::{TOUCH_SELECTION, touch_selection_moved};

/// Extra measurements one commit may take while a read moves.
#[doc(hidden)] pub const PASSES: usize = 2;
/// Commits in a row that layout feedback alone may cause.
const ECHOES: u32 = 4;

/// Whether layout feedback may still cause a commit (see the module docs). Commits that only
/// layout reads or `on_layout` caused count up; past [`ECHOES`] in a row they stop causing
/// commits until anything else commits or a scroll moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Feedback {
    /// Feedback may still cause a commit; `run` commits in a row were its alone.
    Open { run: u32 },
    /// Too many in a row: reads and `on_layout` cause none until another cause reopens them.
    Quiet,
}

impl Default for Feedback {
    fn default() -> Self { Feedback::Open { run: 0 } }
}

/// What a frame's commits say about layout feedback.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub enum FeedbackEvent {
    /// A commit: layout reads or `on_layout` caused it (`feedback`), and whether something else
    /// did too.
    Commit { feedback: bool, other: bool },
    /// A scroll, or the window moving, reopened feedback.
    Reopened,
}

impl Feedback {
    /// The state after `event`.
    #[doc(hidden)] pub fn step(self, event: FeedbackEvent) -> Feedback {
        match (self, event) {
            (_, FeedbackEvent::Reopened) => Feedback::Open { run: 0 },
            (_, FeedbackEvent::Commit { other: true, .. }) => Feedback::Open { run: 0 },
            (Feedback::Open { run }, FeedbackEvent::Commit { feedback: true, .. }) => {
                match run + 1 {
                    run if run < ECHOES => Feedback::Open { run },
                    _ => Feedback::Quiet,
                }
            }
            (state, FeedbackEvent::Commit { .. }) => state,
        }
    }

    /// Whether feedback may still cause a commit.
    #[doc(hidden)] pub fn open(self) -> bool { matches!(self, Feedback::Open { .. }) }
}
/// A rect counts as moved when an edge moves more than this (points).
const MOVED: f32 = 0.5;

type SameFn = dyn Fn([f32; 4], [f32; 4]) -> bool;

/// Whether two rects give a `Cx::layout_with` read's function the same value.
#[derive(Clone)]
#[doc(hidden)] pub enum Same {
    /// A function that captures nothing (`layout_size`'s, say): no allocation, and two reads
    /// with the same function are one dependency.
    Static(&'static SameFn, TypeId),
    /// One that captures something.
    Shared(Rc<SameFn>),
}

impl Same {
    #[doc(hidden)] pub fn new<T: PartialEq, F: Fn([f32; 4]) -> T + 'static>(f: F) -> Same {
        let same = move |a: [f32; 4], b: [f32; 4]| f(a) == f(b);
        if std::mem::size_of_val(&same) == 0 {
            // Leaking a zero-sized value allocates and leaks nothing.
            Same::Static(Box::leak(Box::new(same)), TypeId::of::<F>())
        } else {
            Same::Shared(Rc::new(same))
        }
    }

    /// Whether `a` and `b` give the function the same value.
    #[doc(hidden)] pub fn holds(&self, a: [f32; 4], b: [f32; 4]) -> bool {
        match self {
            Same::Static(f, _) => f(a, b),
            Same::Shared(f) => f(a, b),
        }
    }

    /// Whether `self` and `other` are the same function.
    #[doc(hidden)] pub fn is(&self, other: &Same) -> bool {
        match (self, other) {
            (Same::Static(_, a), Same::Static(_, b)) => a == b,
            (Same::Shared(a), Same::Shared(b)) => Rc::ptr_eq(a, b),
            _ => false,
        }
    }

    /// Whether the function's value differs between rects `a` and `b`; an element appearing or
    /// going counts.
    #[doc(hidden)] pub fn moved(&self, a: Option<[f32; 4]>, b: Option<[f32; 4]>) -> bool {
        match (a, b) {
            (Some(a), Some(b)) => !self.holds(a, b),
            (a, b) => a.is_some() != b.is_some(),
        }
    }
}

/// One layout read a view made: the element's key, and what of its rect the view depends on.
#[derive(Clone)]
#[doc(hidden)] pub struct LayoutRead {
    pub key: String,
    /// The `layout_with` function's check, or `None` for the whole rect (`Cx::layout`).
    #[doc(hidden)] pub same: Option<Same>,
    /// Where the view called the `Cx` read, for the debug scroll-commit warning.
    #[doc(hidden)] pub at: Option<&'static std::panic::Location<'static>>,
}

impl LayoutRead {
    #[doc(hidden)] pub fn moved(&self, a: Option<[f32; 4]>, b: Option<[f32; 4]>) -> bool {
        match &self.same {
            None => moved(a, b),
            Some(same) => same.moved(a, b),
        }
    }
}

/// The layout reads a view made.
#[doc(hidden)] pub type LayoutReads = Vec<LayoutRead>;

/// Counts a read of `key` in `reads`, once per kind: a whole-rect read once, and each
/// `layout_with` function once. A whole-rect read doesn't cover a function's read, since it
/// ignores changes a function may see (a 0.4 pt resize, say).
#[doc(hidden)] pub fn note_read(reads: &mut LayoutReads, key: &str, same: Option<Same>) {
    note_read_at(reads, key, same, None);
}

/// [`note_read`] of a read made at `at`.
#[doc(hidden)] pub fn note_read_at(reads: &mut LayoutReads, key: &str, same: Option<Same>, at: Option<&'static std::panic::Location<'static>>) {
    let counted = reads.iter().any(|r| r.key == key && match (&r.same, &same) {
        (None, None) => true,
        (Some(a), Some(b)) => a.is(b),
        _ => false,
    });
    if !counted { reads.push(LayoutRead { key: key.to_owned(), same, at }); }
}

/// What each key a view read resolved to, as last given to the view, resolved anchor placements
/// ([`Cx::anchor_placement`]), and the selection's line boxes when it read them ([`SELECTION`]
/// and [`Cx::field_selection_rects`]). A commit hands the rects to its view, its memo and its
/// context, so they're shared until one of them changes.
#[derive(Clone, Default)]
#[doc(hidden)] pub struct LayoutRects {
    #[doc(hidden)] pub rects: Rc<HashMap<String, Option<[f32; 4]>>>,
    #[doc(hidden)] pub placements: Rc<HashMap<String, Option<(crate::Side, crate::Align)>>>,
    pub selection: Rc<[[f32; 4]]>,
    #[doc(hidden)] pub field_selection: FieldSelection,
    pub touch_selection: Option<Rc<crate::TouchSelectionSnapshot>>,
}

impl std::ops::Deref for LayoutRects {
    type Target = HashMap<String, Option<[f32; 4]>>;
    fn deref(&self) -> &Self::Target { &self.rects }
}

impl std::ops::DerefMut for LayoutRects {
    fn deref_mut(&mut self) -> &mut Self::Target { Rc::make_mut(&mut self.rects) }
}


/// Committed-tree geometry metadata captured for one pass-0 measurement fallback session.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct FallbackConfig {
    pub present_len: usize,
    pub has_sticky: bool,
}

#[derive(Clone, Copy)]
struct FallbackSlot {
    rects: *const HashMap<String, Option<[f32; 4]>>,
    ctx: *const (),
    lookup: unsafe fn(*const (), &str) -> Option<[f32; 4]>,
}

rune_core::tls::thread_local! {
    static SEEN_RECT_FALLBACK: Cell<Option<FallbackSlot>> = const { Cell::new(None) };
    static FALLBACK_CONFIG: Cell<Option<FallbackConfig>> = const { Cell::new(None) };
    static FALLBACK_SUPPRESSED: Cell<bool> = const { Cell::new(false) };
    static FALLBACK_SEEDED: RefCell<Vec<(String, Option<[f32; 4]>)>> = const { RefCell::new(Vec::new()) };
}

/// Runs `f` with committed-tree fallback lookup suppressed (used for `settle_layout_reads` retries).
#[doc(hidden)] pub fn without_layout_fallback<R>(f: impl FnOnce() -> R) -> R {
    struct Guard(bool);
    impl Drop for Guard {
        fn drop(&mut self) { FALLBACK_SUPPRESSED.set(self.0); }
    }
    let _guard = Guard(FALLBACK_SUPPRESSED.replace(true));
    f()
}

/// Returns whether a committed-tree fallback session is currently active on this thread.
#[inline]
#[doc(hidden)] pub fn layout_fallback_active() -> bool {
    FALLBACK_CONFIG.get().is_some()
}

/// Runs `f` inside a stack-scoped fallback session and returns any entries resolved on miss.
/// Always clears or restores enclosing TLS state on return or unwind so nothing leaks across runs.
#[doc(hidden)] pub fn with_fallback_session<R>(
    config: Option<FallbackConfig>,
    f: impl FnOnce() -> R,
) -> (R, Vec<(String, Option<[f32; 4]>)>) {
    let effective = if FALLBACK_SUPPRESSED.get() { None } else { config };
    let prev_cfg = FALLBACK_CONFIG.get();
    if effective.is_none() && prev_cfg.is_none() {
        return (f(), Vec::new());
    }
    struct Guard {
        prev_cfg: Option<FallbackConfig>,
        prev_seeded: Option<Vec<(String, Option<[f32; 4]>)>>,
    }
    impl Drop for Guard {
        fn drop(&mut self) {
            FALLBACK_CONFIG.set(self.prev_cfg);
            if let Some(prev) = self.prev_seeded.take() {
                FALLBACK_SEEDED.with_borrow_mut(|s| *s = prev);
            }
        }
    }
    FALLBACK_CONFIG.set(effective);
    let prev_seeded = FALLBACK_SEEDED.with_borrow_mut(std::mem::take);
    let mut guard = Guard { prev_cfg, prev_seeded: Some(prev_seeded) };
    let out = f();
    let seeded = if effective.is_some() {
        let prev = guard.prev_seeded.take().unwrap_or_default();
        FALLBACK_SEEDED.with_borrow_mut(|s| std::mem::replace(s, prev))
    } else {
        Vec::new()
    };
    drop(guard);
    (out, seeded)
}

/// Scopes one root build attempt: resets prior retry entries, discards entries on unwind so panic
/// recovery cannot match them, and keeps entries resolved during `root_view` readable by `seen_rect`
/// while `build_tree` runs without holding any borrow of `Measurement`.
#[doc(hidden)] pub fn with_fallback_build<R>(rects: &LayoutRects, f: impl FnOnce() -> R) -> R {
    if FALLBACK_CONFIG.get().is_none() {
        return f();
    }
    struct ClearOnUnwind(bool);
    impl Drop for ClearOnUnwind {
        fn drop(&mut self) {
            if self.0 { FALLBACK_SEEDED.with_borrow_mut(Vec::clear); }
        }
    }
    fn lookup_seeded(key: &str) -> Option<[f32; 4]> {
        FALLBACK_SEEDED.with_borrow(|seeded| {
            seeded.iter().find(|(k, _)| k == key).and_then(|(_, rect)| *rect)
        })
    }
    FALLBACK_SEEDED.with_borrow_mut(Vec::clear);
    let mut clear = ClearOnUnwind(true);
    let out = with_seen_rect_fallback(rects, &lookup_seeded, f);
    clear.0 = false;
    out
}

/// Runs `f` with `resolve` answering first-time `seen_rect` misses against `rects` and caching each
/// seedable result (`Some(rect)`) for the enclosing session; `None` skips sentinel keys.
#[doc(hidden)] pub fn with_committed_fallback<R>(
    rects: &LayoutRects,
    resolve: impl Fn(FallbackConfig, usize, &str) -> Option<Option<[f32; 4]>>,
    f: impl FnOnce() -> R,
) -> R {
    let Some(cfg) = FALLBACK_CONFIG.get() else {
        return f();
    };
    let lookup = |key: &str| {
        let mut misses = 0;
        if let Some(hit) = FALLBACK_SEEDED.with_borrow(|seeded| {
            misses = seeded.len();
            seeded.iter().find(|(k, _)| k == key).map(|(_, rect)| *rect)
        }) {
            return hit;
        }
        let rect = resolve(cfg, misses, key)?;
        FALLBACK_SEEDED.with_borrow_mut(|seeded| seeded.push((key.to_owned(), rect)));
        rect
    };
    with_seen_rect_fallback(rects, &lookup, f)
}

/// Installs a stack-scoped fallback for `seen_rect` misses on `rects` (matched by `Rc::as_ptr`).
/// Closure scoping ensures the local `Drop` guard cannot be leaked with `mem::forget`.
fn with_seen_rect_fallback<F, R>(rects: &LayoutRects, lookup: &F, f: impl FnOnce() -> R) -> R
where
    F: Fn(&str) -> Option<[f32; 4]>,
{
    #[allow(unsafe_code)]
    unsafe fn call<F: Fn(&str) -> Option<[f32; 4]>>(ctx: *const (), key: &str) -> Option<[f32; 4]> {
        // SAFETY: Only invoked while the enclosing `with_seen_rect_fallback` frame holds `lookup: &F`
        // alive on this thread; `Guard::drop` restores the slot before returning or unwinding.
        unsafe { (&*ctx.cast::<F>())(key) }
    }
    struct Guard(Option<FallbackSlot>);
    impl Drop for Guard {
        fn drop(&mut self) { SEEN_RECT_FALLBACK.set(self.0); }
    }
    let prev = SEEN_RECT_FALLBACK.replace(Some(FallbackSlot {
        rects: Rc::as_ptr(&rects.rects),
        ctx: std::ptr::from_ref(lookup).cast::<()>(),
        lookup: call::<F>,
    }));
    let _guard = Guard(prev);
    f()
}

#[cold]
#[inline(never)]
#[allow(unsafe_code)]
fn fallback_rect(rects: &LayoutRects, key: &str) -> Option<[f32; 4]> {
    let slot = SEEN_RECT_FALLBACK.get()?;
    if !std::ptr::eq(slot.rects, Rc::as_ptr(&rects.rects)) {
        return None;
    }
    struct Restore(FallbackSlot);
    impl Drop for Restore {
        fn drop(&mut self) { SEEN_RECT_FALLBACK.set(Some(self.0)); }
    }
    SEEN_RECT_FALLBACK.set(None);
    let _restore = Restore(slot);
    // SAFETY: `slot` was installed by an active `with_seen_rect_fallback` call on this thread whose
    // `lookup` borrow remains valid for shared access until its `Guard::drop` runs.
    unsafe { (slot.lookup)(slot.ctx, key) }
}

/// The rect `rects` holds for an encoded layout-read `key`, when the view read it.
#[doc(hidden)] pub fn seen_rect(rects: &LayoutRects, key: &str) -> Option<[f32; 4]> {
    if let Some(field_key) = field_selection_bounds_read_key(key) {
        return seen_field_selection_bounds_for(rects, field_key);
    }
    if let Some(rect) = rects.get(key) {
        return *rect;
    }
    fallback_rect(rects, key)
}

/// The resolved anchor placement `rects` holds for `key`, when the view read it.
#[doc(hidden)] pub fn seen_placement(rects: &LayoutRects, key: &str) -> Option<(crate::Side, crate::Align)> {
    rects.placements.get(key).copied().flatten()
}

impl cx::CxCore {
    #[cfg_attr(debug_assertions, track_caller)]
    #[doc(hidden)] pub fn layout(&self, key: &str) -> Option<[f32; 4]> {
        let key = encode_user_key(key);
        let key = key.as_ref();
        note_read_at(&mut self.layout_reads.borrow_mut(), key, None, debug_caller());
        let rect = seen_rect(&self.layout, key);
        crate::memo::read_layout(key, rect);
        rect
    }

    #[cfg_attr(debug_assertions, track_caller)]
    #[doc(hidden)] pub fn layout_with<T: PartialEq + 'static>(&self, key: &str, f: impl Fn([f32; 4]) -> T + 'static) -> Option<T> {
        let key = encode_user_key(key);
        let key = key.as_ref();
        let rect = seen_rect(&self.layout, key);
        let value = rect.map(&f);
        let same = Same::new(f);
        crate::memo::read_layout_with(key, &same, rect);
        note_read_at(&mut self.layout_reads.borrow_mut(), key, Some(same), debug_caller());
        value
    }

    #[cfg_attr(debug_assertions, track_caller)]
    #[doc(hidden)] pub fn layout_size(&self, key: &str) -> Option<[f32; 2]> {
        self.layout_with(key, size)
    }

    #[cfg_attr(debug_assertions, track_caller)]
    #[doc(hidden)] pub fn window_layout(&self, key: &str) -> Option<[f32; 4]> {
        self.layout(&window_key(key))
    }

    #[cfg_attr(debug_assertions, track_caller)]
    #[doc(hidden)] pub fn window_layout_with<T: PartialEq + 'static>(&self, key: &str, f: impl Fn([f32; 4]) -> T + 'static) -> Option<T> {
        self.layout_with(&window_key(key), f)
    }

    #[cfg_attr(debug_assertions, track_caller)]
    #[doc(hidden)] pub fn layout_in(&self, scope: &str, key: &str) -> Option<[f32; 4]> {
        self.layout(&scoped_key(scope, key))
    }

    #[cfg_attr(debug_assertions, track_caller)]
    #[doc(hidden)] pub fn layout_in_with<T: PartialEq + 'static>(&self, scope: &str, key: &str, f: impl Fn([f32; 4]) -> T + 'static) -> Option<T> {
        self.layout_with(&scoped_key(scope, key), f)
    }

    #[cfg_attr(debug_assertions, track_caller)]
    #[doc(hidden)] pub fn layout_size_in(&self, scope: &str, key: &str) -> Option<[f32; 2]> {
        self.layout_with(&scoped_key(scope, key), size)
    }

    #[cfg_attr(debug_assertions, track_caller)]
    #[doc(hidden)] pub fn window_layout_in(&self, scope: &str, key: &str) -> Option<[f32; 4]> {
        self.layout(&window_key(&scoped_key(scope, key)))
    }

    #[cfg_attr(debug_assertions, track_caller)]
    #[doc(hidden)] pub fn window_layout_in_with<T: PartialEq + 'static>(&self, scope: &str, key: &str, f: impl Fn([f32; 4]) -> T + 'static) -> Option<T> {
        self.layout_with(&window_key(&scoped_key(scope, key)), f)
    }

    #[cfg_attr(debug_assertions, track_caller)]
    #[doc(hidden)] pub fn anchor_placement(&self, key: &str) -> Option<(crate::Side, crate::Align)> {
        note_read_at(&mut self.layout_reads.borrow_mut(), &anchor_key(key), None, debug_caller());
        let placement = seen_placement(&self.layout, key);
        crate::memo::read_anchor_placement(key, placement);
        placement
    }
}

/// The layout-read key a window-position read of `key` is noted under.
#[doc(hidden)] pub fn window_key(key: &str) -> String {
    format!("{WINDOW}{key}")
}

/// The element key a window-position read's key stands for, or `None` for an unscrolled read.
#[cfg(debug_assertions)]
#[doc(hidden)] pub fn window_read_key(key: &str) -> Option<&str> {
    key.strip_prefix(WINDOW)
}

/// The layout-read key an [`Cx::anchor_placement`] read of `key` is noted under.
#[doc(hidden)] pub fn anchor_key(key: &str) -> String {
    format!("{ANCHOR}{key}")
}

/// The element key an anchor-placement read's key stands for, or `None` for another read.
#[cfg(debug_assertions)]
#[doc(hidden)] pub fn anchor_read_key(key: &str) -> Option<&str> {
    key.strip_prefix(ANCHOR)
}

/// The layout-read key a read of `key` inside the element keyed `scope` is noted under.
#[doc(hidden)] pub fn scoped_key(scope: &str, key: &str) -> String {
    format!("{SCOPE}{scope}{SCOPE_SEP}{key}")
}

/// Splits a scoped layout-read key (after stripping [`WINDOW`]) into `(Some(scope), key)`,
/// or `(None, key)` for an unscoped read.
#[doc(hidden)] pub fn split_scoped_key(key: &str) -> (Option<&str>, &str) {
    match key.strip_prefix(SCOPE).and_then(|rest| rest.split_once(SCOPE_SEP)) {
        Some((scope, target)) => (Some(scope), target),
        None => (None, key),
    }
}

/// Prefix escaping a user-supplied layout key that starts with [`LITERAL`] or the internal
/// `field_selection_bounds` sentinel so user element keys never collide with or trigger
/// `Cx::field_selection_bounds` reads while keeping `LayoutRects` and `Read` unchanged.
const LITERAL: &str = "\u{1}literal:";

pub(crate) fn encode_user_key(key: &str) -> std::borrow::Cow<'_, str> {
    if key.starts_with(LITERAL) || field_selection_bounds_read_key(key).is_some() {
        std::borrow::Cow::Owned([LITERAL, key].concat())
    } else {
        std::borrow::Cow::Borrowed(key)
    }
}

/// Strips one [`LITERAL`] escape prefix added for a bare user-supplied layout key.
#[doc(hidden)] pub fn decode_user_key(key: &str) -> &str {
    key.strip_prefix(LITERAL).unwrap_or(key)
}

/// Strips any [`WINDOW`] / [`ANCHOR`] prefix from an encoded layout-read key, splits any
/// [`SCOPE`] wrapper into `(scope, target_key)`, and unescapes bare [`LITERAL`] user keys.
#[doc(hidden)] pub fn unwrap_key(key: &str) -> (Option<&str>, &str) {
    if let Some(bare) = key.strip_prefix(WINDOW).or_else(|| key.strip_prefix(ANCHOR)) {
        split_scoped_key(bare)
    } else {
        let (scope, target) = split_scoped_key(key);
        let target = if scope.is_some() { target } else { decode_user_key(target) };
        (scope, target)
    }
}

/// Parses an encoded layout-read `key` into `(scope, target_key, scrolled)`, returning `None` for
/// non-element sentinel keys (`SELECTION`, `TOUCH_SELECTION`, `ANCHOR`, and field-selection keys).
#[doc(hidden)] pub fn parse_layout_key(key: &str) -> Option<(Option<&str>, &str, bool)> {
    if key == SELECTION || key == TOUCH_SELECTION || key.starts_with(ANCHOR) || is_field_selection_read_key(key) {
        return None;
    }
    if let Some(rest) = key.strip_prefix(WINDOW) {
        let (scope, key) = split_scoped_key(rest);
        Some((scope, key, true))
    } else {
        let (scope, key) = split_scoped_key(key);
        Some((scope, if scope.is_some() { key } else { decode_user_key(key) }, false))
    }
}

/// The prefix of a window-position read's key, which no element key starts with.
#[doc(hidden)] pub const WINDOW: &str = "\u{1}window:";
/// The prefix of a subtree-scoped read's key, which no element key starts with.
const SCOPE: &str = "\u{1}scope:";
/// Separator between the scope and target key in a scoped read's key.
const SCOPE_SEP: char = '\u{2}';
/// The prefix of an anchor-placement read's key, which no element key starts with.
#[doc(hidden)] pub const ANCHOR: &str = "\u{1}anchor:";

/// `[w, h]` of `rect`.
#[doc(hidden)] pub fn size(rect: [f32; 4]) -> [f32; 2] {
    [rect[2], rect[3]]
}

/// Whether a whole-rect read counts `a` to `b` as a move: an edge moved past [`MOVED`], or
/// the element appeared or went.
#[doc(hidden)] pub fn moved(a: Option<[f32; 4]>, b: Option<[f32; 4]>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a.iter().zip(b).any(|(x, y)| (x - y).abs() > MOVED),
        (None, None) => false,
        _ => true,
    }
}

#[cfg(debug_assertions)]
#[inline(always)]
#[track_caller]
pub(super) fn debug_caller() -> Option<&'static std::panic::Location<'static>> {
    Some(std::panic::Location::caller())
}

#[cfg(not(debug_assertions))]
#[inline(always)]
pub(super) fn debug_caller() -> Option<&'static std::panic::Location<'static>> {
    None
}
