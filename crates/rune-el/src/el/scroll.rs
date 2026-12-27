//! Scroll viewport builders: the axes a viewport moves on, its bottom callbacks, edge fades
//! and reveal margin.

use super::*;
use crate::el::layout::{el_cold_setters, el_setter_pairs};

impl El {
    #[cfg_attr(debug_assertions, track_caller)]
    fn viewport(
        &mut self,
        spec: ScrollSpec,
        axes: ScrollAxes,
        x: rune_layout::prelude::Overflow,
        y: rune_layout::prelude::Overflow,
    ) {
        let mut spec = spec;
        if axes.y() && self.cold.maintain_visible.and_then(|m| m.threshold()).is_some() {
            spec.stick_bottom = true;
        }
        let cold = self.cold_mut();
        cold.scroll = Some(spec);
        cold.scroll_axes = axes;
        #[cfg(debug_assertions)]
        {
            cold.scroll_source = Some(std::panic::Location::caller());
        }
        self.style.set_overflow(x, y);
    }

    el_setter_pairs! {
        /// A vertical scroll viewport over its children.
        ///
        /// The viewport needs a bounded height to scroll: a fixed `.h(..)`, or a `.grow(1.0)` share
        /// of a parent whose height is itself bounded. Every flex column between that bounded
        /// ancestor and the viewport needs `.min_h(0.0)`, or it grows to fit the content and the
        /// viewport never overflows. Debug builds warn once per call site when a viewport inside a
        /// `.grow()` container resolves to 0 pt tall while its content is not.
        #[cfg_attr(debug_assertions, track_caller)]
        [fn(e)] scroll /
        /// [`El::scroll`] in place.
        #[cfg_attr(debug_assertions, track_caller)]
        set_scroll(spec: ScrollSpec) => {
            e.viewport(spec, ScrollAxes::Y, rune_layout::prelude::Overflow::Hidden, rune_layout::prelude::Overflow::Scroll);
        };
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
        [fn(e)] scroll_x /
        /// [`El::scroll_x`] in place.
        #[cfg_attr(debug_assertions, track_caller)]
        set_scroll_x() => {
            e.viewport(ScrollSpec::default(), ScrollAxes::X, rune_layout::prelude::Overflow::Scroll, rune_layout::prelude::Overflow::Hidden);
        };
        /// A viewport that scrolls both ways over its children (a wide timeline, a large
        /// table): [`El::scroll`] and [`El::scroll_x`] together. A trackpad gesture moves it along
        /// the axis it starts on, as AppKit's predominant-axis scrolling does. It keeps the
        /// `stick_bottom` of an earlier [`El::scroll`] call. Needs a bounded height like
        /// [`El::scroll`]. The content takes its natural width as in [`El::scroll_x`] and its
        /// natural height.
        #[cfg_attr(debug_assertions, track_caller)]
        [fn(e)] scroll_xy /
        /// [`El::scroll_xy`] in place.
        #[cfg_attr(debug_assertions, track_caller)]
        set_scroll_xy() => {
            let spec = e.cold.scroll.unwrap_or_default();
            e.viewport(spec, ScrollAxes::Both, rune_layout::prelude::Overflow::Scroll, rune_layout::prelude::Overflow::Scroll);
        };
        /// On a scroll viewport ([`El::scroll`], [`El::scroll_x`], or [`El::scroll_xy`]), configures
        /// edge auto-scroll during an active in-app or external drag (see [`DragAutoScroll`]).
        ///
        /// By default every scroll viewport auto-scrolls while an in-app payload drag
        /// ([`El::on_drag_payload`] / [`El::drag_payload`]) or an external OS drag (files, text,
        /// handles, or MIME offers) holds the pointer near its edges. Pass
        /// [`DragAutoScroll::new`] to tune the edge zone and speed curve,
        /// [`DragAutoScroll::on_pointer_drag`] to also auto-scroll during held [`El::on_drag`] presses,
        /// or [`DragAutoScroll::disabled`] to turn edge auto-scroll off on this viewport.
        [fn(e)] scroll_drag_auto_scroll / set_scroll_drag_auto_scroll(config: DragAutoScroll) => {
            e.cold_mut().scroll_edges.drag_auto_scroll = Some(config);
        };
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
        [fn(e)] scroll_resize_proportion / set_scroll_resize_proportion(enabled: bool) => {
            e.cold_mut().scroll_edges.resize_proportion = enabled;
        };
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
        [fn(e)] stick_bottom_stop_at /
        /// [`El::stick_bottom_stop_at`] in place. Passing an empty `key` clears any prior guard.
        set_stick_bottom_stop_at(key: impl Into<Rc<str>>, top_offset: f32) => e.set_stick_bottom_stop_at_inner(key.into(), top_offset);
    }
    #[inline(never)] fn set_stick_bottom_stop_at_inner(&mut self, key: Rc<str>, top_offset: f32) {
        if key.is_empty() {
            if self.cold.stick_bottom_stop.is_some() { self.cold_mut().stick_bottom_stop = None; }
        } else {
            let top_offset = if top_offset.is_finite() && top_offset != 0.0 { top_offset } else { 0.0 };
            self.cold_mut().stick_bottom_stop = Some((key, top_offset));
        }
    }
    el_setter_pairs! {
        /// Opts a horizontal-only scroll viewport ([`El::scroll_x`]) into scrolling horizontally on an
        /// unconsumed, non-precise, purely vertical mouse wheel (`dx == 0`, `dy != 0`, `!precise`,
        /// without `Ctrl` or `Shift`). Defaults to `false` for Chromium parity.
        ///
        /// Wheel-down advances logically toward the end (later items) in both `Flow::Ltr` and
        /// `Flow::Rtl`, using the normal wheel glide and curve. When the viewport does not overflow or
        /// is already at its end in the wheel direction, the wheel chains to any enclosing vertical
        /// scroller. Trackpad/precise gestures, `Shift`+wheel, `Ctrl`+wheel, and two-axis
        /// ([`El::scroll_xy`]) viewports are unaffected.
        [fn(e)] scroll_x_wheel / set_scroll_x_wheel(enabled: bool) => {
            e.cold_mut().scroll_edges.x_wheel = enabled;
        };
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
        [fn(e)] wheel_scrolls / set_wheel_scrolls(key: impl Into<String>) => e.set_wheel_scrolls_inner(key.into());
    }
    #[inline(never)] fn set_wheel_scrolls_inner(&mut self, key: String) {
        self.cold_mut().wheel_scrolls = Some(key.into_boxed_str()); }

    el_cold_setters! {
        /// On a scroll viewport, fade its edges with the content hidden under them, as `fade`
        /// describes: [`ScrollFade::strength`] (as [`El::scroll_edge_fade`]), a
        /// [`ScrollFade::feather`] as wide as what's hidden, linear ramps, or a top fade under the
        /// header stuck there. Everything [`El::scroll_edge_fade`] says of sticky elements, explicit
        /// masks and [`El::scroll_margin`] applies.
        [el(e)] scroll_fade(fade: ScrollFade) => {
            if fade.style.has_blur() { rune_core::render_used::mark_layer_effects(); rune_core::render_used::mark_effect_warm(); } else { rune_core::render_used::mark_layer_isolation(); } let edges = &mut e.cold_mut().scroll_edges;
            edges.fade = fade.width;
            edges.fade_style = fade.style;
        };
        /// On a scroll viewport, the space [`Tx::scroll_into_view`] leaves between a revealed row and
        /// the edge it scrolls to, like CSS `scroll-padding`. The content's own ends still stop flush.
        /// For independent per-edge insets, use [`El::scroll_margin_sides`] or [`El::scroll_padding_sides`].
        [el(e)] scroll_margin(pts: f32) => e.cold_mut().scroll_edges.margin = pts.max(0.0);
        /// On a scroll viewport, per-edge reveal insets `[top, right, bottom, left]` in points for
        /// [`Tx::scroll_into_view`], focus reveals, and caret reveals. Shares storage with
        /// [`El::scroll_padding_sides`] (CSS `scroll-padding`) and overrides [`El::scroll_margin`].
        /// Negative and non-finite values clamp to `0.0`; the content's own ends still stop flush.
        [el(e)] scroll_margin_sides(sides: [f32; 4]) => e.set_scroll_padding_sides(sides);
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
        [el(e)] scroll_anchor() => {
            let edges = &mut e.cold_mut().scroll_edges;
            edges.anchor |= ScrollEdges::ANCHOR_VIEWPORT;
            edges.no_anchor = false;
        };
        /// On a virtual list ([`El::virtual_rows`], [`El::virtual_cols`], [`El::virtual_grid`], or
        /// [`El::virtualize`]) or its scroll viewport, restricts automatic scroll anchoring to
        /// commits where the list is scrolled past its start edge (`offset > 0.5` pt).
        ///
        /// At the start edge (`offset <= 0.5` pt), rows prepended or replaced at the top show
        /// immediately instead of holding the prior first row in place. Once scrolled past `0.5` pt,
        /// automatic anchoring engages as usual to keep the reading position stable when new rows
        /// arrive above the viewport. Composes with [`El::scroll_anchor`] in either order;
        /// [`El::no_scroll_anchor`] overrides both. Explicit queries ([`Tx::read_anchor`],
        /// [`Tx::read_anchors`]) still report the first visible row at offset `0.0`.
        ///
        /// ```
        /// # use rune::{GrowthSpec, ScrollSpec, col};
        /// let list = col().scroll(ScrollSpec::default()).child(
        ///     col().growth(GrowthSpec::default()).scroll_anchor_off_top().virtualize(32.0),
        /// );
        /// # let _ = list;
        /// ```
        [el(e)] scroll_anchor_off_top() => {
            let edges = &mut e.cold_mut().scroll_edges;
            edges.anchor |= ScrollEdges::ANCHOR_OFF_TOP;
            edges.no_anchor = false;
        };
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
        [el(e)] no_scroll_anchor() => {
            let edges = &mut e.cold_mut().scroll_edges;
            edges.anchor = 0;
            edges.no_anchor = true;
        };
    }

    /// On a scroll viewport, called with whether it shows its bottom (within a point): once
    /// after its first layout, then only when that changes, never per frame. Pair with
    /// [`Tx::scroll_to_bottom`] for a "jump to latest" button.
    #[inline] pub fn on_at_bottom<S: 'static>(self, f: impl Fn(&mut S, bool) + 'static) -> Self {
        self.on_at_bottom_if(move |s, at| {
            f(s, at);
            true
        })
    }

    #[inline(never)]
    fn set_on_at_bottom_inner(mut self, f: AtBottomFn) -> Self {
        rune_core::render_used::mark_layer_isolation(); self.handlers.on_at_bottom = Some(f);
        self
    }

    #[inline(never)]
    fn set_on_growth_settled_inner(mut self, f: crate::el::PressFn) -> Self {
        rune_core::render_used::mark_layer_isolation(); self.handlers.on_growth_settled = Some(f);
        self
    }

    #[inline(never)]
    fn set_on_far_from_bottom_inner(
        mut self,
        min: f32,
        frame: Option<&str>,
        f: AtBottomFn,
    ) -> Self {
        rune_core::render_used::mark_layer_isolation(); let basis = frame.map_or(FarFromBottomBasis::Viewport, |k| {
            FarFromBottomBasis::Frame(Rc::from(k))
        });
        self.handlers.on_far_from_bottom = Some((min, basis, f));
        self
    }

    #[inline(never)]
    fn set_on_scroll_tail_gap_inner(mut self, margin: f32, f: AtBottomFn) -> Self {
        rune_core::render_used::mark_layer_isolation(); self.handlers.on_far_from_bottom = Some((margin.max(0.0), FarFromBottomBasis::Fixed, f));
        self
    }

    #[inline(never)]
    fn set_on_near_top_inner(mut self, threshold: f32, f: AtBottomFn) -> Self {
        rune_core::render_used::mark_layer_isolation(); self.handlers.on_near_top = Some((threshold.max(0.0), f));
        self
    }

    /// Like [`Self::on_at_bottom`], but a report that returns false does not rebuild the view.
    /// The first report after mounting can confirm state the app already drew.
    #[inline] pub fn on_at_bottom_if<S: 'static>(
        self,
        f: impl Fn(&mut S, bool) -> bool + 'static,
    ) -> Self {
        self.set_on_at_bottom_inner(super::handlers::zst_cache::cached_on_at_bottom::<S, _>(f))
    }

    /// On a row inside a growth stack, called once on the exact frame its `GrowTrack` finishes
    /// moving and its bottom feather clears to zero (never while climbing).
    #[inline] pub fn on_growth_settled<S: 'static>(self, f: impl Fn(&mut S) + 'static) -> Self {
        self.on_growth_settled_tx(move |s, _| f(s))
    }

    /// Like [`Self::on_growth_settled`], with `Tx` to schedule wakes or animations.
    #[inline] pub fn on_growth_settled_tx<S: 'static>(
        self,
        f: impl Fn(&mut S, &mut crate::Tx) + 'static,
    ) -> Self {
        self.set_on_growth_settled_inner(super::handlers::zst_cache::cached_on_growth_settled::<S, _>(f))
    }

    /// On a scroll viewport, called with whether it stands more than its own height, and at
    /// least `min` points, above its bottom: where a chat shows its "jump to latest" button and
    /// hides it again near the end. Once after its first layout, then only when that changes.
    ///
    /// To compare strictly against a fixed point distance without clamping to the viewport's
    /// height (for example `120.0` points on an `800.0`-point viewport), use
    /// [`Self::on_scroll_tail_gap`] or [`Self::on_scroll_tail_gap_if`].
    #[inline] pub fn on_far_from_bottom<S: 'static>(
        self,
        min: f32,
        f: impl Fn(&mut S, bool) + 'static,
    ) -> Self {
        self.on_far_from_bottom_if(min, None, move |s, far| {
            f(s, far);
            true
        })
    }

    /// [`El::on_far_from_bottom`] for a viewport that runs under a frame, the nearest ancestor
    /// keyed `frame` (a chat's pane, with a header and a dock over its scroll): far is more than
    /// the frame's height above the bottom, and at least `min`. The height is measured as it
    /// scrolls, so the view never reads it and a resize re-runs no view.
    #[inline] pub fn on_far_from_bottom_under<S: 'static>(
        self,
        min: f32,
        frame: &str,
        f: impl Fn(&mut S, bool) + 'static,
    ) -> Self {
        self.on_far_from_bottom_if(min, Some(frame), move |s, far| {
            f(s, far);
            true
        })
    }

    /// Like [`Self::on_far_from_bottom`] (under `frame` if given), but the callback returns
    /// whether its report changed the view. A stationary viewport still receives its first report.
    ///
    /// For a fixed point threshold that is not clamped to the viewport or frame height, use
    /// [`Self::on_scroll_tail_gap_if`].
    #[inline] pub fn on_far_from_bottom_if<S: 'static>(
        self,
        min: f32,
        frame: Option<&str>,
        f: impl Fn(&mut S, bool) -> bool + 'static,
    ) -> Self {
        self.set_on_far_from_bottom_inner(min, frame, super::handlers::zst_cache::cached_on_far_from_bottom::<S, _>(f))
    }

    /// On a scroll viewport, called with whether its scroll offset stands strictly more than
    /// `margin` points above the bottom (`end - offset > margin.max(0.0)`), without clamping
    /// `margin` up to the viewport height. Reported once after the first layout, then only when
    /// that boolean changes, never per frame.
    ///
    /// Shares the viewport's bottom-distance observer slot with [`Self::on_far_from_bottom`] and
    /// its variants (the last call wins). Use [`Self::on_scroll_tail_gap_if`] to suppress view
    /// rebuilds when the callback reports no change.
    #[inline] pub fn on_scroll_tail_gap<S: 'static>(
        self,
        margin: f32,
        f: impl Fn(&mut S, bool) + 'static,
    ) -> Self {
        self.on_scroll_tail_gap_if(margin, move |s, far| {
            f(s, far);
            true
        })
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
    #[inline] pub fn on_scroll_tail_gap_if<S: 'static>(
        self,
        margin: f32,
        f: impl Fn(&mut S, bool) -> bool + 'static,
    ) -> Self {
        self.set_on_scroll_tail_gap_inner(margin, super::handlers::zst_cache::cached_on_scroll_tail_gap::<S, _>(f))
    }

    /// On a scroll viewport, called with whether its vertical scroll offset stands strictly below
    /// `threshold` points from the top (`offset_y < threshold.max(0.0)`): once after its first
    /// layout, then only when that boolean changes, never per frame.
    #[inline] pub fn on_near_top<S: 'static>(
        self,
        threshold: f32,
        f: impl Fn(&mut S, bool) + 'static,
    ) -> Self {
        self.on_near_top_if(threshold, move |s, near| {
            f(s, near);
            true
        })
    }

    /// Like [`Self::on_near_top`], but the callback returns whether its report changed the view.
    /// Returning `false` triggers zero view rebuilds (including on the initial report after mount).
    /// Negative and `NaN` thresholds clamp to `0.0`.
    #[inline] pub fn on_near_top_if<S: 'static>(
        self,
        threshold: f32,
        f: impl Fn(&mut S, bool) -> bool + 'static,
    ) -> Self {
        self.set_on_near_top_inner(threshold, super::handlers::zst_cache::cached_on_near_top::<S, _>(f))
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
}

