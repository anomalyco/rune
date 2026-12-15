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
        x: taffy::Overflow,
        y: taffy::Overflow,
    ) {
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
            e.viewport(spec, ScrollAxes::Y, taffy::Overflow::Hidden, taffy::Overflow::Scroll);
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
            e.viewport(ScrollSpec::default(), ScrollAxes::X, taffy::Overflow::Scroll, taffy::Overflow::Hidden);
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
            e.viewport(spec, ScrollAxes::Both, taffy::Overflow::Scroll, taffy::Overflow::Scroll);
        };
        /// On a scroll viewport ([`El::scroll`], [`El::scroll_x`], or [`El::scroll_xy`]), configures
        /// edge auto-scroll during an active in-app drag (see [`DragAutoScroll`]).
        ///
        /// By default every scroll viewport auto-scrolls while an in-app payload drag
        /// ([`El::on_drag_payload`] / [`El::drag_payload`]) holds the pointer near its edges. Pass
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
        set_stick_bottom_stop_at(key: impl Into<Rc<str>>, top_offset: f32) => {
            let key: Rc<str> = key.into();
            if key.is_empty() {
                if e.cold.stick_bottom_stop.is_some() {
                    e.cold_mut().stick_bottom_stop = None;
                }
            } else {
                let top_offset = if top_offset.is_finite() && top_offset != 0.0 { top_offset } else { 0.0 };
                e.cold_mut().stick_bottom_stop = Some((key, top_offset));
            }
        };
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
        [fn(e)] wheel_scrolls / set_wheel_scrolls(key: impl Into<String>) => {
            e.cold_mut().wheel_scrolls = Some(key.into().into_boxed_str());
        };
    }

    el_cold_setters! {
        /// On a scroll viewport, fade its edges with the content hidden under them, as `fade`
        /// describes: [`ScrollFade::strength`] (as [`El::scroll_edge_fade`]), a
        /// [`ScrollFade::feather`] as wide as what's hidden, linear ramps, or a top fade under the
        /// header stuck there. Everything [`El::scroll_edge_fade`] says of sticky elements, explicit
        /// masks and [`El::scroll_margin`] applies.
        [el(e)] scroll_fade(fade: ScrollFade) => {
            rune_render::layers::register_layer_effects(); rune_render::effect_warm::register_effect_warm(); let edges = &mut e.cold_mut().scroll_edges;
            edges.fade = fade.width;
            edges.fade_style = fade.style;
        };
        /// On a scroll viewport, the space [`Tx::scroll_into_view`] leaves between a revealed row and
        /// the edge it scrolls to, like CSS `scroll-padding`. The content's own ends still stop flush.
        [el(e)] scroll_margin(pts: f32) => e.cold_mut().scroll_edges.margin = pts.max(0.0);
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
            edges.anchor = true;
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
            edges.anchor = false;
            edges.no_anchor = true;
        };
    }

    /// On a scroll viewport, called with whether it shows its bottom (within a point): once
    /// after its first layout, then only when that changes, never per frame. Pair with
    /// [`Tx::scroll_to_bottom`] for a "jump to latest" button.
    pub fn on_at_bottom<S: 'static>(self, f: impl Fn(&mut S, bool) + 'static) -> Self {
        self.on_at_bottom_if(move |s, at| {
            f(s, at);
            true
        })
    }

    #[inline(never)]
    fn set_on_at_bottom_inner(mut self, f: AtBottomFn) -> Self {
        self.handlers.on_at_bottom = Some(f);
        self
    }

    #[inline(never)]
    fn set_on_growth_settled_inner(mut self, f: crate::el::PressFn) -> Self {
        self.handlers.on_growth_settled = Some(f);
        self
    }

    #[inline(never)]
    fn set_on_far_from_bottom_inner(
        mut self,
        min: f32,
        frame: Option<&str>,
        f: AtBottomFn,
    ) -> Self {
        let basis = frame.map_or(FarFromBottomBasis::Viewport, |k| {
            FarFromBottomBasis::Frame(Rc::from(k))
        });
        self.handlers.on_far_from_bottom = Some((min, basis, f));
        self
    }

    #[inline(never)]
    fn set_on_scroll_tail_gap_inner(mut self, margin: f32, f: AtBottomFn) -> Self {
        self.handlers.on_far_from_bottom = Some((margin.max(0.0), FarFromBottomBasis::Fixed, f));
        self
    }

    #[inline(never)]
    fn set_on_near_top_inner(mut self, threshold: f32, f: AtBottomFn) -> Self {
        self.handlers.on_near_top = Some((threshold.max(0.0), f));
        self
    }

    /// Like [`Self::on_at_bottom`], but a report that returns false does not rebuild the view.
    /// The first report after mounting can confirm state the app already drew.
    pub fn on_at_bottom_if<S: 'static>(
        self,
        f: impl Fn(&mut S, bool) -> bool + 'static,
    ) -> Self {
        self.set_on_at_bottom_inner(Rc::new(move |s, at| f(downcast::<S>(s), at)))
    }

    /// On a row inside a growth stack, called once on the exact frame its `GrowTrack` finishes
    /// moving and its bottom feather clears to zero (never while climbing).
    pub fn on_growth_settled<S: 'static>(self, f: impl Fn(&mut S) + 'static) -> Self {
        self.on_growth_settled_tx(move |s, _| f(s))
    }

    /// Like [`Self::on_growth_settled`], with `Tx` to schedule wakes or animations.
    pub fn on_growth_settled_tx<S: 'static>(
        self,
        f: impl Fn(&mut S, &mut crate::Tx) + 'static,
    ) -> Self {
        self.set_on_growth_settled_inner(Rc::new(move |s, tx| f(downcast::<S>(s), tx)))
    }

    /// On a scroll viewport, called with whether it stands more than its own height, and at
    /// least `min` points, above its bottom: where a chat shows its "jump to latest" button and
    /// hides it again near the end. Once after its first layout, then only when that changes.
    ///
    /// To compare strictly against a fixed point distance without clamping to the viewport's
    /// height (for example `120.0` points on an `800.0`-point viewport), use
    /// [`Self::on_scroll_tail_gap`] or [`Self::on_scroll_tail_gap_if`].
    pub fn on_far_from_bottom<S: 'static>(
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
    pub fn on_far_from_bottom_under<S: 'static>(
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
    pub fn on_far_from_bottom_if<S: 'static>(
        self,
        min: f32,
        frame: Option<&str>,
        f: impl Fn(&mut S, bool) -> bool + 'static,
    ) -> Self {
        self.set_on_far_from_bottom_inner(min, frame, Rc::new(move |s, far| f(downcast::<S>(s), far)))
    }

    /// On a scroll viewport, called with whether its scroll offset stands strictly more than
    /// `margin` points above the bottom (`end - offset > margin.max(0.0)`), without clamping
    /// `margin` up to the viewport height. Reported once after the first layout, then only when
    /// that boolean changes, never per frame.
    ///
    /// Shares the viewport's bottom-distance observer slot with [`Self::on_far_from_bottom`] and
    /// its variants (the last call wins). Use [`Self::on_scroll_tail_gap_if`] to suppress view
    /// rebuilds when the callback reports no change.
    pub fn on_scroll_tail_gap<S: 'static>(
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
    pub fn on_scroll_tail_gap_if<S: 'static>(
        self,
        margin: f32,
        f: impl Fn(&mut S, bool) -> bool + 'static,
    ) -> Self {
        self.set_on_scroll_tail_gap_inner(margin, Rc::new(move |s, far| f(downcast::<S>(s), far)))
    }

    /// On a scroll viewport, called with whether its vertical scroll offset stands strictly below
    /// `threshold` points from the top (`offset_y < threshold.max(0.0)`): once after its first
    /// layout, then only when that boolean changes, never per frame.
    pub fn on_near_top<S: 'static>(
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
    pub fn on_near_top_if<S: 'static>(
        self,
        threshold: f32,
        f: impl Fn(&mut S, bool) -> bool + 'static,
    ) -> Self {
        self.set_on_near_top_inner(threshold, Rc::new(move |s, near| f(downcast::<S>(s), near)))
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
pub(crate) use fade::FadeStyle;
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

#[inline]
fn clamp_non_neg_finite(v: f32) -> f32 {
    if v.is_finite() { v.max(0.0) } else { 0.0 }
}

macro_rules! drag_auto_scroll_getters {
    ($( $(#[$m:meta])* $f:ident : $T:ty => $field:ident; )*) => {
        $(
            $(#[$m])*
            #[inline]
            pub const fn $f(&self) -> $T {
                self.$field
            }
        )*
    };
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
            edge_zone: clamp_non_neg_finite(edge_zone),
            max_speed: clamp_non_neg_finite(max_speed),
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
        self.edge_zone = clamp_non_neg_finite(points);
        self
    }

    /// Sets the maximum scroll speed at or past the viewport edge, in points per second.
    pub fn max_speed(mut self, points_per_sec: f32) -> Self {
        self.max_speed = clamp_non_neg_finite(points_per_sec);
        if self.min_speed > self.max_speed {
            self.min_speed = self.max_speed;
        }
        self
    }

    /// Sets the minimum scroll speed right inside the edge zone, in points per second (clamped to
    /// `[0.0, max_speed]`).
    pub fn min_speed(mut self, points_per_sec: f32) -> Self {
        self.min_speed = clamp_non_neg_finite(points_per_sec).min(self.max_speed);
        self
    }

    /// Caps each edge zone to at most `fraction` of the viewport's visible extent along that axis
    /// (clamped to `[0.0, 0.5]`; default `1/3`).
    pub fn max_zone_fraction(mut self, fraction: f32) -> Self {
        self.max_zone_fraction = if fraction.is_finite() {
            fraction.clamp(0.0, 0.5)
        } else {
            0.0
        };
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

    drag_auto_scroll_getters! {
        /// Whether held [`El::on_drag`] presses may also drive edge auto-scroll on this viewport.
        allows_pointer_drag: bool => on_pointer_drag;
        /// Configured edge activation zone width in points.
        edge_zone_points: f32 => edge_zone;
        /// Configured maximum scroll speed in points per second.
        max_speed_points: f32 => max_speed;
        /// Configured minimum scroll speed in points per second.
        min_speed_points: f32 => min_speed;
        /// Configured maximum fraction of the viewport extent each edge zone may occupy.
        max_zone_fraction_value: f32 => max_zone_fraction;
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
    /// Horizontal overscroll behavior (`El::overscroll_behavior`, `El::overscroll_behavior_x`).
    pub(crate) overscroll_x: OverscrollBehavior,
    /// Vertical overscroll behavior (`El::overscroll_behavior`, `El::overscroll_behavior_y`).
    pub(crate) overscroll_y: OverscrollBehavior,
    /// Soft-keyboard dismissal policy on touch drags (`El::keyboard_dismiss_mode`).
    pub(crate) keyboard_dismiss: KeyboardDismissMode,
    /// Axis bitmask (`bit 0 = X`, `bit 1 = Y`) allowing touch bounce when content fits
    /// (`El::always_bounce`, `El::always_bounce_x`, `El::always_bounce_y`).
    pub(crate) always_bounce: u8,
}

impl ScrollEdges {
    /// Horizontal bit for `always_bounce`.
    pub(crate) const ALWAYS_BOUNCE_X: u8 = 1 << 0;
    /// Vertical bit for `always_bounce`.
    pub(crate) const ALWAYS_BOUNCE_Y: u8 = 1 << 1;
    /// Both axes bitmask for `always_bounce`.
    pub(crate) const ALWAYS_BOUNCE_BOTH: u8 = Self::ALWAYS_BOUNCE_X | Self::ALWAYS_BOUNCE_Y;

    /// Configured [`OverscrollBehavior`] on `horizontal` (`true` = X, `false` = Y).
    #[inline]
    pub(crate) const fn overscroll(&self, horizontal: bool) -> OverscrollBehavior {
        if horizontal {
            self.overscroll_x
        } else {
            self.overscroll_y
        }
    }

    /// Whether touch drags rubber-band on `horizontal` (`true` = X, `false` = Y) even when
    /// content fits inside the viewport.
    #[inline]
    pub(crate) const fn always_bounce(&self, horizontal: bool) -> bool {
        let bit = if horizontal { Self::ALWAYS_BOUNCE_X } else { Self::ALWAYS_BOUNCE_Y };
        (self.always_bounce & bit) != 0
    }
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
    pub(crate) fn x(self) -> bool {
        self != ScrollAxes::Y
    }
    pub(crate) fn y(self) -> bool {
        self != ScrollAxes::X
    }
    /// Whether it moves on the horizontal axis (`true`) or the vertical one.
    pub(crate) fn has(self, horizontal: bool) -> bool {
        if horizontal { self.x() } else { self.y() }
    }
}

mod keyboard_dismiss;
pub use keyboard_dismiss::KeyboardDismissMode;

mod overscroll;
pub use overscroll::OverscrollBehavior;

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

pub(crate) type AtBottomFn = Rc<dyn Fn(crate::states::States<'_>, bool) -> bool>;
pub(crate) type VisibleRowsFn =
    Rc<dyn Fn(crate::states::States<'_>, std::ops::Range<usize>) -> bool>;
pub(crate) type VisibleRowsDetailFn = Rc<dyn Fn(crate::states::States<'_>, VisibleRows) -> bool>;

#[cfg(test)]
#[path = "scroll_tests.rs"]
mod tests;
