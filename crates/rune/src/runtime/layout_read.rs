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
use super::key_index::{self, KeyIndex};

pub(in crate::runtime) mod reports;
#[path = "selection/rects.rs"]
mod selection_rects;
pub(crate) use selection_rects::{
    FieldSelection, SELECTION, SelectedRange, boxes_moved, field_selection_key,
    field_selection_of, field_selection_read_key,
};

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
}

impl std::ops::Deref for LayoutRects {
    type Target = HashMap<String, Option<[f32; 4]>>;
    fn deref(&self) -> &Self::Target { &self.rects }
}

impl std::ops::DerefMut for LayoutRects {
    fn deref_mut(&mut self) -> &mut Self::Target { Rc::make_mut(&mut self.rects) }
}

/// The last view's layout reads, and what each key resolved to.
#[derive(Default)]
pub(crate) struct LayoutSeen {
    pub(crate) rects: LayoutRects,
    pub(super) reads: LayoutReads,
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

impl<S> Cx<S> {
    /// The laid-out rect `[x, y, w, h]` of the element keyed `key` (or named by a key path such
    /// as `"msg-42/body"`, as `Tx::fly_text` takes), or `None` when there is none. It is where
    /// layout puts the element, not a frame of its spring, in window points as if every scroll
    /// viewport it sits in were scrolled to the top-left: scrolling doesn't move it, so a read
    /// inside a scrolling list costs no view run per frame. Outside any scroll viewport that's
    /// where the window shows it. A view that needs where the element is in the window now,
    /// after scrolling (to float something outside the list over a row, say), reads
    /// [`Self::window_layout`] instead.
    ///
    /// Window points here are layout points: a visual transform on an ancestor, such as
    /// [`El::scale`](crate::El::scale), isn't applied, because layout keeps the unscaled size.
    /// Under a scaled ancestor, map a rect through that ancestor's scale and origin yourself.
    /// The same holds for every layout read, [`Self::selection_rects`], [`Self::caret`] and
    /// [`El::on_layout`](crate::El::on_layout).
    ///
    /// A view that reads it re-runs when that rect moves or resizes past half a point, in the
    /// commit that moved it. Reading an element the view itself resizes (its own size, say)
    /// settles: the commit re-runs the view at most twice more while the value moves, then
    /// keeps the last layout, and layout reads alone can't keep causing commits. A view whose
    /// output never reaches a fixed point gets a stale value rather than oscillating.
    ///
    /// A view that uses only part of the rect should read that part with [`Self::layout_size`]
    /// or [`Self::layout_with`], which don't re-run it while the part it uses holds.
    #[track_caller]
    #[inline(always)]
    pub fn layout(&self, key: &str) -> Option<[f32; 4]> {
        self.core.layout(key)
    }

    /// `f` of the rect [`Self::layout`] returns, re-running the view only when `f` of the new
    /// rect differs from `f` of the old one (or the element appears or goes). Prefer it to
    /// `layout` whenever the view needs something that changes less often than the rect:
    /// `layout_with("card", |r| r[2] >= 400.0)` re-runs on the resizes that cross the
    /// breakpoint, not on every resize. It settles on the first layout like `layout`, so the
    /// first frame already has the right value.
    ///
    /// `f` runs again on each later layout until the view re-runs, so keep it cheap and pure.
    /// A function item or a closure that captures nothing costs no more than `layout`, and
    /// reading it again in the same view counts once. A closure that captures something, or a
    /// `fn` pointer, isn't zero-sized: it costs an allocation per read, and each read counts
    /// (and is checked) separately, so keep those out of loops.
    #[track_caller]
    #[inline(always)]
    pub fn layout_with<T: PartialEq + 'static>(&self, key: &str, f: impl Fn([f32; 4]) -> T + 'static) -> Option<T> {
        self.core.layout_with(key, f)
    }

