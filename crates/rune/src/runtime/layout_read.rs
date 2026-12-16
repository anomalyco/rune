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
use std::rc::Rc;

use super::*;

mod cx_reads;
pub(in crate::runtime) mod reports;
mod resolve;
#[path = "selection/rects.rs"]
mod selection_rects;
pub(crate) use selection_rects::{
    FieldSelection, FieldSelectionCache, SELECTION, SelectedRange, boxes_moved,
    field_selection_key, field_selection_of, field_selection_read_key,
};
pub(crate) use selection::touch_ui::{TOUCH_SELECTION, touch_selection_moved};

/// Extra measurements one commit may take while a read moves.
pub(super) const PASSES: usize = 2;
/// Commits in a row that layout feedback alone may cause.
const ECHOES: u32 = 4;

/// Whether layout feedback may still cause a commit (see the module docs). Commits that only
/// layout reads or `on_layout` caused count up; past [`ECHOES`] in a row they stop causing
/// commits until anything else commits or a scroll moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Feedback {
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
pub(super) enum FeedbackEvent {
    /// A commit: layout reads or `on_layout` caused it (`feedback`), and whether something else
    /// did too.
    Commit { feedback: bool, other: bool },
    /// A scroll, or the window moving, reopened feedback.
    Reopened,
}

impl Feedback {
    /// The state after `event`.
    pub(in crate::runtime) fn step(self, event: FeedbackEvent) -> Feedback {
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
    pub(in crate::runtime) fn open(self) -> bool { matches!(self, Feedback::Open { .. }) }
}
/// A rect counts as moved when an edge moves more than this (points).
const MOVED: f32 = 0.5;

type SameFn = dyn Fn([f32; 4], [f32; 4]) -> bool;

/// Whether two rects give a `Cx::layout_with` read's function the same value.
#[derive(Clone)]
pub(crate) enum Same {
    /// A function that captures nothing (`layout_size`'s, say): no allocation, and two reads
    /// with the same function are one dependency.
    Static(&'static SameFn, TypeId),
    /// One that captures something.
    Shared(Rc<SameFn>),
}

impl Same {
    pub(crate) fn new<T: PartialEq, F: Fn([f32; 4]) -> T + 'static>(f: F) -> Same {
        let same = move |a: [f32; 4], b: [f32; 4]| f(a) == f(b);
        if std::mem::size_of_val(&same) == 0 {
            // Leaking a zero-sized value allocates and leaks nothing.
            Same::Static(Box::leak(Box::new(same)), TypeId::of::<F>())
        } else {
            Same::Shared(Rc::new(same))
        }
    }

    /// Whether `a` and `b` give the function the same value.
    pub(crate) fn holds(&self, a: [f32; 4], b: [f32; 4]) -> bool {
        match self {
            Same::Static(f, _) => f(a, b),
            Same::Shared(f) => f(a, b),
        }
    }

    /// Whether `self` and `other` are the same function.
    pub(crate) fn is(&self, other: &Same) -> bool {
        match (self, other) {
            (Same::Static(_, a), Same::Static(_, b)) => a == b,
            (Same::Shared(a), Same::Shared(b)) => Rc::ptr_eq(a, b),
            _ => false,
        }
    }

