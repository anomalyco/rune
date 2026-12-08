//! Scroll viewport builders: the axes a viewport moves on, its bottom callbacks, edge fades
//! and reveal margin.

use super::*;

impl El {
    /// A vertical scroll viewport over its children.
    ///
    /// The viewport needs a bounded height to scroll: a fixed `.h(..)`, or a `.grow(1.0)` share
    /// of a parent whose height is itself bounded. Every flex column between that bounded
    /// ancestor and the viewport needs `.min_h(0.0)`, or it grows to fit the content and the
    /// viewport never overflows. Debug builds warn once per call site when a viewport inside a
    /// `.grow()` container resolves to 0 pt tall while its content is not.
    #[cfg_attr(debug_assertions, track_caller)]
    #[inline]
    pub fn scroll(mut self, spec: ScrollSpec) -> Self {
        self.set_scroll(spec);
        self
    }
    /// [`El::scroll`] in place.
    #[cfg_attr(debug_assertions, track_caller)]
    pub fn set_scroll(&mut self, spec: ScrollSpec) -> &mut Self {
        self.viewport(spec, ScrollAxes::Y, taffy::Overflow::Hidden, taffy::Overflow::Scroll);
        self
    }
    #[cfg_attr(debug_assertions, track_caller)]
    fn viewport(&mut self, spec: ScrollSpec, axes: ScrollAxes, x: taffy::Overflow, y: taffy::Overflow) {
        let cold = self.cold_mut();
        cold.scroll = Some(spec);
        cold.scroll_axes = axes;
        #[cfg(debug_assertions)]
        { cold.scroll_source = Some(std::panic::Location::caller()); }
        self.style.set_overflow(x, y);
    }
    /// A horizontal scroll viewport over its children: a filmstrip, a wide code block or
    /// table, a tab strip that overflows.
    ///
    /// The content is laid out at its natural width, unwrapped as SwiftUI's
    /// `ScrollView(.horizontal)` proposes, and at least as wide as the viewport (CSS
    /// `width: max-content; min-width: 100%`), and never shrinks. `w_full` content does the
    /// same; any other width it sets stays, narrower than the viewport too. The viewport takes its parent's width as any element does; its height is the
    /// content's unless set, and the content fills a set height unless it sets its own.
    ///
    /// The wheel, a trackpad and touch move it like a vertical viewport, with Rune's own
    /// momentum after a fling. A mostly-vertical trackpad swipe or touch pan that starts over
    /// it scrolls the vertical viewport around it instead, and the axis holds for the whole
    /// gesture, as in AppKit. Shift with a mouse wheel scrolls it on Windows, Linux and the web
    /// (macOS does that itself). Left and Right arrows don't scroll it (text fields own them),
    /// nor do Page Up and Page Down. [`El::scroll_edge_fade`] fades its left and right edges,
    /// and [`Tx::scroll_into_view`] scrolls it to show an item. Use [`El::virtual_cols`] or
    /// [`El::virtualize`] on a horizontal `row()` inside `scroll_x` / `scroll_xy` to window long
    /// horizontal strips.
    #[cfg_attr(debug_assertions, track_caller)]
    #[inline]
    pub fn scroll_x(mut self) -> Self {
        self.set_scroll_x();
        self
    }
    /// [`El::scroll_x`] in place.
    #[cfg_attr(debug_assertions, track_caller)]
    pub fn set_scroll_x(&mut self) -> &mut Self {
        self.viewport(ScrollSpec::default(), ScrollAxes::X, taffy::Overflow::Scroll, taffy::Overflow::Hidden);
        self
    }
    /// A viewport that scrolls both ways over its children (a wide timeline, a large
    /// table): [`El::scroll`] and [`El::scroll_x`] together. A trackpad gesture moves it along
    /// the axis it starts on, as AppKit's predominant-axis scrolling does. It keeps the
    /// `stick_bottom` of an earlier [`El::scroll`] call. Needs a bounded height like
    /// [`El::scroll`]. The content takes its natural width as in [`El::scroll_x`] and its
    /// natural height.
    #[cfg_attr(debug_assertions, track_caller)]
    #[inline]
    pub fn scroll_xy(mut self) -> Self {
        self.set_scroll_xy();
        self
    }
    /// [`El::scroll_xy`] in place.
    #[cfg_attr(debug_assertions, track_caller)]
    pub fn set_scroll_xy(&mut self) -> &mut Self {
        let spec = self.cold.scroll.unwrap_or_default();
        self.viewport(spec, ScrollAxes::Both, taffy::Overflow::Scroll, taffy::Overflow::Scroll);
        self
    }
    /// On a scroll viewport, called with whether it shows its bottom (within a point): once
    /// after its first layout, then only when that changes, never per frame. Pair with
    /// [`Tx::scroll_to_bottom`] for a "jump to latest" button.
    pub fn on_at_bottom<S: 'static>(self, f: impl Fn(&mut S, bool) + 'static) -> Self {
        self.on_at_bottom_if(move |s, at| { f(s, at); true })
    }
    /// Like [`Self::on_at_bottom`], but a report that returns false does not rebuild the view.
    /// The first report after mounting can confirm state the app already drew.
    pub fn on_at_bottom_if<S: 'static>(mut self, f: impl Fn(&mut S, bool) -> bool + 'static) -> Self {
        self.handlers.on_at_bottom = Some(Rc::new(move |s, at| f(downcast::<S>(s), at)));
        self
    }
    /// On a row inside a growth stack, called once on the exact frame its `GrowTrack` finishes
    /// moving and its bottom feather clears to zero (never while climbing).
    pub fn on_growth_settled<S: 'static>(self, f: impl Fn(&mut S) + 'static) -> Self {
        self.on_growth_settled_tx(move |s, _| f(s))
    }
    /// Like [`Self::on_growth_settled`], with `Tx` to schedule wakes or animations.
    pub fn on_growth_settled_tx<S: 'static>(mut self, f: impl Fn(&mut S, &mut crate::Tx) + 'static) -> Self {
        self.handlers.on_growth_settled = Some(Rc::new(move |s, tx| f(downcast::<S>(s), tx)));
        self
    }
    /// On a scroll viewport, called with whether it stands more than its own height, and at
    /// least `min` points, above its bottom: where a chat shows its "jump to latest" button and
    /// hides it again near the end. Once after its first layout, then only when that changes.
    ///
    /// To compare strictly against a fixed point distance without clamping to the viewport's
    /// height (for example `120.0` points on an `800.0`-point viewport), use
    /// [`Self::on_scroll_tail_gap`] or [`Self::on_scroll_tail_gap_if`].
    pub fn on_far_from_bottom<S: 'static>(self, min: f32, f: impl Fn(&mut S, bool) + 'static) -> Self {
        self.on_far_from_bottom_if(min, None, move |s, far| { f(s, far); true })
    }
    /// [`El::on_far_from_bottom`] for a viewport that runs under a frame, the nearest ancestor
    /// keyed `frame` (a chat's pane, with a header and a dock over its scroll): far is more than
    /// the frame's height above the bottom, and at least `min`. The height is measured as it
    /// scrolls, so the view never reads it and a resize re-runs no view.
    pub fn on_far_from_bottom_under<S: 'static>(self, min: f32, frame: &str, f: impl Fn(&mut S, bool) + 'static) -> Self {
        self.on_far_from_bottom_if(min, Some(frame), move |s, far| { f(s, far); true })
    }
    /// Like [`Self::on_far_from_bottom`] (under `frame` if given), but the callback returns
    /// whether its report changed the view. A stationary viewport still receives its first report.
    ///
    /// For a fixed point threshold that is not clamped to the viewport or frame height, use
    /// [`Self::on_scroll_tail_gap_if`].
    pub fn on_far_from_bottom_if<S: 'static>(mut self, min: f32, frame: Option<&str>, f: impl Fn(&mut S, bool) -> bool + 'static) -> Self {
        let basis = frame.map_or(FarFromBottomBasis::Viewport, |k| FarFromBottomBasis::Frame(Rc::from(k)));
        self.handlers.on_far_from_bottom = Some((min, basis, Rc::new(move |s, far| f(downcast::<S>(s), far))));
        self
    }
    /// On a scroll viewport, called with whether its scroll offset stands strictly more than
    /// `margin` points above the bottom (`end - offset > margin.max(0.0)`), without clamping
    /// `margin` up to the viewport height. Reported once after the first layout, then only when
    /// that boolean changes, never per frame.
    ///
    /// Shares the viewport's bottom-distance observer slot with [`Self::on_far_from_bottom`] and
    /// its variants (the last call wins). Use [`Self::on_scroll_tail_gap_if`] to suppress view
    /// rebuilds when the callback reports no change.
    pub fn on_scroll_tail_gap<S: 'static>(self, margin: f32, f: impl Fn(&mut S, bool) + 'static) -> Self {
        self.on_scroll_tail_gap_if(margin, move |s, far| { f(s, far); true })
    }
    /// Like [`Self::on_scroll_tail_gap`], but the callback returns whether its report changed the
    /// view. Returning `false` triggers zero view rebuilds (including on the initial report after
    /// mount). Negative and `NaN` margins clamp to `0.0`.
    ///
    /// Shares the viewport's bottom-distance observer slot with [`Self::on_far_from_bottom_if`]
    /// (the last call wins).
    ///
    /// ```
    /// # use rune::{Cx, El, Env, Runtime, ScrollSpec, col, el};
    /// # #[derive(Default)] struct S { show_jump: bool, reports: Vec<bool> }
    /// # fn view(_: &S, _: &mut Cx<S>) -> El {
    /// col().key("scroll").size(200.0, 400.0).scroll(ScrollSpec::stick_bottom())
    ///     .on_scroll_tail_gap_if(120.0, |s: &mut S, far| {
    ///         s.reports.push(far);
    ///         let changed = s.show_jump != far;
    ///         s.show_jump = far;
    ///         changed
    ///     })
    ///     .child(el().w_full().h(1200.0))
    /// # }
    /// # let mut rt = Runtime::new(S::default(), view, (200.0, 400.0), Env::new(true, 1.0));
    /// # rt.frame(0.0);
    /// # rt.frame(1.0 / 60.0);
    /// # assert_eq!(rt.state.reports, [false]);
    /// # assert!(!rt.state.show_jump);
    /// # rt.update(|_, tx| tx.scroll_to_y("scroll", 650.0)); // 150 pt above bottom (< 400 pt viewport)
    /// # for _ in 0..3 { rt.frame(1.0 / 60.0); }
    /// # assert_eq!(rt.state.reports, [false, true]);
    /// # assert!(rt.state.show_jump);
    /// ```
    pub fn on_scroll_tail_gap_if<S: 'static>(mut self, margin: f32, f: impl Fn(&mut S, bool) -> bool + 'static) -> Self {
        self.handlers.on_far_from_bottom = Some((margin.max(0.0), FarFromBottomBasis::Fixed, Rc::new(move |s, far| f(downcast::<S>(s), far))));
        self
    }
    /// On a scroll viewport, fade its top and bottom edges over `width` points (16–32 reads well),
    /// each only while content is hidden under it: the fade's strength is the hidden extent / 15
    /// points, so a viewport at its top (or bottom, or stuck to it) shows that edge hard. Replaces
    /// any top/bottom [`El::clip_fade`] widths; left/right ones still apply. On a horizontal
    /// viewport ([`El::scroll_x`]) the left and right edges fade the same way instead, and on
    /// [`El::scroll_xy`] all four. Sticky elements ([`El::sticky_top`], [`El::sticky_bottom`],
    /// [`El::sticky_left`]) are not faded on the edge they stick to, so a header's fill stays
    /// opaque while rows scrolling under it fade. This also applies before the element sticks;
    /// explicit [`El::clip_fade`] masks and outer viewports' fades still apply. Pair with
    /// [`El::scroll_margin`] so rows brought into view stop clear of the fade.
    pub fn scroll_edge_fade(self, width: f32) -> Self {
        self.scroll_fade(ScrollFade::strength(width))
    }
    /// On a scroll viewport, fade its edges with the content hidden under them, as `fade`
    /// describes: [`ScrollFade::strength`] (as [`El::scroll_edge_fade`]), a
    /// [`ScrollFade::feather`] as wide as what's hidden, linear ramps, or a top fade under the
    /// header stuck there. Everything [`El::scroll_edge_fade`] says of sticky elements, explicit
    /// masks and [`El::scroll_margin`] applies.
    pub fn scroll_fade(mut self, fade: ScrollFade) -> Self {
        self.cold_mut().scroll_edges.fade = fade.width;
        self.cold_mut().scroll_edges.fade_style = fade.style;
        self
    }
    /// On a scroll viewport, the space [`Tx::scroll_into_view`] leaves between a revealed row and
    /// the edge it scrolls to, like CSS `scroll-padding`. The content's own ends still stop flush.
    pub fn scroll_margin(mut self, pts: f32) -> Self {
        self.cold_mut().scroll_edges.margin = pts.max(0.0);
        self
    }
    /// On a scroll viewport ([`El::scroll`], [`El::scroll_x`], or [`El::scroll_xy`]), configures
    /// edge auto-scroll during an active in-app drag (see [`DragAutoScroll`]).
    ///
    /// By default every scroll viewport auto-scrolls while an in-app payload drag
    /// ([`El::on_drag_payload`] / [`El::drag_payload`]) holds the pointer near its edges. Pass
    /// [`DragAutoScroll::new`] to tune the edge zone and speed curve,
    /// [`DragAutoScroll::on_pointer_drag`] to also auto-scroll during held [`El::on_drag`] presses,
    /// or [`DragAutoScroll::disabled`] to turn edge auto-scroll off on this viewport.
    #[inline]
    pub fn scroll_drag_auto_scroll(mut self, config: DragAutoScroll) -> Self {
        self.set_scroll_drag_auto_scroll(config);
        self
    }
    /// [`El::scroll_drag_auto_scroll`] in place.
    pub fn set_scroll_drag_auto_scroll(&mut self, config: DragAutoScroll) -> &mut Self {
        self.cold_mut().scroll_edges.drag_auto_scroll = Some(config);
        self
    }
    /// On a vertical scroll viewport, keep the row at the top of the view where it is when a
    /// commit changes the content above it (rows inserted, removed, grown or reflowed by a new
    /// width), as CSS `overflow-anchor: auto` does in a browser. The anchor is the first
    /// eligible child drawn in the view, or within a child that starts above the view (including
    /// a tall mounted [`El::virtual_rows`] row), its first surviving visible descendant, and so
    /// on down. Elements marked [`El::no_scroll_anchor`] and their subtrees are skipped. It
    /// holds only while the viewport is still and scrolled off its top, and not following its
    /// bottom (`stick_bottom`): at the very top new content above shows. A
    /// [`Tx::keep_on_screen`] in the same commit wins, and so does a scroll. Whole-row
    /// [`El::virtual_rows`] lists keep their first visible row on their own unless opted out
    /// with [`El::no_scroll_anchor`].
    pub fn scroll_anchor(mut self) -> Self {
        let edges = &mut self.cold_mut().scroll_edges;
        edges.anchor = true;
        edges.no_anchor = false;
        self
    }
    /// Opts this element out of scroll anchoring, like CSS `overflow-anchor: none`.
    ///
    /// - On a row or descendant inside an [`El::scroll_anchor`] viewport or a virtual list
    ///   ([`El::virtual_rows`] / [`El::virtualize`]), excludes this element and its subtree from
    ///   anchor selection (for example, a top loading placeholder so prepending older rows
    ///   anchors to the first real row beneath it).
    /// - On a [`El::virtual_rows`] / [`El::virtualize`] container or its scroll viewport,
    ///   disables automatic scroll anchoring for that list (for example, a live search list that
    ///   streams new hits in at the top at offset 0).
    ///
    /// ```
    /// # use rune::{GrowthSpec, ScrollSpec, col, el};
    /// let loading = el().key("loading").h(32.0).no_scroll_anchor();
    /// let list = col().scroll(ScrollSpec::default()).child(
    ///     col().growth(GrowthSpec::default()).no_scroll_anchor().virtualize(32.0).child(loading),
    /// );
    /// # let _ = list;
    /// ```
    pub fn no_scroll_anchor(mut self) -> Self {
        let edges = &mut self.cold_mut().scroll_edges;
        edges.anchor = false;
        edges.no_anchor = true;
        self
    }
    /// Opts a non-sticky, non-anchored vertical scroll viewport backed by [`El::virtual_rows`] and
    /// [`El::virtual_row_heights`] into preserving its scroll proportion (`offset / max`) across
    /// viewport resizes on the very first frame of the resize, mounting the full visible window
    /// and overscan before painting so there is no blank first frame or idle follow-up commit.
    ///
    /// Intended for scaled document, slide-deck, and PDF viewers where every row's height tracks
    /// the viewport width (via [`Cx::window_size`](crate::Cx::window_size) or
    /// [`Cx::layout_size`](crate::Cx::layout_size)). Yields to `ScrollSpec::stick_bottom`,
    /// [`El::scroll_anchor`], [`Tx::keep_on_screen`](crate::Tx::keep_on_screen), same-frame
    /// programmatic scroll requests targeting this viewport or its rows (`Tx::scroll_to*`,
    /// `Tx::scroll_into_view*`, `Tx::scroll_center*`, `Tx::scroll_key_to`,
    /// `Tx::scroll_to_bottom*`, `Tx::scroll_page*`), active glides, and active or coasting touch
    /// scrolls.
    ///
    /// ```
    /// # use rune::{ScrollSpec, col};
    /// let deck = col().scroll(ScrollSpec::default()).scroll_resize_proportion(true);
    /// # let _ = deck;
    /// ```
    #[inline]
    pub fn scroll_resize_proportion(mut self, enabled: bool) -> Self {
        self.set_scroll_resize_proportion(enabled);
        self
    }
    /// [`El::scroll_resize_proportion`] in place.
    pub fn set_scroll_resize_proportion(&mut self, enabled: bool) -> &mut Self {
        self.cold_mut().scroll_edges.resize_proportion = enabled;
        self
    }
    /// On a vertical [`ScrollSpec::stick_bottom`] viewport, detaches bottom-following before a
    /// layout or growth update would push the descendant keyed `key` above
    /// `viewport.top + top_offset`, clamping the scroll offset to place `key`'s top edge at
    /// `top_offset` in the same frame before paint.
    ///
    /// Fires at most once per active `key` (disarming once triggered or overridden by manual
    /// scroll or [`Tx::scroll_to_bottom`](crate::Tx::scroll_to_bottom) while `key` is already
    /// past `top_offset`), and re-arms automatically when `key` changes or this guard is omitted
    /// and re-applied. Same-frame manual wheel, touch, or keyboard scroll supersedes it, and
    /// scrolling back to the bottom re-attaches `stick_bottom` follow cleanly. Empty, missing,
    /// exiting, or unmounted keys are quiet no-ops; non-finite `top_offset` normalizes to `0.0`.
    ///
    /// Observe detachment with [`Self::on_at_bottom_if`], [`Self::on_scroll_tail_gap_if`], or
    /// [`Self::on_scroll_offset`] (`ScrollSource::Programmatic`).
    #[inline]
    pub fn stick_bottom_stop_at(mut self, key: impl Into<Rc<str>>, top_offset: f32) -> Self {
        self.set_stick_bottom_stop_at(key, top_offset);
        self
    }
    /// [`El::stick_bottom_stop_at`] in place. Passing an empty `key` clears any prior guard.
    pub fn set_stick_bottom_stop_at(&mut self, key: impl Into<Rc<str>>, top_offset: f32) -> &mut Self {
        let key: Rc<str> = key.into();
        if key.is_empty() {
            if self.cold.stick_bottom_stop.is_some() {
                self.cold_mut().stick_bottom_stop = None;
            }
            return self;
        }
        let top_offset = if top_offset.is_finite() && top_offset != 0.0 { top_offset } else { 0.0 };
        self.cold_mut().stick_bottom_stop = Some((key, top_offset));
        self
    }
    /// Opts a horizontal-only scroll viewport ([`El::scroll_x`]) into scrolling horizontally on an
    /// unconsumed, non-precise, purely vertical mouse wheel (`dx == 0`, `dy != 0`, `!precise`,
    /// without `Ctrl` or `Shift`). Defaults to `false` for Chromium parity.
    ///
    /// Wheel-down advances logically toward the end (later items) in both `Flow::Ltr` and
    /// `Flow::Rtl`, using the normal wheel glide and curve. When the viewport does not overflow or
    /// is already at its end in the wheel direction, the wheel chains to any enclosing vertical
    /// scroller. Trackpad/precise gestures, `Shift`+wheel, `Ctrl`+wheel, and two-axis
    /// ([`El::scroll_xy`]) viewports are unaffected.
    #[inline]
    pub fn scroll_x_wheel(mut self, enabled: bool) -> Self {
        self.set_scroll_x_wheel(enabled);
        self
    }
    /// [`El::scroll_x_wheel`] in place.
    pub fn set_scroll_x_wheel(&mut self, enabled: bool) -> &mut Self {
        self.cold_mut().scroll_edges.x_wheel = enabled;
        self
    }
    /// A wheel over this element turns the scroll viewport keyed `key` (or the nearest one
    /// containing it) instead of starting on what is drawn here: an overlay scroll bar's track,
    /// which draws over its viewport's edge but sits beside it in the tree, so a wheel there
    /// would otherwise find no scroller above it. The viewport's wheel is then Chromium's, whose
    /// scrollbar belongs to its scroller: it scrolls this viewport on the axis the wheel turned,
    /// and chains on up from it when that one is at its end. A press or drag here still does
    /// whatever this element's handlers do, and an [`El::on_wheel`] handler under the pointer still
    /// hears the wheel first: this decides where a wheel the handlers leave scrolls, not who hears
    /// it, and a handler on the named viewport itself doesn't, since the pointer is over this
    /// element rather than the viewport.
    ///
    /// `key` names an element as [`Cx::layout`](crate::Cx::layout) does, here and in the other
    /// scroll requests, and is resolved in this element's own place: looked up inside this element
    /// itself, then inside its parent, then its parent's parent and so on, the first that holds
    /// such an element wins. So two panes that key their viewports alike (a chat and a sidebar
    /// both with `list`, or every wide markdown table, each keyed `scroll`) each take the wheel
    /// over their own bar. Nothing keyed `key` leaves the wheel as it was.
    #[cfg_attr(debug_assertions, track_caller)]
    #[inline]
    pub fn wheel_scrolls(mut self, key: impl Into<String>) -> Self {
        self.set_wheel_scrolls(key);
        self
    }
    /// [`El::wheel_scrolls`] in place.
    pub fn set_wheel_scrolls(&mut self, key: impl Into<String>) -> &mut Self {
        self.cold_mut().wheel_scrolls = Some(key.into().into_boxed_str());
        self
    }
}

