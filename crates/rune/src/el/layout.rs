//! Layout builders: size, padding, gaps, flex and grid placement, absolute pins, and the
//! pointer, cursor and hover handlers that sit with them.

use super::*;

mod place;
mod pointer;
mod spacing;

pub use place::{AlignContent, GridAutoFlow, JustifyItems, JustifySelf};

impl El {
    #[inline]
    pub fn w(mut self, w: f32) -> Self {
        self.set_w(w);
        self
    }
    /// [`El::w`] in place.
    #[inline]
    pub fn set_w(&mut self, w: f32) -> &mut Self {
        self.style.set_width(length(w));
        self
    }
    #[inline]
    pub fn h(mut self, h: f32) -> Self {
        self.set_h(h);
        self
    }
    /// [`El::h`] in place.
    #[inline]
    pub fn set_h(&mut self, h: f32) -> &mut Self {
        self.style.set_height(length(h));
        self
    }
    #[inline]
    pub fn size(mut self, w: f32, h: f32) -> Self {
        self.set_size(w, h);
        self
    }
    /// [`El::size`] in place.
    #[inline]
    pub fn set_size(&mut self, w: f32, h: f32) -> &mut Self {
        self.set_w(w).set_h(h)
    }
    /// Bind the element's laid-out width in logical points to a [`Live<f32>`](crate::Live)
    /// (also accepts [`Live::smooth`](crate::Live::smooth) / [`&Tween<f32>`](crate::Tween)).
    ///
    /// Updating the value inside a [`Tx::live_only`](crate::Tx::live_only) handler (or from
    /// another thread) patches only this element's Taffy width and runs layout, text reflow,
    /// scroll clamping, anchored overlays and paint in place—skipping `view()`, flattening and
    /// `apply()`. Unlike [`live_w_frac`](Self::live_w_frac), siblings reflow and wrapped text
    /// rebreaks smoothly. Values clamp to `0.0..=1_000_000.0` points (`NaN` writes to `Live<f32>`
    /// are ignored so the last valid width stands; non-finite decoded values are also ignored). When `view()` runs normally
    /// later (for example on drag release), layout reconciles cleanly with no jump.
    pub fn live_width(mut self, value: impl Into<crate::live::Binding<f32>>) -> Self {
        self.bind_live(crate::live::Bound::new(value, crate::live::Property::Width));
        self
    }
    /// Bind the element's laid-out height in logical points to a [`Live<f32>`](crate::Live)
    /// (also accepts [`Live::smooth`](crate::Live::smooth) / [`&Tween<f32>`](crate::Tween)).
    ///
    /// See [`live_width`](Self::live_width) for sanitization, reflow and reconciliation semantics.
    pub fn live_height(mut self, value: impl Into<crate::live::Binding<f32>>) -> Self {
        self.bind_live(crate::live::Bound::new(value, crate::live::Property::Height));
        self
    }
    /// Width over height, as CSS `aspect-ratio`: with one side set (or stretched by the parent)
    /// the other follows; a box with both sides set ignores it. A picture that sets only one
    /// side already takes its image's ratio ([`pixels`](Self::pixels)); use this for video or
    /// any other box. Anything not positive removes it.
    #[inline]
    pub fn aspect_ratio(mut self, ratio: f32) -> Self {
        self.set_aspect_ratio(ratio);
        self
    }
    /// [`El::aspect_ratio`] in place.
    #[inline]
    pub fn set_aspect_ratio(&mut self, ratio: f32) -> &mut Self {
        self.style.set_aspect_ratio((ratio.is_finite() && ratio > 0.0).then_some(ratio));
        self
    }
    /// The largest box at `ratio` (width over height) that fits the room the element is given,
    /// as SwiftUI's `.aspectRatio(ratio, contentMode: .fit)` or CSS `object-fit: contain` for
    /// the element itself. The room is the free space along the parent's main axis and its
    /// whole cross side, within `max_w` and `max_h`; siblings keep theirs, so a caption under
    /// a picture sits under the picture. The parent's alignment places the fitted box. Use it
    /// for a picture or video in a bounded cell: `el().aspect_fit(w / h).pixels_fit(p, Fill)`.
    /// In a column with no bounded height, bound it with `max_h`. It sets both sides, so `w`
    /// and `h` don't apply; anything not positive removes it.
    pub fn aspect_fit(mut self, ratio: f32) -> Self {
        let ratio = if ratio.is_finite() && ratio > 0.0 { ratio } else { 0.0 };
        if ratio > 0.0 || !self.cold.is_empty() {
            self.cold_mut().aspect_fit = ratio;
        }
        self
    }
    #[inline]
    pub fn w_full(mut self) -> Self {
        self.set_w_full();
        self
    }
    /// [`El::w_full`] in place.
    #[inline]
    pub fn set_w_full(&mut self) -> &mut Self {
        self.style.set_width(percent(1.0));
        self
    }
    /// Width as a fraction of the parent's (CSS `width: 40%` is `.w_frac(0.4)`).
    #[inline]
    pub fn w_frac(mut self, f: f32) -> Self {
        self.set_w_frac(f);
        self
    }
    /// [`El::w_frac`] in place.
    #[inline]
    pub fn set_w_frac(&mut self, f: f32) -> &mut Self {
        self.style.set_width(percent(f));
        self
    }
    /// Fit width to content without stretching across a column (CSS `width: fit-content`).
    ///
    /// Keeps `align-self` at `auto`, so a control hugs its content inside a stretching `col()`
    /// while still deferring to a parent's cross-axis alignment (such as `col().items_center()`
    /// or `row().center_y()`).
    ///
    /// ```
    /// # use rune::{row, text};
    /// # let _ =
    /// row().w_fit().px(12.0).child(text("Badge"))
    /// # ;
    /// ```
    #[inline]
    pub fn w_fit(mut self) -> Self {
        self.set_w_fit();
        self
    }
    /// [`El::w_fit`] in place.
    ///
    /// ```
    /// # use rune::row;
    /// let mut e = row();
    /// e.set_w_fit();
    /// ```
    #[inline]
    pub fn set_w_fit(&mut self) -> &mut Self {
        self.style.set_width(Dimension::fit_content());
        self
    }
    #[inline]
    pub fn h_full(mut self) -> Self {
        self.set_h_full();
        self
    }
    /// [`El::h_full`] in place.
    #[inline]
    pub fn set_h_full(&mut self) -> &mut Self {
        self.style.set_height(percent(1.0));
        self
    }
    /// Height as a fraction of the parent's (CSS `height: 40%` is `.h_frac(0.4)`).
    ///
    /// ```
    /// # use rune::{col, el};
    /// # let _ =
    /// col().h(200.0).child(el().h_frac(0.4))
    /// # ;
    /// ```
    #[inline]
    pub fn h_frac(mut self, f: f32) -> Self {
        self.set_h_frac(f);
        self
    }
    /// [`El::h_frac`] in place.
    ///
    /// ```
    /// # use rune::el;
    /// let mut e = el();
    /// e.set_h_frac(0.4);
    /// ```
    #[inline]
    pub fn set_h_frac(&mut self, f: f32) -> &mut Self {
        self.style.set_height(percent(f));
        self
    }
    /// Fit height to content without stretching across a row (CSS `height: fit-content`).
    ///
    /// Keeps `align-self` at `auto`, so a child hugs its content height inside a stretching
    /// `row()` while still deferring to a parent's cross-axis alignment (such as `row().center_y()`).
    ///
    /// ```
    /// # use rune::{col, text};
    /// # let _ =
    /// col().h_fit().py(6.0).child(text("Badge"))
    /// # ;
    /// ```
    #[inline]
    pub fn h_fit(mut self) -> Self {
        self.set_h_fit();
        self
    }
    /// [`El::h_fit`] in place.
    ///
    /// ```
    /// # use rune::col;
    /// let mut e = col();
    /// e.set_h_fit();
    /// ```
    #[inline]
    pub fn set_h_fit(&mut self) -> &mut Self {
        self.style.set_height(Dimension::fit_content());
        self
    }
    /// Hides this element and its entire subtree without unmounting it (like CSS `display: none`
    /// with retained state).
    ///
    /// When `hidden` is `true`:
    /// - **Layout:** takes zero space (`0×0`) and is excluded from parent flex/grid flow and gaps.
    /// - **State retention:** keeps the element and its descendants mounted so scroll offsets,
    ///   [`memo`](crate::memo) caches, virtual list row measurements, and text-field state survive
    ///   `hidden(true) -> hidden(false)` without cold rebuilds.
    /// - **Paint, input, focus, and accessibility:** emits zero paint instances, pauses running
    ///   loops and native views, blocks pointer hit-testing and text selection, removes the subtree
    ///   from Tab order (blurring any focus currently inside it), and omits it from AccessKit, the
    ///   web accessibility mirror, and static HTML export.
    /// - **Reveal:** setting `hidden(false)` snaps the subtree directly to its restored rect
    ///   instead of springing in from `0×0`, while visible siblings still reflow with their own
    ///   [`El::motion`].
    ///
    /// Use [`El::a11y_hidden`] to hide decorative elements only from assistive technology while
    /// still painting them, or [`El::inert`] to keep an element laid out and painted while making
    /// it non-interactive.
    #[inline]
    pub fn hidden(mut self, hidden: bool) -> Self {
        self.set_hidden(hidden);
        self
    }
    /// [`El::hidden`] in place.
    #[inline]
    pub fn set_hidden(&mut self, hidden: bool) -> &mut Self {
        self.style.set_hidden(hidden);
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum MinTrackBound {
    Length(f32),
    Auto,
    MinContent,
    MaxContent,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum MaxTrackBound {
    Length(f32),
    Auto,
    MinContent,
    MaxContent,
    Fr(f32),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum GridTrackSizing {
    MinShare,
    Auto,
    MinContent,
    MaxContent,
    FitContent(f32),
    Fr,
    MinMax(MinTrackBound, MaxTrackBound),
}

/// One track of an [`El::grid_columns`] or [`El::grid_rows`] grid.
///
/// Supports fixed point lengths ([`GridTrack::fixed`]), flexible shares ([`GridTrack::fr`],
/// [`GridTrack::new`]), intrinsic content sizing ([`GridTrack::auto`],
/// [`GridTrack::min_content`], [`GridTrack::max_content`], [`GridTrack::fit_content`]), and
/// bounded ranges ([`GridTrack::minmax`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GridTrack {
    pub min: f32,
    pub share: f32,
    sizing: GridTrackSizing,
}

impl Default for GridTrack {
    fn default() -> Self {
        Self::fixed(0.0)
    }
}

impl GridTrack {
    /// At least `min` points, and `share` of the axis (`minmax(min, share fr)` when `share > 0`,
    /// otherwise fixed `min`).
    pub const fn new(min: f32, share: f32) -> Self {
        GridTrack { min, share, sizing: GridTrackSizing::MinShare }
    }
    /// Exactly `width` points along the track's axis.
    pub const fn fixed(width: f32) -> Self {
        GridTrack { min: width, share: 0.0, sizing: GridTrackSizing::MinShare }
    }
    /// Flexible share of leftover space with an `auto` minimum (CSS `<share>fr`, equivalent to
    /// `minmax(auto, <share>fr)`). Use [`GridTrack::new`] with `min = 0.0` for
    /// `minmax(0, <share>fr)` when the track should shrink below its content's minimum size.
    pub const fn fr(share: f32) -> Self {
        GridTrack { min: 0.0, share, sizing: GridTrackSizing::Fr }
    }
    /// Content-sized track that grows to fill leftover space (CSS `auto`).
    pub const fn auto() -> Self {
        GridTrack { min: 0.0, share: 0.0, sizing: GridTrackSizing::Auto }
    }
    /// Smallest size that fits the track's contents with all soft wraps taken (CSS `min-content`).
    pub const fn min_content() -> Self {
        GridTrack { min: 0.0, share: 0.0, sizing: GridTrackSizing::MinContent }
    }
    /// Smallest size that fits the track's contents without soft wrapping (CSS `max-content`).
    pub const fn max_content() -> Self {
        GridTrack { min: 0.0, share: 0.0, sizing: GridTrackSizing::MaxContent }
    }
    /// Content-sized track clamped to at most `max` points (CSS `fit-content(<max>px)`):
    /// `max(min-content, min(max-content, max))`.
    pub const fn fit_content(max: f32) -> Self {
        GridTrack { min: 0.0, share: 0.0, sizing: GridTrackSizing::FitContent(max) }
    }
    /// Bounded track sizing (CSS `minmax(min, max)`).
    ///
    /// Pass [`GridTrack::fixed`], [`GridTrack::auto`], [`GridTrack::min_content`], or
    /// [`GridTrack::max_content`] for `min`, and any of those or [`GridTrack::fr`] for `max`.
    pub const fn minmax(min: GridTrack, max: GridTrack) -> Self {
        let min_bound = min.as_min_bound();
        let max_bound = max.as_max_bound();
        let min_val = match min_bound {
            MinTrackBound::Length(v) => v,
            _ => 0.0,
        };
        let share_val = match max_bound {
            MaxTrackBound::Fr(s) => s,
            _ => 0.0,
        };
        GridTrack {
            min: min_val,
            share: share_val,
            sizing: GridTrackSizing::MinMax(min_bound, max_bound),
        }
    }

    const fn as_min_bound(self) -> MinTrackBound {
        match self.sizing {
            GridTrackSizing::MinShare => MinTrackBound::Length(self.min),
            GridTrackSizing::Auto | GridTrackSizing::FitContent(_) | GridTrackSizing::Fr => MinTrackBound::Auto,
            GridTrackSizing::MinContent => MinTrackBound::MinContent,
            GridTrackSizing::MaxContent => MinTrackBound::MaxContent,
            GridTrackSizing::MinMax(min, _) => min,
        }
    }

    const fn as_max_bound(self) -> MaxTrackBound {
        match self.sizing {
            GridTrackSizing::MinShare => {
                if self.share > 0.0 && self.share < f32::INFINITY {
                    MaxTrackBound::Fr(self.share)
                } else {
                    MaxTrackBound::Length(self.min)
                }
            }
            GridTrackSizing::Auto => MaxTrackBound::Auto,
            GridTrackSizing::MinContent => MaxTrackBound::MinContent,
            GridTrackSizing::MaxContent => MaxTrackBound::MaxContent,
            GridTrackSizing::FitContent(max) => MaxTrackBound::Length(max),
            GridTrackSizing::Fr => MaxTrackBound::Fr(self.share),
            GridTrackSizing::MinMax(_, max) => max,
        }
    }

    pub(crate) fn to_taffy(self) -> TrackSizingFunction {
        let non_neg = |v: f32| if v.is_finite() { v.max(0.0) } else { 0.0 };
        match self.sizing {
            GridTrackSizing::MinShare => {
                let min = non_neg(self.min);
                if self.share.is_finite() && self.share > 0.0 {
                    minmax(MinTrackSizingFunction::length(min), MaxTrackSizingFunction::fr(self.share))
                } else {
                    TrackSizingFunction::from_length(min)
                }
            }
            GridTrackSizing::Auto => TrackSizingFunction::AUTO,
            GridTrackSizing::MinContent => TrackSizingFunction::MIN_CONTENT,
            GridTrackSizing::MaxContent => TrackSizingFunction::MAX_CONTENT,
            GridTrackSizing::FitContent(max) => TrackSizingFunction::fit_content(LengthPercentage::length(non_neg(max))),
            GridTrackSizing::Fr => TrackSizingFunction::from_fr(non_neg(self.share)),
            GridTrackSizing::MinMax(min_b, max_b) => {
                let min = match min_b {
                    MinTrackBound::Length(v) => MinTrackSizingFunction::length(non_neg(v)),
                    MinTrackBound::Auto => MinTrackSizingFunction::auto(),
                    MinTrackBound::MinContent => MinTrackSizingFunction::min_content(),
                    MinTrackBound::MaxContent => MinTrackSizingFunction::max_content(),
                };
                let max = match max_b {
                    MaxTrackBound::Length(v) => MaxTrackSizingFunction::length(non_neg(v)),
                    MaxTrackBound::Auto => MaxTrackSizingFunction::auto(),
                    MaxTrackBound::MinContent => MaxTrackSizingFunction::min_content(),
                    MaxTrackBound::MaxContent => MaxTrackSizingFunction::max_content(),
                    MaxTrackBound::Fr(s) => MaxTrackSizingFunction::fr(non_neg(s)),
                };
                minmax(min, max)
            }
        }
    }
}

/// What [`El::bind_path`] can attach once an element's resolved tree path is known: chained
/// pointer, hover and scroll-offset handlers, and overlay children.
#[doc(hidden)]
#[derive(Default)]
pub struct PathBind {
    #[allow(clippy::type_complexity)]
    pub(crate) on_pointer_move: Option<Rc<dyn Fn(PointerEvent, &mut Tx)>>,
    #[allow(clippy::type_complexity)]
    pub(crate) on_hover_change: Option<Rc<dyn Fn(bool, &mut Tx)>>,
    pub(crate) on_scroll_offset: Option<ScrollOffsetFn>,
    #[cfg(debug_assertions)]
    pub(crate) pointer_move_site: Option<&'static std::panic::Location<'static>>,
    #[cfg(debug_assertions)]
    pub(crate) hover_change_site: Option<&'static std::panic::Location<'static>>,
    pub(crate) children: Vec<El>,
}

impl PathBind {
    #[track_caller]
    pub fn on_pointer_move_any(&mut self, f: impl Fn(PointerEvent, &mut Tx) + 'static) -> &mut Self {
        self.on_pointer_move = Some(match self.on_pointer_move.take() {
            Some(prev) => Rc::new(move |p, tx| {
                prev(p, tx);
                let prev_live = std::mem::take(&mut tx.live_only);
                let prev_local = prev_live || std::mem::take(&mut tx.local_only);
                f(p, tx);
                let next_local = tx.stays_local();
                tx.live_only &= prev_live;
                tx.local_only = !tx.live_only && prev_local && next_local;
            }),
            None => Rc::new(f),
        });
        #[cfg(debug_assertions)]
        { self.pointer_move_site = Some(std::panic::Location::caller()); }
        self
    }

    #[track_caller]
    pub fn on_hover_change_any(&mut self, f: impl Fn(bool, &mut Tx) + 'static) -> &mut Self {
        self.on_hover_change = Some(match self.on_hover_change.take() {
            Some(prev) => Rc::new(move |inside, tx| {
                prev(inside, tx);
                let prev_live = std::mem::take(&mut tx.live_only);
                let prev_local = prev_live || std::mem::take(&mut tx.local_only);
                f(inside, tx);
                let next_local = tx.stays_local();
                tx.live_only &= prev_live;
                tx.local_only = !tx.live_only && prev_local && next_local;
            }),
            None => Rc::new(f),
        });
        #[cfg(debug_assertions)]
        { self.hover_change_site = Some(std::panic::Location::caller()); }
        self
    }

    pub fn on_scroll_offset(&mut self, f: impl Fn(crate::ScrollPos) + 'static) -> &mut Self {
        self.on_scroll_offset = Some(match self.on_scroll_offset.take() {
            Some(prev) => Rc::new(move |at| {
                prev(at);
                f(at);
            }),
            None => Rc::new(f),
        });
        self
    }

    pub fn child(&mut self, child: El) -> &mut Self {
        self.children.push(child);
        self
    }
}