    /// Whether the function's value differs between rects `a` and `b`; an element appearing or
    /// going counts.
    pub(crate) fn moved(&self, a: Option<[f32; 4]>, b: Option<[f32; 4]>) -> bool {
        match (a, b) {
            (Some(a), Some(b)) => !self.holds(a, b),
            (a, b) => a.is_some() != b.is_some(),
        }
    }
}

/// One layout read a view made: the element's key, and what of its rect the view depends on.
#[derive(Clone)]
pub(crate) struct LayoutRead {
    pub(crate) key: String,
    /// The `layout_with` function's check, or `None` for the whole rect (`Cx::layout`).
    pub(crate) same: Option<Same>,
    /// Where the view called the `Cx` read, for the debug scroll-commit warning.
    pub(crate) at: Option<&'static std::panic::Location<'static>>,
}

impl LayoutRead {
    fn moved(&self, a: Option<[f32; 4]>, b: Option<[f32; 4]>) -> bool {
        match &self.same {
            None => moved(a, b),
            Some(same) => same.moved(a, b),
        }
    }
}

/// The layout reads a view made.
pub(crate) type LayoutReads = Vec<LayoutRead>;

/// Counts a read of `key` in `reads`, once per kind: a whole-rect read once, and each
/// `layout_with` function once. A whole-rect read doesn't cover a function's read, since it
/// ignores changes a function may see (a 0.4 pt resize, say).
pub(crate) fn note_read(reads: &mut LayoutReads, key: &str, same: Option<Same>) {
    note_read_at(reads, key, same, None);
}

/// [`note_read`] of a read made at `at`.
pub(crate) fn note_read_at(reads: &mut LayoutReads, key: &str, same: Option<Same>, at: Option<&'static std::panic::Location<'static>>) {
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
pub(crate) struct LayoutRects {
    rects: Rc<HashMap<String, Option<[f32; 4]>>>,
    pub(crate) placements: Rc<HashMap<String, Option<(crate::Side, crate::Align)>>>,
    pub(crate) selection: Rc<[[f32; 4]]>,
    pub(crate) field_selection: FieldSelection,
    pub(crate) touch_selection: Option<Rc<crate::TouchSelectionSnapshot>>,
}

impl std::ops::Deref for LayoutRects {
    type Target = HashMap<String, Option<[f32; 4]>>;
    fn deref(&self) -> &Self::Target { &self.rects }
}

impl std::ops::DerefMut for LayoutRects {
    fn deref_mut(&mut self) -> &mut Self::Target { Rc::make_mut(&mut self.rects) }
}

/// Maximum retained cold `LayoutSeen` rect entries across inactive tabs.
pub(crate) const COLD_LAYOUT_RECTS_CAP: usize = 256;
/// Maximum retained cold `LayoutSeen` anchor placement entries across inactive tabs.
pub(crate) const COLD_LAYOUT_PLACEMENTS_CAP: usize = 64;

/// Viewport and scale at which retained cold layout coordinates were settled.
#[derive(Clone, Copy, Debug, PartialEq)]
struct ColdLayoutEnv {
    viewport: (f32, f32),
    scale: f32,
}

/// Clock stamp of a cold `LayoutSeen` entry for `TrimUnused` age expiry.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ColdStamp {
    /// Transitioned to cold during settle; awaiting the end-of-commit clock stamp.
    Pending,
    /// Stamped with a finite `RuntimeCore::memo_cold_clock()` reading (seconds).
    At(f64),
    /// Stamped with a non-finite reading: never age-expires (still bounded by LRU cap,
    /// `rest()`, `clear_memo()`, and viewport/scale changes).
    Unstamped,
}

impl ColdStamp {
    #[inline]
    fn from_clock(now_s: f64) -> Self {
        if now_s.is_finite() {
            Self::At(now_s)
        } else {
            Self::Unstamped
        }
    }
}

/// Explicit retention lifecycle for a cached `LayoutSeen` rect or anchor placement.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum RetentionPhase {
    /// Read in the most recently settled commit.
    Live,
    /// Not read in the latest commit; retained across tab switches until aged out or LRU-evicted.
    Cold {
        stamp: ColdStamp,
    },
}

impl RetentionPhase {
    #[inline]
    const fn new_cold() -> Self {
        Self::Cold {
            stamp: ColdStamp::Pending,
        }
    }

    #[inline]
    const fn is_cold(self) -> bool {
        matches!(self, Self::Cold { .. })
    }
}

/// Per-key retention metadata for a `LayoutSeen` rect or anchor placement.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct LayoutKeyRetention {
    /// Monotonic settle sequence (`LayoutSeen::settle_seq`) when this key was last read live.
    pub(crate) last_read_commit: u64,
    pub(crate) phase: RetentionPhase,
}

/// The last view's layout reads, what each key resolved to, and bounded cold entries retained
/// across tab switches so resident tabs see their last settled rects on Pass 1.
#[derive(Default)]
pub(crate) struct LayoutSeen {
    pub(crate) rects: LayoutRects,
    pub(super) reads: LayoutReads,
    rect_retention: HashMap<String, LayoutKeyRetention>,
    placement_retention: HashMap<String, LayoutKeyRetention>,
    settle_seq: u64,
    settled_env: Option<ColdLayoutEnv>,
    /// Cached unclipped selection rectangles for the active watched text field (no layout `Rc` held).
    pub(super) field_selection_cache: std::cell::RefCell<Option<FieldSelectionCache>>,
    /// Whether `rects` are the last launch's, for the first view (`layout_seed`).
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) seeded: super::layout_seed::Seeded,
}

impl LayoutSeen {
    pub(crate) fn is_empty(&self) -> bool {
        self.reads.is_empty()
    }
}