/// How a scroll viewport's edges fade with the content hidden under them ([`El::scroll_fade`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScrollFade {
    width: f32,
    style: FadeStyle,
}

/// The parts of a [`ScrollFade`] besides its width, kept on the viewport.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct FadeStyle {
    /// The fade is as wide as what's hidden, up to its width, rather than full width at a
    /// strength that follows it.
    pub(crate) feather: bool,
    pub(crate) linear: bool,
    /// Optional interior `(position, alpha)` stops in `(0, 1)` for a piecewise-linear ramp
    /// anchored at `(0, 0)` and `(1, 1)` (matching CSS `mask-image: linear-gradient(...)`).
    pub(crate) stops: Option<[(f32, f32); 3]>,
    /// The top fade starts under the header stuck there, for the rows of that header's section.
    pub(crate) below_sticky: bool,
    /// Only the bottom (or right) edge follows the scroll; the other keeps the viewport's clip.
    pub(crate) end_only: bool,
    /// Points hidden at which a strength fade is full; 0 for 15.
    pub(crate) full_at: f32,
    /// The end edge's own fade (`ScrollFade::with_end`): its width, ramp and full-at.
    pub(crate) end: Option<EndFade>,
}

/// How the end edge (bottom, or right) fades when it differs from the start (`ScrollFade::with_end`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct EndFade {
    pub(crate) width: f32,
    pub(crate) linear: bool,
    pub(crate) stops: Option<[(f32, f32); 3]>,
    pub(crate) full_at: f32,
}

