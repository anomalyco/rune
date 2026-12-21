//! `Cx`'s layout reads for views: where layout puts an element, unscrolled or in the window,
//! and the resolved placement of an anchored overlay.
use crate::Cx;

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
    #[cfg_attr(debug_assertions, track_caller)]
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
    #[cfg_attr(debug_assertions, track_caller)]
    #[inline(always)]
    pub fn layout_with<T: PartialEq + 'static>(&self, key: &str, f: impl Fn([f32; 4]) -> T + 'static) -> Option<T> {
        self.core.layout_with(key, f)
    }

    /// `[w, h]` of the rect [`Self::layout`] returns: [`Self::layout_with`] the size. Prefer it
    /// whenever the view uses only the size: it re-runs when the width or height changes, not
    /// when the element only moves.
    #[cfg_attr(debug_assertions, track_caller)]
    #[inline(always)]
    pub fn layout_size(&self, key: &str) -> Option<[f32; 2]> {
        self.core.layout_size(key)
    }

    /// [`Self::layout`] where the window shows the element now, after its viewports' scrolling
    /// and any sticky positioning on the element or its ancestors.
    /// A view that reads it re-runs the next frame a scroll moves the element past half a
    /// point, so every frame of a scroll: read it only for what has to follow the scroll, and
    /// prefer [`Self::window_layout_with`] for a value that changes less often.
    #[cfg_attr(debug_assertions, track_caller)]
    #[inline(always)]
    pub fn window_layout(&self, key: &str) -> Option<[f32; 4]> {
        self.core.window_layout(key)
    }

    /// [`Self::layout_with`] of the rect [`Self::window_layout`] returns:
    /// `window_layout_with("r1", |r| r[1] < 0.0)` re-runs a header on the frames row 1 scrolls
    /// past the top of the window, not on every frame of the scroll.
    #[cfg_attr(debug_assertions, track_caller)]
    #[inline(always)]
    pub fn window_layout_with<T: PartialEq + 'static>(&self, key: &str, f: impl Fn([f32; 4]) -> T + 'static) -> Option<T> {
        self.core.window_layout_with(key, f)
    }

    /// [`Self::layout`] for the first element keyed `key` inside the element keyed `scope`, or
    /// `None` when `scope` is missing or contains no matching element. Mirrors
    /// [`Tx::scroll_into_view_in`](crate::Tx::scroll_into_view_in) when two subtrees reuse keys.
    #[cfg_attr(debug_assertions, track_caller)]
    #[inline(always)]
    pub fn layout_in(&self, scope: &str, key: &str) -> Option<[f32; 4]> {
        self.core.layout_in(scope, key)
    }

    /// [`Self::layout_with`] for the first element keyed `key` inside the element keyed `scope`.
    #[cfg_attr(debug_assertions, track_caller)]
    #[inline(always)]
    pub fn layout_in_with<T: PartialEq + 'static>(&self, scope: &str, key: &str, f: impl Fn([f32; 4]) -> T + 'static) -> Option<T> {
        self.core.layout_in_with(scope, key, f)
    }

    /// [`Self::layout_size`] for the first element keyed `key` inside the element keyed `scope`.
    #[cfg_attr(debug_assertions, track_caller)]
    #[inline(always)]
    pub fn layout_size_in(&self, scope: &str, key: &str) -> Option<[f32; 2]> {
        self.core.layout_size_in(scope, key)
    }

    /// [`Self::window_layout`] for the first element keyed `key` inside the element keyed
    /// `scope`, after its viewports' scrolling and sticky positioning.
    #[cfg_attr(debug_assertions, track_caller)]
    #[inline(always)]
    pub fn window_layout_in(&self, scope: &str, key: &str) -> Option<[f32; 4]> {
        self.core.window_layout_in(scope, key)
    }

    /// [`Self::window_layout_with`] for the first element keyed `key` inside the element keyed
    /// `scope`, re-running the view only when `f` of that scoped element's rect changes.
    #[cfg_attr(debug_assertions, track_caller)]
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
    #[cfg_attr(debug_assertions, track_caller)]
    #[inline(always)]
    pub fn anchor_placement(&self, key: &str) -> Option<(crate::Side, crate::Align)> {
        self.core.anchor_placement(key)
    }
}