    /// `[w, h]` of the rect [`Self::layout`] returns: [`Self::layout_with`] the size. Prefer it
    /// whenever the view uses only the size: it re-runs when the width or height changes, not
    /// when the element only moves.
    #[track_caller]
    #[inline(always)]
    pub fn layout_size(&self, key: &str) -> Option<[f32; 2]> {
        self.core.layout_size(key)
    }

    /// [`Self::layout`] where the window shows the element now, after its viewports' scrolling.
    /// A view that reads it re-runs the next frame a scroll moves the element past half a
    /// point, so every frame of a scroll: read it only for what has to follow the scroll, and
    /// prefer [`Self::window_layout_with`] for a value that changes less often.
    #[track_caller]
    #[inline(always)]
    pub fn window_layout(&self, key: &str) -> Option<[f32; 4]> {
        self.core.window_layout(key)
    }

    /// [`Self::layout_with`] of the rect [`Self::window_layout`] returns:
    /// `window_layout_with("r1", |r| r[1] < 0.0)` re-runs a header on the frames row 1 scrolls
    /// past the top of the window, not on every frame of the scroll.
    #[track_caller]
    #[inline(always)]
    pub fn window_layout_with<T: PartialEq + 'static>(&self, key: &str, f: impl Fn([f32; 4]) -> T + 'static) -> Option<T> {
        self.core.window_layout_with(key, f)
    }

    /// [`Self::layout`] for the first element keyed `key` inside the element keyed `scope`, or
    /// `None` when `scope` is missing or contains no matching element. Mirrors
    /// [`Tx::scroll_into_view_in`](crate::Tx::scroll_into_view_in) when two subtrees reuse keys.
    #[track_caller]
    #[inline(always)]
    pub fn layout_in(&self, scope: &str, key: &str) -> Option<[f32; 4]> {
        self.core.layout_in(scope, key)
    }

    /// [`Self::layout_with`] for the first element keyed `key` inside the element keyed `scope`.
    #[track_caller]
    #[inline(always)]
    pub fn layout_in_with<T: PartialEq + 'static>(&self, scope: &str, key: &str, f: impl Fn([f32; 4]) -> T + 'static) -> Option<T> {
        self.core.layout_in_with(scope, key, f)
    }

    /// [`Self::layout_size`] for the first element keyed `key` inside the element keyed `scope`.
    #[track_caller]
    #[inline(always)]
    pub fn layout_size_in(&self, scope: &str, key: &str) -> Option<[f32; 2]> {
        self.core.layout_size_in(scope, key)
    }

    /// [`Self::window_layout`] for the first element keyed `key` inside the element keyed
    /// `scope`, after its viewports' scrolling.
    #[track_caller]
    #[inline(always)]
    pub fn window_layout_in(&self, scope: &str, key: &str) -> Option<[f32; 4]> {
        self.core.window_layout_in(scope, key)
    }

    /// [`Self::window_layout_with`] for the first element keyed `key` inside the element keyed
    /// `scope`, re-running the view only when `f` of that scoped element's rect changes.
    #[track_caller]
    #[inline(always)]
    pub fn window_layout_in_with<T: PartialEq + 'static>(&self, scope: &str, key: &str, f: impl Fn([f32; 4]) -> T + 'static) -> Option<T> {
        self.core.window_layout_in_with(scope, key, f)
    }

    /// The resolved `(Side, Align)` of the [`El::anchored`](crate::El::anchored) overlay keyed
    /// `key` (or named by a key path) after flip clamping, or `None` when no anchored overlay with
    /// that key is mounted or its anchor is unresolved. Follows Floating UI's resolved
    /// `placement`. In right-to-left subtrees, this is the physical side and alignment after
    /// mirroring and flipping.
    ///
    /// Participates in the same settle loop and `memo` invalidation as [`Self::layout_with`]:
    /// the view (or enclosing `memo`) re-runs only when the resolved `(Side, Align)` changes,
    /// never on scrolls or resizes that do not flip the overlay.
    ///
    /// ```no_run
    /// use rune::{Align, Cx, El, Side, col};
    /// fn view(_: &(), cx: &mut Cx<()>) -> El {
    ///     let submenu_side = cx.anchor_placement("parent-menu").map_or(Side::Right, |(s, _)| s);
    ///     col().key("submenu").w(120.0).h(80.0).anchored("item", submenu_side, Align::Start, 4.0)
    /// }
    /// ```
    #[track_caller]
    #[inline(always)]
    pub fn anchor_placement(&self, key: &str) -> Option<(crate::Side, crate::Align)> {
        self.core.anchor_placement(key)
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

impl types::TreeState {
    /// Node `i`'s unscrolled layout rect, under its own and its ancestors' static `El::scale`,
    /// `El::origin` and `El::rotate`.
    pub(super) fn static_layout(&self, i: usize) -> [f32; 4] {
        let t = self.nodes[i].target;
        let (k, turn) = std::iter::successors(Some(i), |&p| self.nodes[p].parent())
            .fold((1.0_f32, 0.0_f32), |(k, a), p| {
                let [ox, oy] = self.nodes[p].vis.origin.unwrap_or([0.5, 0.5]);
                let af = self.nodes[p].vis.cold.get().and_then(|c| c.affine.as_deref()).map_or(0.0, |t| {
                    let m = t.matrix.map_or(0.0, |m| m[0] + m[1] * 2.0 + m[2] * 3.0 + m[3] * 4.0 + m[4] * 5.0 + m[5] * 6.0);
                    (t.scale_xy[0] - 1.0) * 7.0 + (t.scale_xy[1] - 1.0) * 11.0 + t.skew_xy[0] * 13.0 + t.skew_xy[1] * 17.0 + m
                });
                let persp = self.nodes[p].vis.rotate_y * 19.0 + self.nodes[p].vis.perspective * 0.001;
                (k * self.nodes[p].static_scale * self.nodes[p].vis.uniform_scale_xy(), a + self.nodes[p].vis.rotate + af + persp + (ox - 0.5) + (oy - 0.5))
            });
        [t[0] * k + turn, t[1] * k + turn, (t[2] - t[0]) * k, (t[3] - t[1]) * k]
    }
}

impl RuntimeCore {
    /// Node `i`'s laid-out rect `[x, y, w, h]` in window points, after its viewports' scrolling.
    fn laid_out(&self, nodes: &[Node], i: usize) -> [f32; 4] {
        self.placed(nodes, i, true)
    }

    /// [`Self::laid_out`], or when not `scrolled`, where it would be with every viewport
    /// scrolled to its origin, which only a commit moves.
    pub(in crate::runtime) fn placed(&self, nodes: &[Node], i: usize, scrolled: bool) -> [f32; 4] {
        let unscrolled;
        let scrolls = if scrolled { &self.scroll.scrolls } else { unscrolled = HashMap::default(); &unscrolled };
        let t = nodes[i].target;
        let [mut sx, mut sy] = if scrolled {
            scrolled_delta_f64(nodes, scrolls, &self.commit.virtuals, i)
        } else {
            [0.0, virtual_layout_origin_between_in(nodes, &self.commit.virtuals, i, None)]
        };
        if let Some(anc) = std::iter::successors(Some(i), |&p| nodes[p].parent()).find(|&p| nodes[p].above.is_some())
            && let Some(a) = &nodes[anc].above
            && let Some(k) = anchor_index(nodes, anc, a)
        {
            let at = sticky::anchored_target(nodes, &self.tree.tables, scrolls, &self.commit.virtuals, k, self.viewport);
            let b = anchor::boundary_index(nodes, anc);
            let bounds = anchor::anchor_bounds(nodes, &self.tree.tables, scrolls, &self.commit.virtuals, b, self.viewport);
            let (w, h) = (nodes[anc].target[2] - nodes[anc].target[0], nodes[anc].target[3] - nodes[anc].target[1]);
            let (ax, ay, _, _) = anchor_position(a, at, (w, h), bounds);
            sx += f64::from(ax - nodes[anc].target[0]);
            sy += f64::from(ay - nodes[anc].target[1]);
        }
        // Layout's own size, not the edges' difference, which rounds differently where it sits.
        [(f64::from(t[0]) + sx) as f32, (f64::from(t[1]) + sy) as f32, nodes[i].local.w, nodes[i].local.h]
    }

    pub(super) fn layout_of(&self, nodes: &[Node], index: Option<&KeyIndex>, key: &str) -> Option<[f32; 4]> {
        if key == SELECTION || key.starts_with(ANCHOR) || field_selection_read_key(key).is_some() { return None; }
        let (key, scrolled) = key.strip_prefix(WINDOW).map_or((key, false), |key| (key, true));
        let (scope, key) = split_scoped_key(key);
        let first = match index {
            Some(index) => index.first_in(nodes, scope, key),
            None => key_index::scan_first_in(nodes, scope, key),
        };
        if let Some(i) = first {
            return Some(self.placed(nodes, i, scrolled));
        }
        let (i, [x0, y0, x1, y1]) = self.highlight_target_with(nodes, index, scope, key)?;
        let node_rect = self.placed(nodes, i, scrolled);
        let t = nodes[i].target;
        Some([node_rect[0] + (x0 - t[0]), node_rect[1] + (y0 - t[1]), x1 - x0, y1 - y0])
    }

    /// The resolved `(Side, Align)` of the anchored node named `key`; when `live_scroll` is true
    /// and a viewport is scrolled, re-evaluates against current scroll offsets so a scroll that
    /// flips the overlay wakes readers while a non-flipping scroll does not.
    fn anchor_placement_of(&self, nodes: &[Node], index: Option<&KeyIndex>, key: &str, live_scroll: bool) -> Option<(crate::Side, crate::Align)> {
        let i = match index {
            Some(index) => index.first(nodes, key),
            None => key_index::scan_first(nodes, key),
        }?;
        let n = &nodes[i];
        let placed = n.resolved_anchor?;
        if !live_scroll || self.scroll.scrolls.is_empty() {
            return Some(placed);
        }
        let a = n.above.as_ref()?;
        let j = anchor_index(nodes, i, a)?;
        let b = anchor::boundary_index(nodes, i);
        Some(anchor::resolved_placement(nodes, &self.tree.tables, &self.scroll.scrolls, &self.commit.virtuals, i, j, b, a, (n.local.w, n.local.h), self.viewport))
    }

    /// Checks `reads` (the last view's when `None`) against `nodes` (the current frame's when
    /// `None`), by what each read depends on. When one moved, or when `force`, the next view
    /// gets the current rects; otherwise it keeps what the reads last saw, so drift below a
    /// read's threshold adds up. Returns whether one moved.
    pub(super) fn layout_moved(&mut self, reads: Option<LayoutReads>, pass: Option<(&[Node], &[SelectedRange])>, force: bool) -> bool {
        let reads = reads.unwrap_or_else(|| std::mem::take(&mut self.commit.layout_seen.reads));
        #[cfg(debug_assertions)]
        let nodes_given = pass.is_some();
        // A pass's own nodes are seen once; the current nodes are seen again every frame.
        let own;
        let (nodes, index) = match pass {
            Some((nodes, _)) => {
                own = (reads.len() > key_index::SCAN_READS).then(|| KeyIndex::of(nodes));
                (nodes, own.as_ref())
            }
            None => {
                self.tree.prepare_key_index(self.commit.commit_gen(), reads.len());
                (&self.tree.nodes[..], self.tree.key_index_for(&self.tree.nodes, self.commit.commit_gen()))
            }
        };
        let now: Vec<Option<[f32; 4]>> = reads.iter().map(|r| self.layout_of(nodes, index, &r.key)).collect();
        let has_anchor = reads.iter().any(|r| r.key.starts_with(ANCHOR));
        let now_placements = has_anchor.then(|| {
            reads.iter()
                .map(|r| r.key.strip_prefix(ANCHOR).and_then(|k| self.anchor_placement_of(nodes, index, k, pass.is_none())))
                .collect::<Vec<_>>()
        });
        let boxes = reads.iter().any(|r| r.key == SELECTION).then(|| match pass {
            Some((nodes, ranges)) => self.selection_boxes_in(nodes, ranges),
            None => self.selection_boxes(),
        });
        let field_boxes = reads.iter().any(|r| field_selection_read_key(&r.key).is_some())
            .then(|| self.field_selection_boxes_in(nodes));
        // The first commit's layout, checking rects the last launch read (`layout_seed`).
        let seed = self.seed_unchecked();
        let rects = &mut self.commit.layout_seen.rects;
        let moved = reads.iter().enumerate().position(|(idx, r)| {
            if field_selection_read_key(&r.key).is_some() {
                false
            } else if let Some(k) = r.key.strip_prefix(ANCHOR) {
                let p = now_placements.as_ref().and_then(|v| v[idx]);
                seen_placement(rects, k) != p
            } else {
                let rect = now[idx];
                rects.get(&r.key).is_none_or(|old| r.moved(*old, rect))
            }
        });
        let field_moved = field_boxes.as_ref().is_some_and(|now_fs| {
            reads.iter().filter_map(|r| field_selection_read_key(&r.key)).any(|k| {
                boxes_moved(field_selection_of(&rects.field_selection, k), field_selection_of(now_fs, k))
            })
        });
        let changed = moved.is_some()
            || boxes.as_ref().is_some_and(|b| boxes_moved(&rects.selection, b))
            || field_moved;
        if seed && moved.is_some() {
            for (r, rect) in reads.iter().zip(&now) {
                if r.key.starts_with(ANCHOR) || field_selection_read_key(&r.key).is_some() { continue; }
                let seeded = rects.get(&r.key).copied();
                if seeded.is_none_or(|old| r.moved(old, *rect)) { super::layout_seed::log_moved(&r.key, seeded, *rect); }
            }
        }
        // The once-a-frame check names the read for the scroll warning.
        #[cfg(debug_assertions)]
        if !nodes_given && let Some(k) = moved { self.commit.watch.meter.read(&reads[k].key, reads[k].at); }
        if changed || force {
            if let Some(b) = boxes { rects.selection = b.into(); }
            if let Some(fs) = field_boxes { rects.field_selection = fs; }
            for (idx, (r, rect)) in reads.iter().zip(now).enumerate() {
                if field_selection_read_key(&r.key).is_some() { continue; }
                if let Some(k) = r.key.strip_prefix(ANCHOR) {
                    let p = now_placements.as_ref().and_then(|v| v[idx]);
                    if rects.placements.get(k).copied() != Some(p) {
                        let placements = Rc::make_mut(&mut rects.placements);
                        match placements.get_mut(k) {
                            Some(seen) => *seen = p,
                            None => { placements.insert(k.to_owned(), p); }
                        }
                    }
                } else {
                    match rects.get_mut(&r.key) {
                        Some(seen) => *seen = rect,
                        None => { rects.insert(r.key.clone(), rect); }
                    }
                }
            }
        }
        self.commit.layout_seen.reads = reads;
        if seed { self.seed_checked(!changed); }
        changed
    }

    /// Before a commit runs the view: what it is given for each key it read becomes the
    /// current rect, since it re-runs anyway.
    pub(super) fn refresh_layout_seen(&mut self) {
        let has_field_sel = self.commit.layout_seen.reads.iter().any(|r| field_selection_read_key(&r.key).is_some());
        let len = self.commit.layout_seen.rects.len() + self.commit.layout_seen.rects.placements.len();
        if len == 0 && !has_field_sel { return; }
        if len > 0 {
            self.tree.prepare_key_index(self.commit.commit_gen(), len);
            let index = self.tree.key_index_for(&self.tree.nodes, self.commit.commit_gen());
            let now: Vec<_> = self.commit.layout_seen.rects.keys().map(|k| self.layout_of(&self.tree.nodes, index, k)).collect();
            for (seen, rect) in self.commit.layout_seen.rects.values_mut().zip(now) { *seen = rect; }
            if !self.commit.layout_seen.rects.placements.is_empty() {
                let now_p: Vec<_> = self.commit.layout_seen.rects.placements.keys()
                    .map(|k| self.anchor_placement_of(&self.tree.nodes, index, k, true))
                    .collect();
                if self.commit.layout_seen.rects.placements.values().zip(&now_p).any(|(seen, p)| seen != p) {
                    for (seen, p) in Rc::make_mut(&mut self.commit.layout_seen.rects.placements).values_mut().zip(now_p) { *seen = p; }
                }
            }
            if self.commit.layout_seen.rects.contains_key(SELECTION) { self.commit.layout_seen.rects.selection = self.selection_boxes().into(); }
        }
        if has_field_sel {
            self.commit.layout_seen.rects.field_selection = self.field_selection_boxes_in(&self.tree.nodes);
        }
    }

    /// Once a frame: whether a layout read moved, so the view re-runs. Scrolling reopens
    /// feedback first, so the first scroll frame after feedback stopped still checks.
    pub(super) fn layout_reads_moved(&mut self) -> bool {
        if self.commit.layout_seen.is_empty() { return false; }
        if self.scrolling() { self.commit.step_feedback(FeedbackEvent::Reopened); }
        if self.selection_read_moved() || self.field_selection_read_moved() { self.commit.dirty = true; }
        self.layout_feedback_open() && self.layout_moved(None, None, false)
    }

    /// Re-measures `measured` while a layout read moved, at most [`PASSES`] times, then leaves
    /// the reads matching the final layout so a view that can't settle doesn't loop. Keys no
    /// pass read any more go only at the end, so one read behind a gate the next pass opens
    /// keeps its rect.
    pub(super) fn settle_layout_reads(&mut self, app: &dyn ViewDriver, mut measured: Measured, tx: &Tx) -> Measured {
        if measured.layout_reads.is_empty() {
            self.commit.layout_seen = LayoutSeen::default();
            return measured;
        }
        let mut settled = false;
        for _ in 0..PASSES {
            if !self.layout_moved(Some(std::mem::take(&mut measured.layout_reads)), Some((&measured.nodes, &measured.selection)), false) {
                settled = true;
                break;
            }
            self.discard_measured_for(measured, crate::memo::retained::RetainedFallbackReason::LayoutBoundsChanged);
            measured = self.measure(app, tx);
        }
        if !settled { self.layout_moved(Some(std::mem::take(&mut measured.layout_reads)), Some((&measured.nodes, &measured.selection)), true); }
        let LayoutSeen { rects, reads, .. } = &mut self.commit.layout_seen;
        rects.retain(|k, _| reads.iter().any(|r| r.key == *k));
        if rects.placements.keys().any(|k| !reads.iter().any(|r| r.key.strip_prefix(ANCHOR) == Some(k.as_str()))) {
            Rc::make_mut(&mut rects.placements).retain(|k, _| reads.iter().any(|r| r.key.strip_prefix(ANCHOR) == Some(k.as_str())));
        }
        if !rects.contains_key(SELECTION) { rects.selection = Rc::default(); }
        if !reads.iter().any(|r| field_selection_read_key(&r.key).is_some()) { rects.field_selection = None; }
        measured
    }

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
            })
    }
}