impl FadeStyle {
    pub(crate) const SMOOTH: FadeStyle = FadeStyle { feather: false, linear: false, stops: None, below_sticky: false, end_only: false, full_at: 0.0, end: None };

    /// The style and width (points) the edge with `end` set fades by: the end edge's own when
    /// [`ScrollFade::with_end`] gave it one.
    pub(crate) fn edge(self, width: f32, end: bool) -> (FadeStyle, f32) {
        match self.end.filter(|_| end) {
            Some(e) => (FadeStyle { linear: e.linear, stops: e.stops, full_at: e.full_at, end: None, ..self }, e.width),
            None => (self, width),
        }
    }

    /// Packs any explicit piecewise-linear stops on this fade or its `end` fade into two exact
    /// 24-bit `f32` integers for `Globals::flags[2..4]` (`1/200` quantization, exact for CSS
    /// quarter/percent stops like `(0.25, 0.16), (0.5, 0.5), (0.75, 0.84)`).
    pub(crate) fn packed_stops(self) -> Option<[f32; 2]> {
        let end_stops = self.end.and_then(|e| e.stops);
        if let (Some(a), Some(b)) = (self.stops, end_stops) {
            debug_assert_eq!(a, b, "ScrollFade::stops supports one explicit stop curve per window; start and end fades differ");
        }
        let [(t1, a1), (t2, a2), (t3, a3)] = self.stops.or(end_stops)?;
        let q = |v: f32| (v.clamp(0.0, 1.0) * 200.0).round() as u32;
        let lo = q(t1) | (q(a1) << 8) | (q(t2) << 16);
        let hi = q(a2) | (q(t3) << 8) | (q(a3) << 16);
        Some([lo as f32, hi as f32])
    }
}

