//! Following where an element is: `El::on_layout` and `El::on_screen_layout` with its laid-out
//! rect, `El::on_drawn_layout` with where a frame drew it, and on a scroll viewport
//! `El::on_scroll_offset` with its offset in the frame that draws it. The runtime side is in
//! `runtime/layout_read.rs` and `runtime/scroll/watch.rs`.
use std::rc::Rc;

use crate::states::{StateAccess, downcast};
use crate::{El, Tx};
mod bounds;
mod scroll_end;
pub use bounds::{LayoutBound, LayoutBounds, LayoutBoundsFn};
pub use scroll_end::ScrollPhase;

/// What moved a scroll viewport's offset in the frame reported to [`El::on_scroll_offset`].
///
/// When more than one cause moves a viewport in the same frame, the highest-priority source wins:
/// [`Direct`](Self::Direct) > [`Momentum`](Self::Momentum) > [`EdgeReturn`](Self::EdgeReturn) >
/// [`Programmatic`](Self::Programmatic) > [`None`](Self::None).
///
/// ```
/// use rune::{El, ScrollPos, ScrollSource, ScrollSpec, col};
///
/// let _list: El = col()
///     .scroll(ScrollSpec::default())
///     .on_scroll_offset(|pos: ScrollPos| {
///         if pos.source == ScrollSource::Direct && pos.offset[1] < -40.0 {
///             // Deliberate pull past the top edge, not elastic edge return after release.
///         }
///     });
/// ```
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScrollSource {
    /// No scroll motion occurred this frame (for example, initial layout, resize, or a rebuilt handler).
    #[default]
    None,
    /// Direct user input: touch drag, wheel or trackpad scroll, wheel notch ease, scroll keys,
    /// middle-click autoscroll, selection edge-scroll, or scroll-bar drag.
    Direct,
    /// Post-release momentum coasting inside `[0, max]`, including trackpad momentum phases and
    /// touch or programmatic flings.
    Momentum,
    /// Elastic rubber-band spring returning from overscroll outside `[0, max]` back to the nearest
    /// boundary after a touch release.
    EdgeReturn,
    /// App- or layout-driven motion: `Tx::scroll_*` requests (instant jumps, glides, reveals,
    /// paging), `stick_bottom` following content growth, `El::scroll_anchor` / `Tx::keep_on_screen`
    /// compensation, and caret follow.
    Programmatic,
}

/// Where a scroll viewport is scrolled to, for [`El::on_scroll_offset`]: `offset` points from
/// the top-left of its content, `[x, y]`, out of the `max` it can scroll on each axis, in a
/// viewport `viewport` points wide and tall. `drawn` is the size the frame draws the viewport
/// at: `viewport` at rest, and where its size has got to while a layout spring resizes it, so
/// the handler hears every frame of that. `direction` is the way the viewport runs
/// ([`El::dir`]), `Ltr` or `Rtl`: a right-to-left one starts at its right edge, and its scroll bar
/// sits on its left, as a browser puts a `dir="rtl"` box's. `source` identifies what moved
/// `offset` this frame ([`ScrollSource`]).
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ScrollPos {
    pub offset: [f32; 2],
    pub max: [f32; 2],
    pub viewport: [f32; 2],
    pub drawn: [f32; 2],
    pub direction: crate::Direction,
    pub source: ScrollSource,
    /// Destination `[x, y]` of an active glide or notched wheel ease, or the projected rest
    /// offset of a Rune-owned momentum coast or edge return (idle axis uses current offset);
    /// `None` at rest, while tracking, or during host-driven/custom-physics momentum.
    pub target: Option<[f32; 2]>,
    /// Signed offset velocity `d(offset)/dt` in logical points per second (`[vx, vy]`).
    pub velocity: [f32; 2],
    /// Current motion or gesture phase of the viewport.
    pub phase: ScrollPhase,
    /// Whether a [`Tx::hold_key_at`] anchor is currently active on this viewport.
    pub held: bool,
}