mod fade;
#[doc(hidden)] pub use fade::FadeStyle;
pub use fade::ScrollFade;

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

/// A scroll viewport's content-aware edges: `El::scroll_edge_fade`, `El::scroll_margin`,
/// `El::scroll_anchor`, `El::scroll_anchor_off_top`, `El::no_scroll_anchor` and
/// `El::scroll_drag_auto_scroll`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[doc(hidden)] pub struct ScrollEdges {
    /// Fade width (points) for the top and bottom edges; 0 for none.
    #[doc(hidden)] pub fade: f32,
    /// How the fade follows the content hidden under each edge (`El::scroll_fade`).
    #[doc(hidden)] pub fade_style: FadeStyle,
    /// Space `Tx::scroll_into_view` leaves between a revealed row and the viewport's edge.
    #[doc(hidden)] pub margin: f32,
    /// Anchoring bitmask (`ANCHOR_VIEWPORT` = `El::scroll_anchor`,
    /// `ANCHOR_OFF_TOP` = `El::scroll_anchor_off_top`).
    #[doc(hidden)] pub anchor: u8,
    /// Excludes this element and its subtree from anchor selection, or disables automatic scroll
    /// anchoring on a scroll viewport or virtual list (`El::no_scroll_anchor`).
    #[doc(hidden)] pub no_anchor: bool,
    /// Preserves vertical scroll proportion (`offset / max`) across viewport resizes for
    /// non-sticky, non-anchored viewports backed by `El::virtual_rows` + `El::virtual_row_heights`.
    #[doc(hidden)] pub resize_proportion: bool,
    /// Opts a horizontal-only viewport (`El::scroll_x`) into scrolling sideways on plain vertical
    /// non-precise mouse wheels (`El::scroll_x_wheel`).
    #[doc(hidden)] pub x_wheel: bool,
    /// Explicit drag edge auto-scroll configuration (`None` = default for active payload drags).
    #[doc(hidden)] pub drag_auto_scroll: Option<DragAutoScroll>,
    /// Horizontal overscroll behavior (`El::overscroll_behavior`, `El::overscroll_behavior_x`).
    #[doc(hidden)] pub overscroll_x: OverscrollBehavior,
    /// Vertical overscroll behavior (`El::overscroll_behavior`, `El::overscroll_behavior_y`).
    #[doc(hidden)] pub overscroll_y: OverscrollBehavior,
    /// Soft-keyboard dismissal policy on touch drags (`El::keyboard_dismiss_mode`).
    #[doc(hidden)] pub keyboard_dismiss: KeyboardDismissMode,
    /// Packed bitmask: bits `0..=1` allow bounce when content fits (`bit 0 = X`, `bit 1 = Y`,
    /// `El::always_bounce*`); bit `2` keeps direct touch momentum/rebound under Reduce Motion
    /// (`El::scroll_keep_under_reduced_motion`); bits `4..=6` store the allowed drag-to-scroll `PointerKind` mask
    /// XOR'd with `DRAG_KINDS_DEFAULT` (`Touch`) so `0` remains the default
    /// (`El::scroll_drag_pointer_kinds`, `El::scroll_mouse_drag`).
    #[doc(hidden)] pub always_bounce: u8,
}