impl ScrollFade {
    /// Each edge fades over `width` points (16-32 reads well) at a strength that follows the
    /// content hidden under it, full once 15 points are hidden: the edge itself shows
    /// `1 - strength`. A viewport at its top (or bottom, or stuck to it) shows that edge hard.
    /// Desktop's search lists fade so (`search-list.tsx`).
    pub fn strength(width: f32) -> Self {
        ScrollFade { width: width.clamp(0.0, 65504.0), style: FadeStyle::SMOOTH }
    }
    /// Each edge feathers by as much as is hidden under it, up to `max` points, on a linear ramp
    /// from nothing at the edge: CSS `mask-image: linear-gradient(transparent, black
    /// min(max, scrollTop))`, as Desktop's vertical tabs do. It appears and leaves without a jump.
    pub fn feather(max: f32) -> Self {
        ScrollFade { width: max.clamp(0.0, 65504.0), style: FadeStyle { feather: true, linear: true, ..FadeStyle::SMOOTH } }
    }
    /// A [`Self::strength`] fade is full once `points` are hidden, rather than 15: a small value
    /// shows the whole fade as soon as anything is hidden, as a mask a scroll listener toggles
    /// on and off does (Desktop's projects list).
    pub fn full_at(mut self, points: f32) -> Self {
        self.style.full_at = points.max(0.01);
        self
    }
    /// Only the end the content runs on past (the bottom, or the right of a sideways viewport)
    /// follows the scroll; the start keeps the viewport's own [`El::clip_fade`] or
    /// [`El::clip_fade_linear`], such as a fixed fade over a field's top padding.
    pub fn end_only(mut self) -> Self {
        self.style.end_only = true;
        self
    }
    /// Ramps alpha linearly across the fade, as a CSS `linear-gradient` mask does, rather than
    /// on smoothstep.
    pub fn linear(mut self) -> Self {
        self.style.linear = true;
        self.style.stops = None;
        self
    }
    /// Ramps alpha piecewise-linearly through up to three interior `(position, alpha)` stops in
    /// `[0, 1]`, anchored at `(0, 0)` (edge) and `(1, 1)` (full width), matching multi-stop CSS
    /// `mask-image: linear-gradient(...)` masks (such as `[(0.25, 0.16), (0.5, 0.5), (0.75, 0.84)]`).
    ///
    /// Stops are sorted by `position` and must have non-decreasing `alpha` (checked with
    /// `debug_assert!` and clamped monotonically in release builds so partial-strength inversion
    /// stays exact). All explicit-stop fades active in a window share one per-frame stop curve;
    /// distinct stop curves in the same tree trigger a `debug_assert!`.
    pub fn stops(mut self, stops: &[(f32, f32)]) -> Self {
        let mut pts: Vec<(f32, f32)> = stops
            .iter()
            .filter(|&&(t, a)| t.is_finite() && a.is_finite())
            .map(|&(t, a)| (t.clamp(0.0, 1.0), a.clamp(0.0, 1.0)))
            .take(3)
            .collect();
        pts.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
        let mut max_a = 0.0f32;
        for pt in &mut pts {
            debug_assert!(pt.1 >= max_a, "ScrollFade::stops requires non-decreasing alpha (got {} after {max_a})", pt.1);
            max_a = max_a.max(pt.1);
            pt.1 = max_a;
        }
        let mut arr = [(1.0, 1.0); 3];
        for (slot, pt) in arr.iter_mut().zip(pts) {
            *slot = pt;
        }
        self.style.linear = false;
        self.style.stops = Some(arr);
        self
    }
    /// The top fade starts under the [`El::sticky_top`] header stuck at the viewport's top, for
    /// the rows of that header's section (the header's later siblings), at the strength of what
    /// the section hides under the header; a header being pushed away by the next leaves the
    /// rows clear, and the incoming one starts clear. With no header stuck, the viewport's own
    /// top fades. Desktop's palettes fade their sections so (`search-list.css`), drawing the
    /// fade over the rows in the list's surface colour.
    pub fn below_sticky(mut self) -> Self {
        self.style.below_sticky = true;
        self
    }
    /// The end edge (the bottom, or the right of a sideways viewport) fades as `end` does, with
    /// its own width, ramp and strength, while the start keeps this fade: Desktop's model dialog
    /// fades its rows 16 points under a stuck header on an eased curve but 24 points at its bottom
    /// on a linear mask (`search-list.css`). Only `end`'s width, ramp and full-at count.
    pub fn with_end(mut self, end: ScrollFade) -> Self {
        self.style.end = Some(EndFade { width: end.width, linear: end.style.linear, stops: end.style.stops, full_at: end.style.full_at });
        self
    }
}