/// Configuration for [`El::on_intersection`] and [`El::on_intersection_any`], modeled on the web
/// `IntersectionObserver` options.
///
/// Defaults to observing against the outer window viewport (`root: None`), zero margin
/// (`root_margin: [0.0; 4]`), and a single threshold (`thresholds: vec![0.0]`, firing as soon as
/// the element intersects and again when it leaves, including zero-area sentinels such as
/// `el().w_full().h(0.0)`).
///
/// ```
/// use rune::{El, IntersectionEntry, IntersectionSpec, ScrollSpec, Tx, col, el};
///
/// let spec = IntersectionSpec::new()
///     .root("feed/scroller")
///     .root_margin([0.0, 0.0, 200.0, 0.0])
///     .thresholds(&[0.0, 0.5, 1.0]);
///
/// let _sentinel: El = col().key("feed").child(
///     col().key("scroller").scroll(ScrollSpec::default()).child(
///         el().w_full().h(0.0).on_intersection_any(spec, |entry: IntersectionEntry, tx: &mut Tx| {
///             if entry.is_intersecting && entry.intersection_ratio >= 0.5 {
///                 tx.live_only();
///             }
///         }),
///     ),
/// );
/// ```
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq)]
pub struct IntersectionSpec {
    /// Optional key, key path (such as `"pane/scroller"`), or full element path naming an
    /// ancestor container to observe against instead of the outer window viewport.
    ///
    /// When `None`, intersection is measured against the window viewport after intersecting
    /// composed ancestor scroll/clip bounds. When `Some`, the nearest matching ancestor's drawn
    /// rect (expanded or inset by [`Self::root_margin`]) is used as the root, clipped only by
    /// clipping ancestors strictly between that root and this element so positive margins can
    /// expand past the root's own clip for lookahead prefetch.
    pub root: Option<String>,
    /// Per-side expansion around the root rect as `[top, right, bottom, left]` in window points.
    /// Positive values expand outward (prefetch/lookahead); negative values shrink inward.
    /// Non-finite components are treated as `0.0`.
    pub root_margin: [f32; 4],
    /// Ratio thresholds in `0.0..=1.0` that trigger a callback when crossed in either direction.
    /// Normalized when attached: non-finite entries are dropped, values are clamped to
    /// `0.0..=1.0`, sorted ascending, deduplicated, and an empty list defaults to `[0.0]`.
    pub thresholds: Vec<f32>,
}

impl Default for IntersectionSpec {
    fn default() -> Self {
        Self {
            root: None,
            root_margin: [0.0; 4],
            thresholds: vec![0.0],
        }
    }
}

impl IntersectionSpec {
    /// Creates a default [`IntersectionSpec`] (window root, zero margin, threshold `[0.0]`).
    #[inline]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the ancestor container selector (key, key path, or full element path) used as the
    /// observation root instead of the outer window viewport.
    #[inline]
    pub fn root(self, root: impl Into<String>) -> Self {
        self.root_inner(root.into())
    }

    #[inline(never)]
    fn root_inner(mut self, root: String) -> Self {
        self.root = Some(root);
        self
    }

    /// Sets per-side `[top, right, bottom, left]` root margin in window points.
    /// Positive values expand the root outward; negative values shrink it inward.
    pub fn root_margin(mut self, margin: [f32; 4]) -> Self {
        self.root_margin = normalize_margin(margin);
        self
    }

    /// Sets a uniform root margin on all four sides in window points.
    pub fn root_margin_all(self, margin: f32) -> Self {
        self.root_margin([margin; 4])
    }

    /// Sets a single ratio threshold in `0.0..=1.0`.
    pub fn threshold(self, threshold: f32) -> Self {
        self.thresholds(&[threshold])
    }

    /// Sets multiple ratio thresholds in `0.0..=1.0` (clamped, sorted ascending, deduplicated;
    /// falls back to `[0.0]` when empty or containing only non-finite values).
    pub fn thresholds(mut self, thresholds: &[f32]) -> Self {
        self.thresholds = normalize_thresholds(thresholds);
        self
    }

    #[doc(hidden)] pub fn into_observer(self, handler: IntersectionFn) -> crate::el::IntersectionObserver {
        let thresholds = normalize_thresholds(&self.thresholds);
        crate::el::IntersectionObserver {
            root: self.root.map(Rc::from),
            root_margin: normalize_margin(self.root_margin),
            thresholds: Rc::from(thresholds),
            handler,
        }
    }
}

/// Snapshot passed to [`El::on_intersection`] and [`El::on_intersection_any`] whenever an
/// element crosses one of its configured [`IntersectionSpec::thresholds`].
///
/// All rects are `[x, y, w, h]` in window points, after subtracting any
/// [`App::web_document`](crate::App::web_document) page scroll offset.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct IntersectionEntry {
    /// Whether the element currently intersects the effective root (and any clipping ancestors
    /// inside that root) with non-zero effective opacity. Zero-area sentinels (`w == 0.0` or
    /// `h == 0.0`) intersect when their line or point lies within the clipped root rect.
    pub is_intersecting: bool,
    /// Visible fraction of the target element's area in `0.0..=1.0`.
    /// Reports `1.0` for an intersecting zero-area sentinel (`w == 0.0` or `h == 0.0`), and
    /// `0.0` when clipped out, non-intersecting, or when effective opacity is `<= 0.0`.
    pub intersection_ratio: f32,
    /// Visible intersection rect `[x, y, w, h]` in window points, or `[0.0; 4]` when not
    /// intersecting.
    pub intersection_rect: [f32; 4],
    /// Element's drawn bounding rect `[x, y, w, h]` in window points.
    pub target_rect: [f32; 4],
    /// Effective root rect `[x, y, w, h]` in window points after applying
    /// [`IntersectionSpec::root_margin`], or `[0.0; 4]` when a custom root was not found or the
    /// margin collapsed the root to an empty rect.
    pub root_rect: [f32; 4],
}