impl ScrollEdges {
    /// Viewport anchoring bit for `anchor` (`El::scroll_anchor`).
    #[doc(hidden)] pub const ANCHOR_VIEWPORT: u8 = 1 << 0;
    /// Off-top virtual anchoring bit for `anchor` (`El::scroll_anchor_off_top`).
    #[doc(hidden)] pub const ANCHOR_OFF_TOP: u8 = 1 << 1;
    /// Horizontal bit for `always_bounce`.
    #[doc(hidden)] pub const ALWAYS_BOUNCE_X: u8 = 1 << 0;
    /// Vertical bit for `always_bounce`.
    #[doc(hidden)] pub const ALWAYS_BOUNCE_Y: u8 = 1 << 1;
    /// Both axes bitmask for `always_bounce`.
    #[doc(hidden)] pub const ALWAYS_BOUNCE_BOTH: u8 = Self::ALWAYS_BOUNCE_X | Self::ALWAYS_BOUNCE_Y;
    /// Bit in `always_bounce` keeping direct touch coast/rebound under Reduce Motion.
    #[doc(hidden)] pub const KEEP_UNDER_REDUCED_MOTION: u8 = 1 << 2;
    /// Mouse bit for scroll-drag pointer kinds (`El::scroll_drag_pointer_kinds`, `El::scroll_mouse_drag`).
    #[doc(hidden)] pub const DRAG_KIND_MOUSE: u8 = 1 << 0;
    /// Touch bit for scroll-drag pointer kinds (enabled by default).
    #[doc(hidden)] pub const DRAG_KIND_TOUCH: u8 = 1 << 1;
    /// Pen bit for scroll-drag pointer kinds.
    #[doc(hidden)] pub const DRAG_KIND_PEN: u8 = 1 << 2;
    const DRAG_KINDS_ALL: u8 = Self::DRAG_KIND_MOUSE | Self::DRAG_KIND_TOUCH | Self::DRAG_KIND_PEN;
    /// Default scroll-drag pointer kinds (`[PointerKind::Touch]`).
    #[doc(hidden)] pub const DRAG_KINDS_DEFAULT: u8 = Self::DRAG_KIND_TOUCH;
    const DRAG_KINDS_SHIFT: u8 = 4;
    const DRAG_KINDS_BITS: u8 = Self::DRAG_KINDS_ALL << Self::DRAG_KINDS_SHIFT;