/// A vertical scroll viewport.
///
/// Use [`ScrollSpec::default`] for a plain vertical scroll view and [`ScrollSpec::stick_bottom`]
/// for a chat or log transcript that follows its bottom:
///
/// ```
/// # use rune::{ScrollSpec, col};
/// let list = col().scroll(ScrollSpec::default());
/// let log = col().scroll(ScrollSpec::stick_bottom());
/// # let _ = (list, log);
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ScrollSpec {
    /// Follow the end: while scrolled to the bottom, growth keeps the bottom in view, and a new
    /// viewport opens at the bottom on its first frame. When the content is a growth stack, room
    /// the viewport gains at its bottom (a composer shrinking under it) is held under the last
    /// row and closes on the stack's spring once its rows stop growing, so a send only moves
    /// the rows up.
    pub stick_bottom: bool,
}

impl ScrollSpec {
    /// A vertical scroll viewport that follows its content's bottom, for chat and log
    /// transcripts (`ScrollSpec { stick_bottom: true }`).
    ///
    /// ```
    /// # use rune::{ScrollSpec, col};
    /// let transcript = col().scroll(ScrollSpec::stick_bottom());
    /// # let _ = transcript;
    /// ```
    pub const fn stick_bottom() -> Self {
        Self { stick_bottom: true }
    }
}