#[doc(hidden)] pub type IntersectionFn =
    Rc<dyn Fn(crate::states::States<'_>, IntersectionEntry, &mut Tx)>;

#[doc(hidden)] pub fn normalize_margin(raw: [f32; 4]) -> [f32; 4] {
    raw.map(|v| {
        if v.is_finite() {
            if v == 0.0 { 0.0 } else { v }
        } else {
            0.0
        }
    })
}

#[doc(hidden)] pub fn normalize_thresholds(raw: &[f32]) -> Vec<f32> {
    let mut out: Vec<f32> = Vec::with_capacity(raw.len().max(1));
    for &t in raw {
        if t.is_finite() {
            let c = t.clamp(0.0, 1.0);
            out.push(if c == 0.0 { 0.0 } else { c });
        }
    }
    if out.is_empty() {
        out.push(0.0);
        return out;
    }
    rune_core::sort::small_sort_unstable_by(&mut out, |a, b| a.total_cmp(b).is_lt());
    out.dedup_by(|a, b| a.to_bits() == b.to_bits());
    out
}

impl El {
    #[inline(never)]
    fn set_on_layout_inner(
        mut self,
        f: crate::el::LayoutTxFn,
        exact: bool,
        #[cfg(debug_assertions)] site: &'static std::panic::Location<'static>,
    ) -> Self {
        let h = &mut *self.handlers;
        h.on_layout = Some(f);
        h.on_layout_exact = exact;
        #[cfg(debug_assertions)]
        { h.sites.layout = Some(site); }
        self
    }

    #[inline(never)]
    fn chain_on_layout_inner(
        mut self,
        next: crate::el::LayoutTxFn,
        #[cfg(debug_assertions)] site: &'static std::panic::Location<'static>,
    ) -> Self {
        let h = &mut *self.handlers;
        h.on_layout = Some(match h.on_layout.take() {
            Some(prev) => Rc::new(move |mut s, r, tx| {
                prev(s.reborrow(), r, tx);
                let flags = super::handlers::take_chain_flags(tx);
                next(s, r, tx);
                super::handlers::merge_chain_flags(tx, flags);
            }),
            None => next,
        });
        #[cfg(debug_assertions)]
        if h.sites.layout.is_none() {
            h.sites.layout = Some(site);
        }
        self
    }

    #[inline(never)]
    fn set_on_screen_layout_inner(mut self, f: crate::el::LayoutTxFn) -> Self {
        self.handlers.on_screen_layout = Some(f);
        self
    }

    #[inline(never)]
    fn set_on_drawn_layout_inner(
        mut self,
        f: crate::el::LayoutTxFn,
        #[cfg(debug_assertions)] site: &'static std::panic::Location<'static>,
    ) -> Self {
        self.handlers.on_drawn_layout = Some(f);
        #[cfg(debug_assertions)]
        { self.handlers.sites.drawn_layout = Some(site); }
        self
    }

    #[inline(never)]
    fn chain_on_drawn_layout_inner(
        mut self,
        next: crate::el::LayoutTxFn,
        #[cfg(debug_assertions)] site: &'static std::panic::Location<'static>,
    ) -> Self {
        let h = &mut *self.handlers;
        h.on_drawn_layout = Some(match h.on_drawn_layout.take() {
            Some(prev) => Rc::new(move |mut s, r, tx| {
                prev(s.reborrow(), r, tx);
                let flags = super::handlers::take_chain_flags(tx);
                next(s, r, tx);
                super::handlers::merge_chain_flags(tx, flags);
            }),
            None => next,
        });
        #[cfg(debug_assertions)]
        if h.sites.drawn_layout.is_none() {
            h.sites.drawn_layout = Some(site);
        }
        self
    }

    #[inline(never)]
    fn set_on_visible_inner(mut self, f: crate::el::WindowFocusFn) -> Self {
        self.handlers.on_visible = Some(f);
        self
    }

    #[inline(never)]
    fn set_on_intersection_inner(mut self, spec: IntersectionSpec, handler: IntersectionFn) -> Self {
        self.handlers.on_intersection = Some(Box::new(spec.into_observer(handler)));
        self
    }

    #[inline(never)]
    fn set_on_mount_inner(mut self, f: crate::el::PressFn) -> Self {
        self.handlers.on_mount = Some(f);
        self
    }

    #[inline(never)]
    fn set_on_unmount_inner(mut self, f: crate::el::PressFn) -> Self {
        self.handlers.on_unmount = Some(f);
        self
    }