#[cfg(test)]
mod tests {
    use crate::{Env, Runtime, col, el};

    #[derive(Default)]
    struct S { screen: Vec<[f32; 4]>, local: Vec<[f32; 4]> }

    fn view(_: &S, _: &mut crate::Cx<S>) -> crate::El {
        col().w_full().h_full().padding(10.0).child(el().key("card").w(100.0).h(40.0)
            .on_layout(|s: &mut S, r| s.local.push(r))
            .on_screen_layout(|s: &mut S, r| s.screen.push(r)))
    }

    fn frames(rt: &mut Runtime<S>, n: usize) {
        for _ in 0..n { rt.frame(1.0 / 120.0); }
    }

    #[test]
    fn reads_of_one_key_count_once_per_function_and_once_for_the_whole_rect() {
        use super::{LayoutRead, Same, note_read, size};
        let mut reads: Vec<LayoutRead> = Vec::new();
        for _ in 0..3 { note_read(&mut reads, "a", Some(Same::new(size))); }
        assert!(matches!(reads[..], [LayoutRead { same: Some(Same::Static(..)), .. }]), "no allocation, one dependency");
        let top = 3.0;
        note_read(&mut reads, "a", Some(Same::new(move |r: [f32; 4]| r[1] < top)));
        assert!(matches!(reads[1].same, Some(Same::Shared(_))));
        note_read(&mut reads, "b", Some(Same::new(size)));
        note_read(&mut reads, "a", None);
        note_read(&mut reads, "a", Some(Same::new(size)));
        let kept: Vec<_> = reads.iter().map(|r| (r.key.as_str(), r.same.is_some())).collect();
        assert_eq!(kept, [("a", true), ("a", true), ("b", true), ("a", false)], "a whole-rect read keeps the value reads");
    }