/// Configuration for edge auto-scroll of a scroll viewport during an in-app drag
/// ([`El::scroll_drag_auto_scroll`]).
///
/// By default every scroll viewport ([`El::scroll`], [`El::scroll_x`], [`El::scroll_xy`])
/// auto-scrolls while an active in-app payload drag ([`El::on_drag_payload`] /
/// [`El::drag_payload`]) holds the pointer inside its edge band:
///
/// - **Edge zone**: `min(edge_zone, extent * max_zone_fraction)` points along each scroll axis
///   (default `48.0` points, capped at `1/3` of the viewport's visible extent so the center stays
///   stationary).
/// - **Speed curve**: `min_speed + (max_speed - min_speed) * (depth / zone)^2` points per second
///   (default `0.0` min speed, `900.0` points/second max speed), reaching full `max_speed` at or
///   past the edge.
/// - **Held `on_drag` presses**: off by default so sliders, scrubbers, and custom drag controls
///   are unaffected; opt in per viewport with [`DragAutoScroll::on_pointer_drag`].
///
/// Pass [`DragAutoScroll::disabled`] to [`El::scroll_drag_auto_scroll`] to turn edge auto-scroll
/// off on a specific viewport, or call [`DragAutoScroll::speed`] directly from custom drag logic
/// to share the exact same edge-zone and quadratic ramp curve.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DragAutoScroll {
    edge_zone: f32,
    max_speed: f32,
    min_speed: f32,
    max_zone_fraction: f32,
    on_pointer_drag: bool,
}