    /// Whether viewport-level scroll anchoring (`El::scroll_anchor`) is enabled.
    #[inline]
    #[doc(hidden)] pub const fn viewport_anchor(&self) -> bool {
        (self.anchor & Self::ANCHOR_VIEWPORT) != 0
    }

    /// Whether off-top virtual scroll anchoring (`El::scroll_anchor_off_top`) is enabled.
    #[inline]
    #[doc(hidden)] pub const fn anchor_off_top(&self) -> bool {
        (self.anchor & Self::ANCHOR_OFF_TOP) != 0
    }

    /// Configured [`OverscrollBehavior`] on `horizontal` (`true` = X, `false` = Y).
    #[inline]
    #[doc(hidden)] pub const fn overscroll(&self, horizontal: bool) -> OverscrollBehavior {
        if horizontal {
            self.overscroll_x
        } else {
            self.overscroll_y
        }
    }

    /// Whether touch drags rubber-band on `horizontal` (`true` = X, `false` = Y) even when
    /// content fits inside the viewport.
    #[inline]
    #[doc(hidden)] pub const fn always_bounce(&self, horizontal: bool) -> bool {
        let bit = if horizontal { Self::ALWAYS_BOUNCE_X } else { Self::ALWAYS_BOUNCE_Y };
        (self.always_bounce & bit) != 0
    }

    /// Whether direct touch coast, rebound, and snap flings remain active under Reduce Motion.
    #[inline]
    #[doc(hidden)] pub const fn keep_under_reduced_motion(&self) -> bool {
        (self.always_bounce & Self::KEEP_UNDER_REDUCED_MOTION) != 0
    }

    #[inline]
    #[doc(hidden)] pub const fn drag_pointer_kind_bit(kind: crate::PointerKind) -> u8 {
        match kind {
            crate::PointerKind::Mouse => Self::DRAG_KIND_MOUSE,
            crate::PointerKind::Touch => Self::DRAG_KIND_TOUCH,
            crate::PointerKind::Pen => Self::DRAG_KIND_PEN,
        }
    }

    #[inline]
    #[doc(hidden)] pub fn drag_pointer_kinds_mask_from(
        kinds: impl IntoIterator<Item = crate::PointerKind>,
    ) -> u8 {
        kinds.into_iter().fold(0u8, |mask, kind| mask | Self::drag_pointer_kind_bit(kind))
    }

    #[inline]
    #[doc(hidden)] pub const fn drag_pointer_kinds_mask(&self) -> u8 {
        ((self.always_bounce & Self::DRAG_KINDS_BITS) >> Self::DRAG_KINDS_SHIFT) ^ Self::DRAG_KINDS_DEFAULT
    }

    #[inline]
    #[doc(hidden)] pub const fn with_drag_pointer_kinds_mask(cur_always_bounce: u8, mask: u8) -> u8 {
        let encoded = ((mask & Self::DRAG_KINDS_ALL) ^ Self::DRAG_KINDS_DEFAULT) << Self::DRAG_KINDS_SHIFT;
        (cur_always_bounce & !Self::DRAG_KINDS_BITS) | encoded
    }

    #[inline]
    #[doc(hidden)] pub const fn allows_drag_pointer_kind(&self, kind: crate::PointerKind) -> bool {
        (self.drag_pointer_kinds_mask() & Self::drag_pointer_kind_bit(kind)) != 0
    }
}