    #[test]
    fn a_screen_rect_is_the_laid_out_rect_plus_the_window_origin() {
        let mut rt = Runtime::new(S::default(), view, (300.0, 200.0), Env::new(true, 2.0));
        assert!(!rt.set_window_origin((400.0, 250.0)), "nothing laid out yet");
        rt.frame(0.0);
        frames(&mut rt, 4);
        assert_eq!(rt.state.local, [[10.0, 10.0, 100.0, 40.0]]);
        assert_eq!(rt.state.screen, [[410.0, 260.0, 100.0, 40.0]], "first layout, origin added");
    }

    #[test]
    fn moving_the_window_reports_screen_rects_without_a_relayout() {
        let mut rt = Runtime::new(S::default(), view, (300.0, 200.0), Env::new(true, 2.0));
        rt.set_window_origin((400.0, 250.0));
        rt.frame(0.0);
        frames(&mut rt, 4);
        let commits = rt.stats.commits;

        // A move draws a frame that delivers the new rect; on_layout hears nothing.
        assert!(rt.set_window_origin((1700.0, -80.0)), "queued, so the host draws");
        frames(&mut rt, 2);
        assert_eq!(rt.state.screen.last(), Some(&[1710.0, -70.0, 100.0, 40.0]));
        assert_eq!(rt.state.local.len(), 1, "on_layout is window points: unmoved");

        // Below half a point it waits, and the drift adds up until it counts.
        assert!(!rt.set_window_origin((1700.3, -80.0)));
        assert!(rt.set_window_origin((1700.6, -80.0)));
        frames(&mut rt, 2);
        assert_eq!(rt.state.screen.len(), 3, "{:?}", rt.state.screen);
        assert!((rt.state.screen[2][0] - 1710.6).abs() < 1e-3, "{:?}", rt.state.screen);

        // A drag's moves between two frames deliver only the latest.
        rt.set_window_origin((1800.0, 0.0));
        rt.set_window_origin((1900.0, 0.0));
        frames(&mut rt, 2);
        assert_eq!(&rt.state.screen[3..], [[1910.0, 10.0, 100.0, 40.0]]);
        assert!(rt.stats.commits > commits, "handlers changed state");

        // Settled: nothing more runs.
        let (screen, commits) = (rt.state.screen.len(), rt.stats.commits);
        frames(&mut rt, 10);
        assert_eq!((rt.state.screen.len(), rt.stats.commits), (screen, commits));
    }

    #[test]
    fn a_window_move_with_no_screen_handler_asks_for_no_frame() {
        let mut rt = Runtime::new(S::default(), |_: &S, _: &mut crate::Cx<S>| {
            el().key("card").w(100.0).h(40.0).on_layout(|s: &mut S, r| s.local.push(r))
        }, (300.0, 200.0), Env::new(true, 2.0));
        rt.frame(0.0);
        frames(&mut rt, 2);
        assert!(!rt.set_window_origin((50.0, 50.0)));
        assert_eq!(rt.state.local.len(), 1);
    }
}