impl DragAutoScroll {
    /// Default distance from a viewport's edge where drag auto-scroll engages, in points.
    pub const DEFAULT_EDGE_ZONE: f32 = 48.0;
    /// Default maximum auto-scroll speed at or past the viewport edge, in points per second.
    pub const DEFAULT_MAX_SPEED: f32 = 900.0;
    /// Default cap on each edge zone as a fraction of the viewport's visible extent (`1/3`).
    pub const DEFAULT_MAX_ZONE_FRACTION: f32 = 1.0 / 3.0;

    /// Creates a drag auto-scroll configuration with the given `edge_zone` (points) and
    /// `max_speed` (points per second). Non-finite or negative values clamp to `0.0`.
    pub fn new(edge_zone: f32, max_speed: f32) -> Self {
        Self {
            edge_zone: if edge_zone.is_finite() { edge_zone.max(0.0) } else { 0.0 },
            max_speed: if max_speed.is_finite() { max_speed.max(0.0) } else { 0.0 },
            min_speed: 0.0,
            max_zone_fraction: Self::DEFAULT_MAX_ZONE_FRACTION,
            on_pointer_drag: false,
        }
    }

    /// Disables drag edge auto-scroll on the scroll viewport.
    pub const fn disabled() -> Self {
        Self {
            edge_zone: 0.0,
            max_speed: 0.0,
            min_speed: 0.0,
            max_zone_fraction: 0.0,
            on_pointer_drag: false,
        }
    }

    /// Sets the edge activation zone width in points (non-finite or negative values clamp to `0.0`).
    pub fn edge_zone(mut self, points: f32) -> Self {
        self.edge_zone = if points.is_finite() { points.max(0.0) } else { 0.0 };
        self
    }

    /// Sets the maximum scroll speed at or past the viewport edge, in points per second.
    pub fn max_speed(mut self, points_per_sec: f32) -> Self {
        self.max_speed = if points_per_sec.is_finite() { points_per_sec.max(0.0) } else { 0.0 };
        if self.min_speed > self.max_speed {
            self.min_speed = self.max_speed;
        }
        self
    }

    /// Sets the minimum scroll speed right inside the edge zone, in points per second (clamped to
    /// `[0.0, max_speed]`).
    pub fn min_speed(mut self, points_per_sec: f32) -> Self {
        let clamped = if points_per_sec.is_finite() { points_per_sec.max(0.0) } else { 0.0 };
        self.min_speed = clamped.min(self.max_speed);
        self
    }

    /// Caps each edge zone to at most `fraction` of the viewport's visible extent along that axis
    /// (clamped to `[0.0, 0.5]`; default `1/3`).
    pub fn max_zone_fraction(mut self, fraction: f32) -> Self {
        self.max_zone_fraction = if fraction.is_finite() { fraction.clamp(0.0, 0.5) } else { 0.0 };
        self
    }

    /// Also auto-scrolls this viewport while any [`El::on_drag`] pointer press is held inside its
    /// edge zone (off by default).
    pub const fn on_pointer_drag(mut self, enabled: bool) -> Self {
        self.on_pointer_drag = enabled;
        self
    }