/// The axes a scroll viewport moves on: `El::scroll` (vertical), `El::scroll_x`, `El::scroll_xy`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum ScrollAxes {
    #[default]
    Y,
    X,
    Both,
}

impl ScrollAxes {
    #[doc(hidden)] pub fn x(self) -> bool {
        self != ScrollAxes::Y
    }
    #[doc(hidden)] pub fn y(self) -> bool {
        self != ScrollAxes::X
    }
    /// Whether it moves on the horizontal axis (`true`) or the vertical one.
    #[doc(hidden)] pub fn has(self, horizontal: bool) -> bool {
        if horizontal { self.x() } else { self.y() }
    }
}

mod drag_auto_scroll;
pub use drag_auto_scroll::DragAutoScroll;

mod drag_pointer_kinds;

mod keyboard_dismiss;
pub use keyboard_dismiss::KeyboardDismissMode;

mod maintain;
pub use maintain::MaintainVisibleContentPosition;

mod offset_chain;
mod key;
pub use key::KeyScroll;

mod overscroll;
pub use overscroll::OverscrollBehavior;

mod physics;
pub use physics::{
    HostMomentum, HostTrackpadScrollPhysics, ScrollMotion, ScrollPhysics, ScrollPhysicsBounds,
    SharedScrollPhysics, TouchScrollPhysics, TrackpadScrollPhysics, WebTrackpadScrollPhysics,
};