    #[inline(never)]
    fn set_on_scroll_offset_inner(mut self, f: crate::el::ScrollOffsetFn) -> Self {
        self.handlers.on_scroll_offset = Some(f);
        self
    }

    #[inline(never)]
    fn set_on_scroll_offset_tx_inner(mut self, f: crate::el::ScrollOffsetTxFn) -> Self {
        self.handlers.on_scroll_offset_tx = Some(f);
        self
    }

    #[inline(never)]
    fn chain_scroll_offset_inner(mut self, next: crate::el::ScrollOffsetFn) -> Self {
        let h = &mut *self.handlers;
        h.on_scroll_offset = Some(match h.on_scroll_offset.take() {
            Some(prev) => Rc::new(move |at| {
                prev(at);
                next(at);
            }),
            None => next,
        });
        self
    }

    /// Called with this element's laid-out rect `[x, y, w, h]` in window points, after scrolling
    /// (as [`Cx::window_layout`](crate::Cx::window_layout) reads it): once after its first
    /// layout, then when it moves or resizes by more than half a point (which inside a scroll
    /// viewport is every frame of a scroll), or when the display scale changes (even if its
    /// logical rect is unchanged; read the new scale from [`Tx::scale`] in
    /// [`El::on_layout_tx`]). Never per animation frame: the rect is where layout puts the
    /// element, not where its spring is on the way there. Each report is a state change, so the
    /// view runs again, unless the handler says [`Tx::live_only`] (see [`El::on_layout_tx`]).
    #[cfg_attr(debug_assertions, track_caller)]
    pub fn on_layout<S: 'static>(self, f: impl Fn(&mut S, [f32; 4]) + 'static) -> Self {
        self.set_on_layout_inner(
            super::handlers::zst_cache::cached_on_layout::<S, _>(f),
            false,
            #[cfg(debug_assertions)]
            std::panic::Location::caller(),
        )
    }
    /// [`El::on_layout`] with a [`Tx`]. Read [`Tx::scale`] for backing-pixel sizing when the
    /// element resizes or the display scale changes. A handler that only moves live values (a
    /// marker beside a scrolling row, by its own [`El::live_offset`]) says [`Tx::live_only`],
    /// and a scroll runs no view.
    ///
    /// ```
    /// # use rune::{Live, el};
    /// # struct Board { marker_y: Live<f32> }
    /// # let _ = el()
    /// .on_layout_tx(|s: &mut Board, [_, y, _, _], tx| {
    ///     s.marker_y.set(y);
    ///     tx.live_only();
    /// })
    /// # ;
    /// ```
    #[cfg_attr(debug_assertions, track_caller)]
    pub fn on_layout_tx<S: 'static>(self, f: impl Fn(&mut S, [f32; 4], &mut Tx) + 'static) -> Self {
        self.set_on_layout_inner(
            super::handlers::zst_cache::cached_on_layout_tx::<S, _>(f),
            false,
            #[cfg(debug_assertions)]
            std::panic::Location::caller(),
        )
    }
    /// Like [`El::on_layout_tx`], but preserves any previously installed layout handler on this
    /// element instead of overwriting it.
    ///
    /// When no layout handler is installed yet, behaves identically to [`El::on_layout_tx`] with
    /// zero extra `Rc` indirection. When a handler is already installed, runs the previously
    /// installed handler first and `f` second, reborrowing state across both layers.
    #[cfg_attr(debug_assertions, track_caller)]
    pub fn chain_on_layout_tx<S: 'static>(self, f: impl Fn(&mut S, [f32; 4], &mut Tx) + 'static) -> Self {
        self.chain_on_layout_inner(
            super::handlers::zst_cache::cached_chain_layout_tx::<S, _>(f),
            #[cfg(debug_assertions)]
            std::panic::Location::caller(),
        )
    }
    /// [`El::on_layout_tx`] for a component that doesn't read the app's state, so it works in
    /// any app.
    ///
    /// Receives the element's laid-out rect `[x, y, w, h]` in window points (after scrolling)
    /// and a [`Tx`]. Re-fires on moves or resizes past half a point and on display-scale changes
    /// (read [`Tx::scale`]). Call [`Tx::live_only`] when the handler only updates
    /// [`Live`](crate::Live) values so scrolling runs no view.
    ///
    /// ```
    /// use rune::{El, Live, Tx, el};
    ///
    /// let width = Live::new(0.0_f32);
    /// let w = width.clone();
    /// let _bar: El = el()
    ///     .w_full()
    ///     .h(24.0)
    ///     .on_layout_any(move |[_, _, width, _], tx: &mut Tx| {
    ///         w.set(width);
    ///         tx.live_only();
    ///     });
    /// ```
    #[cfg_attr(debug_assertions, track_caller)]
    pub fn on_layout_any(self, f: impl Fn([f32; 4], &mut Tx) + 'static) -> Self {
        self.set_on_layout_inner(
            super::handlers::zst_cache::cached_on_layout_any(f),
            false,
            #[cfg(debug_assertions)]
            std::panic::Location::caller(),
        )
    }
    /// Like [`El::on_layout_any`], but reports any laid-out rect change without the half-point
    /// deadband (matching [`Cx::layout_size`](crate::Cx::layout_size)'s exact checks).
    ///
    /// Use this when sub-half-point resizes can cross a discrete layout boundary, such as soft-wrap
    /// width driving a line-number gutter. Call [`Tx::live_only`] when the observed dimension did
    /// not change so unrelated moves or scrolls trigger no commit.
    #[cfg_attr(debug_assertions, track_caller)]
    pub fn on_layout_any_exact(self, f: impl Fn([f32; 4], &mut Tx) + 'static) -> Self {
        self.set_on_layout_inner(
            super::handlers::zst_cache::cached_on_layout_any_exact(f),
            true,
            #[cfg(debug_assertions)]
            std::panic::Location::caller(),
        )
    }
    /// [`El::on_layout`] in global screen points: `[x, y, w, h]` from the top-left of the
    /// primary display, y down. That's the space of an overlay's
    /// [`OverlayPlacement::Rect`](crate::OverlayPlacement) on
    /// [`DisplayTarget::Primary`](crate::DisplayTarget), so an overlay can open over the
    /// element. It also runs when the window moves without a relayout. On macOS points are one
    /// space across displays of any scale. Elsewhere the window's desktop pixel position is
    /// divided by its own scale, so it's exact on the primary display and wherever displays
    /// share a scale; on Wayland, which hides window positions, the origin reads `(0, 0)`.
    /// Headless script runs place windows on the script's virtual desktop; unit tests on
    /// [`Runtime`](crate::Runtime) can move the window with
    /// [`Runtime::set_window_origin`](crate::Runtime::set_window_origin).
    pub fn on_screen_layout<S: 'static>(self, f: impl Fn(&mut S, [f32; 4]) + 'static) -> Self {
        self.set_on_screen_layout_inner(super::handlers::zst_cache::cached_on_screen_layout::<S, _>(f))
    }
    /// [`El::on_layout`] as drawn: `[x, y, w, h]` in window points where this frame put the
    /// element, after scrolling and its ancestors' [`El::live_offset`], [`El::live_scale`],
    /// [`El::live_rect`] and [`El::scale`], so an element on a zoomed canvas reports where it
    /// shows (the rect hit tests use, and [`ElementInfo::rect`](crate::ElementInfo)). It runs
    /// once after the element is first drawn, then when that rect moves by more than half a
    /// point—including on every frame a live value moves it (a camera pan, with no commit)—or
    /// when the display scale changes (read the scale from [`Tx::scale`] in
    /// [`El::on_drawn_layout_tx`]). A
    /// spring moving it, its own or an ancestor's, reports where it comes to rest, as
    /// `on_layout` does. Its handler runs on the next frame. Keep it to the few elements
    /// something follows (a selection a toolbar floats over), not every node on a canvas: each
    /// report is a state change, so the view runs again, unless the handler says
    /// [`Tx::live_only`] (see [`El::on_drawn_layout_tx`]).
    #[cfg_attr(debug_assertions, track_caller)]
    pub fn on_drawn_layout<S: 'static>(self, f: impl Fn(&mut S, [f32; 4]) + 'static) -> Self {
        self.set_on_drawn_layout_inner(
            super::handlers::zst_cache::cached_on_drawn_layout::<S, _>(f),
            #[cfg(debug_assertions)]
            std::panic::Location::caller(),
        )
    }
    /// [`El::on_drawn_layout`] with a [`Tx`]. A toolbar that floats over a selection by its own
    /// [`El::live_offset`] follows a camera pan with no view re-run at all: the handler sets
    /// the toolbar's live offset and says [`Tx::live_only`].
    ///
    /// ```
    /// # use rune::{Live, el};
    /// # const TOOLBAR_W: f32 = 120.0;
    /// # const TOOLBAR_H: f32 = 32.0;
    /// # struct Canvas { toolbar_at: Live<[f32; 2]> }
    /// # let _ = el()
    /// .on_drawn_layout_tx(|s: &mut Canvas, [x, y, w, _], tx| {
    ///     s.toolbar_at.set([x + w / 2.0 - TOOLBAR_W / 2.0, y - TOOLBAR_H - 8.0]);
    ///     tx.live_only();
    /// })
    /// # ;
    /// ```
    #[cfg_attr(debug_assertions, track_caller)]
    pub fn on_drawn_layout_tx<S: 'static>(self, f: impl Fn(&mut S, [f32; 4], &mut Tx) + 'static) -> Self {
        self.set_on_drawn_layout_inner(
            super::handlers::zst_cache::cached_drawn_layout_tx::<S, _>(f),
            #[cfg(debug_assertions)]
            std::panic::Location::caller(),
        )
    }
    /// Like [`El::on_drawn_layout_tx`], but preserves any previously installed drawn-layout
    /// handler on this element instead of overwriting it.
    ///
    /// When no drawn-layout handler is installed yet, behaves identically to
    /// [`El::on_drawn_layout_tx`] with zero extra `Rc` indirection. When a handler is already
    /// installed, runs the previously installed handler first and `f` second, reborrowing state
    /// across both layers.
    #[cfg_attr(debug_assertions, track_caller)]
    pub fn chain_on_drawn_layout_tx<S: 'static>(self, f: impl Fn(&mut S, [f32; 4], &mut Tx) + 'static) -> Self {
        self.chain_on_drawn_layout_inner(
            super::handlers::zst_cache::cached_chain_drawn_layout_tx::<S, _>(f),
            #[cfg(debug_assertions)]
            std::panic::Location::caller(),
        )
    }
    /// Called with `true` when this element comes on screen and `false` when it leaves, as a
    /// web page's `IntersectionObserver` reports: on screen is half of it showing in the window
    /// and its ancestor scroll/clip bounds (or, for an element taller or wider than those bounds,
    /// half of what could fit inside them) with non-zero effective opacity, where the frame drew
    /// it after scroll viewports, ancestor clips, and a web page's own scroll
    /// ([`App::web_document`](crate::App::web_document)). It starts off
    /// screen, so the first report is the first time it shows. Use it to play a demo when the
    /// reader reaches it, or to stop a loop nobody can see.
    pub fn on_visible<S: 'static>(self, f: impl Fn(&mut S, bool, &mut Tx) + 'static) -> Self {
        self.set_on_visible_inner(super::handlers::zst_cache::cached_on_visible::<S, _>(f))
    }
    /// [`El::on_visible`] for a component that doesn't read the app's state, so it works in any
    /// app.
    ///
    /// Receives `true` when the element comes on screen and `false` when it leaves, with a
    /// [`Tx`]. Call [`Tx::live_only`] when the handler only updates [`Live`](crate::Live) values
    /// or schedules wakes.
    ///
    /// ```
    /// use rune::{El, Live, Tx, el};
    ///
    /// let visible = Live::new(0.0_f32);
    /// let v = visible.clone();
    /// let _indicator: El = el()
    ///     .size(120.0, 24.0)
    ///     .on_visible_any(move |on, tx: &mut Tx| {
    ///         v.set(if on { 1.0 } else { 0.0 });
    ///         tx.live_only();
    ///     });
    /// ```
    pub fn on_visible_any(self, f: impl Fn(bool, &mut Tx) + 'static) -> Self {
        self.set_on_visible_inner(super::handlers::zst_cache::cached_on_visible_any(f))
    }
    /// Configurable `IntersectionObserver` callback supporting an optional ancestor scroll/clip
    /// container root (key, key path, or full element path), positive or negative per-side
    /// `root_margin`, multiple ratio `thresholds`, and an [`IntersectionEntry`] payload containing
    /// `intersection_ratio` and the intersection/target/root rects.
    ///
    /// Fires strictly when the element crosses a configured threshold in either direction (never
    /// between thresholds or on unchanged frames). Like [`El::on_visible`], effective opacity
    /// `<= 0.0` (self, ancestor, [`El::live_opacity`], animated opacity, or [`El::layer_opacity`])
    /// reports `is_intersecting = false` and `intersection_ratio = 0.0`. Starts below all
    /// thresholds (non-intersecting), so the first report fires once a threshold is reached.
    /// Independent of [`El::on_visible`], so both may coexist on the same element. Call
    /// [`Tx::live_only`] when the handler only updates [`Live`](crate::Live) values or schedules
    /// wakes.
    pub fn on_intersection<S: 'static>(
        self,
        spec: IntersectionSpec,
        f: impl Fn(&mut S, IntersectionEntry, &mut Tx) + 'static,
    ) -> Self {
        self.set_on_intersection_inner(spec, Rc::new(move |s, entry, tx| f(downcast::<S>(s), entry, tx)))
    }
    /// [`El::on_intersection`] delivering the active state via [`StateAccess`] so non-generic
    /// component builders can observe intersections without naming the app's state type `S`.
    ///
    /// Call [`StateAccess::cast`] inside `f` to skip cleanly if a playground stage was dropped, or
    /// [`StateAccess::downcast`] when `S` is required.
    pub fn on_intersection_handler(
        self,
        spec: IntersectionSpec,
        f: impl Fn(StateAccess<'_>, IntersectionEntry, &mut Tx) + 'static,
    ) -> Self {
        self.set_on_intersection_inner(
            spec,
            Rc::new(move |s, entry, tx| f(StateAccess::new(s), entry, tx)),
        )
    }
    /// [`El::on_intersection`] for a component that doesn't read the app's state, so it works in
    /// any app.
    pub fn on_intersection_any(
        self,
        spec: IntersectionSpec,
        f: impl Fn(IntersectionEntry, &mut Tx) + 'static,
    ) -> Self {
        self.set_on_intersection_inner(spec, Rc::new(move |_, entry, tx| f(entry, tx)))
    }
    /// Called once when this element mounts into the tree, in the same frame before drawing, so
    /// state changes it makes commit and render without a one-frame lag (like SwiftUI's
    /// `.onAppear` or React's `useLayoutEffect(fn, [])`).
    ///
    /// Rebuilding the view, resizing, or moving the element does not call it again; unmounting
    /// (with or without an exit transition) and mounting again does. An `on_mount` handler that
    /// mounts another element with `on_mount` runs in the same frame too, up to 4 rounds per frame.
    /// After a state update outside a frame ([`Runtime::update`](crate::Runtime::update)), it runs
    /// in the next frame at the latest. Call [`Tx::live_only`] when the handler only updates
    /// [`Live`](crate::Live) values or schedules work without changing what the view renders.
    ///
    /// ```
    /// use rune::{El, Tx, col, text};
    ///
    /// struct State { show_tip: bool, shown: usize }
    ///
    /// fn view(s: &State) -> El {
    ///     col().children(s.show_tip.then(|| {
    ///         text("Tip").on_mount(|s: &mut State, _tx: &mut Tx| s.shown += 1)
    ///     }))
    /// }
    /// ```
    pub fn on_mount<S: 'static>(self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.set_on_mount_inner(super::handlers::zst_cache::cached_on_mount::<S, _>(f))
    }
    /// Called once when this element logically unmounts from the live tree—either removed or
    /// entering an exit transition—in the same frame before drawing, so state changes it makes
    /// commit and render without a one-frame lag (symmetric with [`El::on_mount`]).
    ///
    /// Rebuilding the view, resizing, moving, or memo-reusing the element does not call it;
    /// leaving the live tree does, and if the element mounts again later (even mid-exit), the
    /// next unmount calls it again so mounts and unmounts stay strictly 1:1. When the element's
    /// closure is rebuilt across commits, the latest `on_unmount` closure installed while it was
    /// live runs on unmount. Unmounts fire in reverse tree order ahead of newly mounted
    /// [`El::on_mount`] handlers within the same frame's mount rounds. Call [`Tx::live_only`]
    /// when the handler only updates [`Live`](crate::Live) values or cleans up external resources
    /// without changing what the view renders.
    ///
    /// ```
    /// use rune::{El, Tx, col, text};
    ///
    /// struct State { show_tip: bool, active: usize }
    ///
    /// fn view(s: &State) -> El {
    ///     col().children(s.show_tip.then(|| {
    ///         text("Tip")
    ///             .on_mount(|s: &mut State, _tx: &mut Tx| s.active += 1)
    ///             .on_unmount(|s: &mut State, _tx: &mut Tx| s.active = s.active.saturating_sub(1))
    ///     }))
    /// }
    /// ```
    pub fn on_unmount<S: 'static>(self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.set_on_unmount_inner(super::handlers::zst_cache::cached_on_unmount::<S, _>(f))
    }
    /// Writes where each frame draws this element into `rect`: `[x, y, w, h]` in window points,
    /// the rect [`El::on_drawn_layout`] reports, on every frame it moves, through a scroll, a
    /// glide and its own or an ancestor's spring. It runs no handler and commits nothing, so a
    /// scroll stays free of view runs. State code reads it with [`Live::get`](crate::Live::get)
    /// when it needs to (where to open a popover). An element bound to `rect` (a highlight at
    /// the window's top-left with [`El::live_rect`]) follows it a frame behind, since the rect
    /// is known once the frame is drawn; to ride a scroll in the same frame, follow the offset
    /// with [`El::on_scroll_offset`].
    ///
    /// ```
    /// # use rune::{Color, Live, el};
    /// # let row = el();
    /// # let accent = Color::WHITE;
    /// let ring = Live::new([0.0; 4]);
    /// let row = row.drawn_rect_into(&ring);
    /// // at the root, outside the scroll:
    /// # let _ = (row,
    /// el().pin(Some(0.0), Some(0.0), None, None).live_rect(&ring).border(1.0, accent)
    /// # );
    /// ```
    pub fn drawn_rect_into(mut self, rect: &crate::Live<[f32; 4]>) -> Self {
        self.handlers.drawn_rect = Some(rect.clone());
        self.handlers.drawn_layout_width = None;
        self
    }
    /// Like [`Self::drawn_rect_into`], also writing the element's pre-scale local layout width
    /// (in layout points) into `layout_width` on every painted frame with no handler or view commit,
    /// so callers can compute the element's own transform scale (`drawn_w / layout_w`).
    #[doc(hidden)]
    pub fn drawn_rect_and_layout_width_into(
        mut self,
        rect: &crate::Live<[f32; 4]>,
        layout_width: &crate::Live<f32>,
    ) -> Self {
        self.handlers.drawn_rect = Some(rect.clone());
        self.handlers.drawn_layout_width = Some(layout_width.clone());
        self
    }
    /// Writes the trailing visual caret rect `[x, y, w, h]` in window points of the last
    /// grapheme that has started to appear inside this text element or container subtree (such as
    /// a multi-paragraph document) into `rect` on every frame it moves, with no handler and no
    /// view commit.
    ///
    /// `x` sits at the exact trailing edge of that grapheme (following soft wraps, styled runs,
    /// combining marks, joined emoji, RTL/BiDi runs, and paragraph boundaries), `y` and `h` span
    /// its visual line, and `w` is the caret width (`CaretStyle::DEFAULT_WIDTH`, or the text's
    /// `El::caret_style` width). Advances frame-by-frame while streaming reveal plays (even when
    /// no new text chunk arrives) and settles at the end of the text once reveal completes or
    /// under reduced motion.
    pub fn reveal_caret_into(mut self, rect: &crate::Live<[f32; 4]>) -> Self {
        self.handlers.reveal_caret = Some(rect.clone());
        self
    }
    /// On a scroll viewport: called with where it's scrolled to once it's first laid out, in
    /// the frame that draws a commit giving it a new handler, and in every frame that scrolling
    /// moves it, or it or its content resizes, before that frame draws. A [`Live`](crate::Live) it
    /// sets shows in the same frame, so an element can follow the scroll exactly: a header that
    /// shrinks as the page scrolls, or a shadow that fades in past the top. It can't change
    /// state; set live values from it.
    ///
    /// ```
    /// # use rune::{Live, ScrollPos, ScrollSpec, col};
    /// let title_k = Live::new(1.0);
    /// let k = title_k.clone();
    /// # let _ =
    /// col().scroll(ScrollSpec::default()).on_scroll_offset(move |at: ScrollPos| { k.set(1.0 - (at.offset[1] / 80.0).clamp(0.0, 1.0) * 0.4); })
    /// # ;
    /// ```
    pub fn on_scroll_offset(self, f: impl Fn(ScrollPos) + 'static) -> Self {
        self.set_on_scroll_offset_inner(Rc::new(f))
    }

    /// Like [`El::on_scroll_offset`], but preserves any previously installed scroll-offset
    /// observer on this element instead of overwriting it.
    ///
    /// When no observer is installed yet, behaves identically to [`El::on_scroll_offset`] with
    /// zero extra `Rc` indirection. When an observer is already installed, runs the previously
    /// installed observer first and `f` second.
    pub fn chain_scroll_offset(self, f: impl Fn(ScrollPos) + 'static) -> Self {
        self.chain_scroll_offset_inner(Rc::new(f))
    }

    /// Stateful counterpart to [`El::on_scroll_offset`]: called with `&mut S`, the viewport's
    /// [`ScrollPos`], and a [`Tx`] once after initial layout and whenever scroll offset, range,
    /// viewport/drawn size, or writing direction changes.
    ///
    /// Coexists with [`El::on_scroll_offset`] on the same viewport and runs in the stateful
    /// scroll-report phase. State mutations commit unless the handler calls [`Tx::live_only`]
    /// (which skips view commits while keeping [`Live`](crate::Live) and transaction requests).
    pub fn on_scroll_offset_state<S: 'static>(
        self,
        f: impl Fn(&mut S, ScrollPos, &mut Tx) + 'static,
    ) -> Self {
        self.set_on_scroll_offset_tx_inner(Rc::new(move |s, pos, tx| f(downcast::<S>(s), pos, tx)))
    }

    /// Like [`El::on_scroll_offset_state`], delivering the active state via [`StateAccess`] so
    /// non-generic component builders can observe scroll offsets without naming `S`.
    ///
    /// Call [`Tx::live_only`] when updating only [`Live`](crate::Live) values or bookkeeping.
    pub fn on_scroll_offset_handler(
        self,
        f: impl Fn(StateAccess<'_>, ScrollPos, &mut Tx) + 'static,
    ) -> Self {
        self.set_on_scroll_offset_tx_inner(Rc::new(move |s, pos, tx| {
            f(StateAccess::new(s), pos, tx)
        }))
    }
}

impl IntersectionEntry {
    #[doc(hidden)]
    pub const fn from_parts(is_intersecting: bool, intersection_ratio: f32, intersection_rect: [f32; 4], target_rect: [f32; 4], root_rect: [f32; 4]) -> Self {
        Self { is_intersecting, intersection_ratio, intersection_rect, target_rect, root_rect }
    }
}