    /// Whether edge auto-scroll is enabled (positive edge zone, speed, and zone fraction).
    #[inline]
    pub fn is_enabled(&self) -> bool {
        self.edge_zone > 0.0 && self.max_speed > 0.0 && self.max_zone_fraction > 0.0
    }

    /// Whether held [`El::on_drag`] presses may also drive edge auto-scroll on this viewport.
    #[inline]
    pub const fn allows_pointer_drag(&self) -> bool {
        self.on_pointer_drag
    }

    /// Configured edge activation zone width in points.
    #[inline]
    pub const fn edge_zone_points(&self) -> f32 {
        self.edge_zone
    }

    /// Configured maximum scroll speed in points per second.
    #[inline]
    pub const fn max_speed_points(&self) -> f32 {
        self.max_speed
    }

    /// Configured minimum scroll speed in points per second.
    #[inline]
    pub const fn min_speed_points(&self) -> f32 {
        self.min_speed
    }

    /// Configured maximum fraction of the viewport extent each edge zone may occupy.
    #[inline]
    pub const fn max_zone_fraction_value(&self) -> f32 {
        self.max_zone_fraction
    }

    /// Computes the signed auto-scroll speed (points per second) along one axis for a pointer at
    /// `pointer` relative to visible viewport edges `edge_start..edge_end`.
    ///
    /// Negative speeds scroll toward `edge_start` (up / left); positive speeds scroll toward
    /// `edge_end` (down / right). Returns `0.0` when disabled, invalid, or in the stationary
    /// center dead zone.
    pub fn speed(&self, pointer: f32, edge_start: f32, edge_end: f32) -> f32 {
        if !self.is_enabled()
            || !pointer.is_finite()
            || !edge_start.is_finite()
            || !edge_end.is_finite()
        {
            return 0.0;
        }
        let extent = edge_end - edge_start;
        if extent <= 0.0 {
            return 0.0;
        }
        let zone = self.edge_zone.min(extent * self.max_zone_fraction);
        if zone <= 0.0 {
            return 0.0;
        }
        let min_speed = self.min_speed.clamp(0.0, self.max_speed);
        let max_speed = self.max_speed;
        if pointer < edge_start + zone {
            let t = ((edge_start + zone - pointer) / zone).clamp(0.0, 1.0);
            -(min_speed + (max_speed - min_speed) * t * t)
        } else if pointer > edge_end - zone {
            let t = ((pointer - (edge_end - zone)) / zone).clamp(0.0, 1.0);
            min_speed + (max_speed - min_speed) * t * t
        } else {
            0.0
        }
    }
}

impl Default for DragAutoScroll {
    fn default() -> Self {
        Self {
            edge_zone: Self::DEFAULT_EDGE_ZONE,
            max_speed: Self::DEFAULT_MAX_SPEED,
            min_speed: 0.0,
            max_zone_fraction: Self::DEFAULT_MAX_ZONE_FRACTION,
            on_pointer_drag: false,
        }
    }
}

/// A scroll viewport's content-aware edges: `El::scroll_edge_fade`, `El::scroll_margin`,
/// `El::scroll_anchor`, `El::no_scroll_anchor` and `El::scroll_drag_auto_scroll`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct ScrollEdges {
    /// Fade width (points) for the top and bottom edges; 0 for none.
    pub(crate) fade: f32,
    /// How the fade follows the content hidden under each edge (`El::scroll_fade`).
    pub(crate) fade_style: FadeStyle,
    /// Space `Tx::scroll_into_view` leaves between a revealed row and the viewport's edge.
    pub(crate) margin: f32,
    /// The viewport keeps its top row where it is when content above it changes.
    pub(crate) anchor: bool,
    /// Excludes this element and its subtree from anchor selection, or disables automatic scroll
    /// anchoring on a scroll viewport or virtual list (`El::no_scroll_anchor`).
    pub(crate) no_anchor: bool,
    /// Preserves vertical scroll proportion (`offset / max`) across viewport resizes for
    /// non-sticky, non-anchored viewports backed by `El::virtual_rows` + `El::virtual_row_heights`.
    pub(crate) resize_proportion: bool,
    /// Opts a horizontal-only viewport (`El::scroll_x`) into scrolling sideways on plain vertical
    /// non-precise mouse wheels (`El::scroll_x_wheel`).
    pub(crate) x_wheel: bool,
    /// Explicit drag edge auto-scroll configuration (`None` = default for active payload drags).
    pub(crate) drag_auto_scroll: Option<DragAutoScroll>,
}

/// The axes a scroll viewport moves on: `El::scroll` (vertical), `El::scroll_x`, `El::scroll_xy`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ScrollAxes {
    #[default]
    Y,
    X,
    Both,
}

impl ScrollAxes {
    pub(crate) fn x(self) -> bool { self != ScrollAxes::Y }
    pub(crate) fn y(self) -> bool { self != ScrollAxes::X }
    /// Whether it moves on the horizontal axis (`true`) or the vertical one.
    pub(crate) fn has(self, horizontal: bool) -> bool { if horizontal { self.x() } else { self.y() } }
}

mod snap;
pub use snap::*;

pub(crate) type AtBottomFn = Rc<dyn Fn(crate::states::States<'_>, bool) -> bool>;
pub(crate) type VisibleRowsFn = Rc<dyn Fn(crate::states::States<'_>, std::ops::Range<usize>) -> bool>;

#[cfg(test)]
#[path = "scroll_tests.rs"]
mod tests;