/// The rect `rects` holds for `key`, when the view read it.
pub(crate) fn seen_rect(rects: &LayoutRects, key: &str) -> Option<[f32; 4]> {
    rects.get(key).copied().flatten()
}

/// The resolved anchor placement `rects` holds for `key`, when the view read it.
pub(crate) fn seen_placement(rects: &LayoutRects, key: &str) -> Option<(crate::Side, crate::Align)> {
    rects.placements.get(key).copied().flatten()
}

impl cx::CxCore {
    #[track_caller]
    pub(crate) fn layout(&self, key: &str) -> Option<[f32; 4]> {
        note_read_at(&mut self.layout_reads.borrow_mut(), key, None, Some(std::panic::Location::caller()));
        let rect = seen_rect(&self.layout, key);
        crate::memo::read_layout(key, rect);
        rect
    }

    #[track_caller]
    pub(crate) fn layout_with<T: PartialEq + 'static>(&self, key: &str, f: impl Fn([f32; 4]) -> T + 'static) -> Option<T> {
        let rect = seen_rect(&self.layout, key);
        let value = rect.map(&f);
        let same = Same::new(f);
        crate::memo::read_layout_with(key, &same, rect);
        note_read_at(&mut self.layout_reads.borrow_mut(), key, Some(same), Some(std::panic::Location::caller()));
        value
    }

    #[track_caller]
    pub(crate) fn layout_size(&self, key: &str) -> Option<[f32; 2]> {
        self.layout_with(key, size)
    }

    #[track_caller]
    pub(crate) fn window_layout(&self, key: &str) -> Option<[f32; 4]> {
        self.layout(&window_key(key))
    }

    #[track_caller]
    pub(crate) fn window_layout_with<T: PartialEq + 'static>(&self, key: &str, f: impl Fn([f32; 4]) -> T + 'static) -> Option<T> {
        self.layout_with(&window_key(key), f)
    }

    #[track_caller]
    pub(crate) fn layout_in(&self, scope: &str, key: &str) -> Option<[f32; 4]> {
        self.layout(&scoped_key(scope, key))
    }

    #[track_caller]
    pub(crate) fn layout_in_with<T: PartialEq + 'static>(&self, scope: &str, key: &str, f: impl Fn([f32; 4]) -> T + 'static) -> Option<T> {
        self.layout_with(&scoped_key(scope, key), f)
    }

    #[track_caller]
    pub(crate) fn layout_size_in(&self, scope: &str, key: &str) -> Option<[f32; 2]> {
        self.layout_with(&scoped_key(scope, key), size)
    }

    #[track_caller]
    pub(crate) fn window_layout_in(&self, scope: &str, key: &str) -> Option<[f32; 4]> {
        self.layout(&window_key(&scoped_key(scope, key)))
    }

    #[track_caller]
    pub(crate) fn window_layout_in_with<T: PartialEq + 'static>(&self, scope: &str, key: &str, f: impl Fn([f32; 4]) -> T + 'static) -> Option<T> {
        self.layout_with(&window_key(&scoped_key(scope, key)), f)
    }

    #[track_caller]
    pub(crate) fn anchor_placement(&self, key: &str) -> Option<(crate::Side, crate::Align)> {
        note_read_at(&mut self.layout_reads.borrow_mut(), &anchor_key(key), None, Some(std::panic::Location::caller()));
        let placement = seen_placement(&self.layout, key);
        crate::memo::read_anchor_placement(key, placement);
        placement
    }
}

/// The layout-read key a window-position read of `key` is noted under.
pub(crate) fn window_key(key: &str) -> String {
    format!("{WINDOW}{key}")
}

/// The element key a window-position read's key stands for, or `None` for an unscrolled read.
#[cfg(debug_assertions)]
pub(crate) fn window_read_key(key: &str) -> Option<&str> {
    key.strip_prefix(WINDOW)
}

/// The layout-read key an [`Cx::anchor_placement`] read of `key` is noted under.
pub(crate) fn anchor_key(key: &str) -> String {
    format!("{ANCHOR}{key}")
}

/// The element key an anchor-placement read's key stands for, or `None` for another read.
#[cfg(debug_assertions)]
pub(crate) fn anchor_read_key(key: &str) -> Option<&str> {
    key.strip_prefix(ANCHOR)
}

/// The layout-read key a read of `key` inside the element keyed `scope` is noted under.
pub(crate) fn scoped_key(scope: &str, key: &str) -> String {
    format!("{SCOPE}{scope}{SCOPE_SEP}{key}")
}