mod snap;
pub use snap::*;

/// Row index ranges currently visible in a virtual list's scroll viewport, reported to
/// [`El::on_visible_rows_detail`] and [`El::on_visible_rows_detail_handler`].
///
/// Both ranges are measured against the list's scroll viewport after applying any active stuck
/// leading/trailing sticky cover (such as [`El::sticky_top`] or [`El::sticky_bottom`]) combined
/// via `max` with any explicit [`El::visible_rows_inset`] leading and trailing insets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VisibleRows {
    /// Index range of rows that overlap the inset viewport (including partially visible edge
    /// rows). Empty ranges are normalized to `0..0`.
    pub overlapping: std::ops::Range<usize>,
    /// Index range of rows wholly contained within the inset viewport (within a 1 pt tolerance
    /// for fractional scroll offsets). Always a sub-range of `overlapping`; empty when no row
    /// fits completely inside the inset viewport (normalized to `0..0`).
    pub fully_visible: std::ops::Range<usize>,
}

impl Default for VisibleRows {
    #[inline]
    fn default() -> Self {
        Self {
            overlapping: 0..0,
            fully_visible: 0..0,
        }
    }
}

#[doc(hidden)] pub type AtBottomFn = Rc<dyn Fn(crate::states::States<'_>, bool) -> bool>;
pub type VisibleRowsFn =
    Rc<dyn Fn(crate::states::States<'_>, std::ops::Range<usize>) -> bool>;
#[doc(hidden)] pub type VisibleRowsDetailFn = Rc<dyn Fn(crate::states::States<'_>, VisibleRows) -> bool>;

impl crate::input::canvas_input::WheelEvent {
    /// Returns a copy with `dx` and `dy` rounded to the nearest physical pixel grid step for
    /// `scale_factor` (for example `2.0` on a Retina display). Leaves non-finite or `<= 0.0`
    /// `scale_factor` (and non-finite deltas) untouched.
    #[inline]
    pub fn snap_deltas(mut self, scale_factor: f32) -> Self {
        if scale_factor.is_finite() && scale_factor > 0.0 {
            if self.dx.is_finite() {
                self.dx = (self.dx * scale_factor).round() / scale_factor;
            }
            if self.dy.is_finite() {
                self.dy = (self.dy * scale_factor).round() / scale_factor;
            }
        }
        self
    }
}