/// Splits a scoped layout-read key (after stripping [`WINDOW`]) into `(Some(scope), key)`,
/// or `(None, key)` for an unscoped read.
pub(crate) fn split_scoped_key(key: &str) -> (Option<&str>, &str) {
    match key.strip_prefix(SCOPE).and_then(|rest| rest.split_once(SCOPE_SEP)) {
        Some((scope, target)) => (Some(scope), target),
        None => (None, key),
    }
}

/// Strips any [`WINDOW`] / [`ANCHOR`] prefix from an encoded layout-read key and splits any
/// [`SCOPE`] wrapper into `(scope, target_key)`.
pub(crate) fn unwrap_key(key: &str) -> (Option<&str>, &str) {
    let bare = key
        .strip_prefix(WINDOW)
        .or_else(|| key.strip_prefix(ANCHOR))
        .unwrap_or(key);
    split_scoped_key(bare)
}

/// The prefix of a window-position read's key, which no element key starts with.
const WINDOW: &str = "\u{1}window:";
/// The prefix of a subtree-scoped read's key, which no element key starts with.
const SCOPE: &str = "\u{1}scope:";
/// Separator between the scope and target key in a scoped read's key.
const SCOPE_SEP: char = '\u{2}';
/// The prefix of an anchor-placement read's key, which no element key starts with.
const ANCHOR: &str = "\u{1}anchor:";

/// `[w, h]` of `rect`.
pub(crate) fn size(rect: [f32; 4]) -> [f32; 2] {
    [rect[2], rect[3]]
}

/// Whether a whole-rect read counts `a` to `b` as a move: an edge moved past [`MOVED`], or
/// the element appeared or went.
pub(crate) fn moved(a: Option<[f32; 4]>, b: Option<[f32; 4]>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a.iter().zip(b).any(|(x, y)| (x - y).abs() > MOVED),
        (None, None) => false,
        _ => true,
    }
}

impl RuntimeCore {
    /// Whether layout feedback may still cause a commit (see the module docs).
    pub(super) fn layout_feedback_open(&self) -> bool {
        self.commit.feedback_open()
    }

    /// Counts a frame's commit toward [`ECHOES`]: `feedback` when layout reads or `on_layout`
    /// caused it, `other` when anything else did.
    pub(super) fn count_layout_echo(&mut self, feedback: bool, other: bool) {
        let event = if other || self.scrolling() { FeedbackEvent::Reopened } else { FeedbackEvent::Commit { feedback, other } };
        self.commit.step_feedback(event);
    }

    /// A hand, momentum, an instant scroll or a glide moves a viewport.
    pub(crate) fn scrolling(&self) -> bool {
        self.scroll.scrolls.values().any(|st| st.direct() || st.moving())
    }

    /// Whether web GPU partial-damage planning should short-circuit to whole-frame rendering
    /// because any scroll viewport is actively moving or held by a touch scroll.
    ///
    /// Covers active touch pan/hold, wheel ease, momentum coast, glide/jump, and the final
    /// coast-landing snap tick while returning `false` on resting `ScrollMode::Pinned` viewports
    /// and expiring automatically on the next settled outer frame.
    #[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
    pub(crate) fn web_scroll_damage_active(&self) -> bool {
        let frame_id = self.frame.last_outer_frame_id();
        self.scrolling()
            || self.pointer.touch_scroll().is_some()
            || (frame_id != 0 && self.scroll.scroll_motion_frame == frame_id)
    }

    /// Whether any scroll viewport has ongoing scroll motion right now (active touch scroll,
    /// pending direct scroll, momentum coast, glide, or wheel ease). Unlike [`Self::scrolling`],
    /// this does not stay true from the one-step `hand.scrolling` latch after a scroll finishes
    /// and no later frame steps it.
    #[cfg_attr(not(any(target_arch = "wasm32", target_os = "android", target_os = "macos", all(feature = "accessibility", target_os = "ios"), test)), allow(dead_code))]
    pub(crate) fn a11y_scroll_active(&self) -> bool {
        self.pointer.touch_scroll().is_some()
            || self.scroll.scrolls.values().any(|st| {
                st.direct()
                    || st.coast().abs() > 1.0
                    || st.glide().is_some()
                    || st.mode.wheel().is_some()
                    || st.x.coast().abs() > 1.0
                    || st.x.carried()
                    || st.coast_elastic[0]
                    || st.coast_elastic[1]
            })
    }
}

#[cfg(test)]
mod tests;
#[cfg(all(test, feature = "text-edit", feature = "text-full"))]
mod field_selection_cache_tests;
