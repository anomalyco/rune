//! Layout builders: size, padding, gaps, flex and grid placement, absolute pins, and the
//! pointer, cursor and hover handlers that sit with them.

use super::*;

mod animated;
mod contents;
mod place;
mod pointer;
mod spacing;
pub use place::{AlignContent, GridAutoFlow, JustifyItems, JustifySelf};
pub use spacing::{col_reverse, row_reverse};

macro_rules! el_setter_pairs {
    (@fn [$(#[$meta:meta])*] [] $name:ident / $set_name:ident ($($arg:ident : $ty:ty),*) $e:ident $body:expr) => {
        $(#[$meta])*
        #[inline]
        pub fn $name(mut self, $($arg: $ty),*) -> Self {
            self.$set_name($($arg),*);
            self
        }
        #[doc = concat!("[`El::", stringify!($name), "`] in place.")]
        #[inline]
        pub fn $set_name(&mut self, $($arg: $ty),*) -> &mut Self {
            let $e = self;
            $body;
            $e
        }
    };
    (@fn [$(#[$meta:meta])*] [$(#[$set_meta:meta])+] $name:ident / $set_name:ident ($($arg:ident : $ty:ty),*) $e:ident $body:expr) => {
        $(#[$meta])*
        #[inline]
        pub fn $name(mut self, $($arg: $ty),*) -> Self {
            self.$set_name($($arg),*);
            self
        }
        $(#[$set_meta])+
        #[inline]
        pub fn $set_name(&mut self, $($arg: $ty),*) -> &mut Self {
            let $e = self;
            $body;
            $e
        }
    };
    (@one [$(#[$meta:meta])*] [$(#[$set_meta:meta])*] [style($call:ident)] $name:ident / $set_name:ident ($($arg:ident : $ty:ty),*) $(=> $($val:expr),+)?) => {
        $crate::el::layout::el_setter_pairs!(
            @fn [$(#[$meta])*] [$(#[$set_meta])*] $name / $set_name ($($arg : $ty),*) e {
                e.style.$call($($($val),+)?);
            }
        );
    };
    (@one [$(#[$meta:meta])*] [$(#[$set_meta:meta])*] [fn($e:ident)] $name:ident / $set_name:ident ($($arg:ident : $ty:ty),*) => $body:expr) => {
        $crate::el::layout::el_setter_pairs!(
            @fn [$(#[$meta])*] [$(#[$set_meta])*] $name / $set_name ($($arg : $ty),*) $e $body
        );
    };
    ($(
        $(#[$meta:meta])*
        [$($spec:tt)+] $name:ident / $(#[$set_meta:meta])* $set_name:ident ($($arg:ident : $ty:ty),* $(,)?) $(=> $($val:expr),+)?;
    )*) => {
        $(
            $crate::el::layout::el_setter_pairs!(
                @one [$(#[$meta])*] [$(#[$set_meta])*] [$($spec)+] $name / $set_name ($($arg : $ty),*) $(=> $($val),+)?
            );
        )*
    };
}

macro_rules! el_cold_setters {
    (@one $(#[$m:meta])* [style($call:ident)] $f:ident ($($a:ident : $T:ty),*) $(=> $val:expr)?) => {
        $(#[$m])* #[inline]
        pub fn $f(mut self, $($a: $T),*) -> Self { self.style.$call($($val)?); self }
    };
    (@one $(#[$m:meta])* [vis_flag($flag:ident)] $f:ident ()) => {
        $(#[$m])* #[inline]
        pub fn $f(mut self) -> Self { self.vis_flags.set($crate::el::VisualFlags::$flag, true); self }
    };
    (@one $(#[$m:meta])* [el_flag($flag:ident)] $f:ident ()) => {
        $(#[$m])* #[inline]
        pub fn $f(mut self) -> Self { self.flags.set($crate::el::ElFlags::$flag, true); self }
    };
    (@one $(#[$m:meta])* [vis_cold($field:ident)] $f:ident ($($a:ident : $T:ty),*) => $val:expr) => {
        $(#[$m])* #[inline]
        pub fn $f(mut self, $($a: $T),*) -> Self { self.vis.cold_mut().$field = $val; self }
    };
    (@one $(#[$m:meta])* [vis_cold_default($field:ident, $default:expr)] $f:ident ($($a:ident : $T:ty),*) => $val:expr) => {
        $(#[$m])* #[inline]
        pub fn $f(mut self, $($a: $T),*) -> Self {
            let v = $val;
            if self.vis.cold.$field != v { self.vis.cold_mut().$field = v; }
            self
        }
    };
    (@one $(#[$m:meta])* [vis_cold_opt($field:ident)] $f:ident ($($a:ident : $T:ty),*) => $val:expr) => {
        $(#[$m])* #[inline]
        pub fn $f(mut self, $($a: $T),*) -> Self {
            let v = $val;
            if self.vis.cold.$field != v { self.vis.cold_mut().$field = v; }
            self
        }
    };
    (@one $(#[$m:meta])* [shape_builder] $f:ident ($($a:ident : $T:ty),*) => $val:expr) => {
        $(#[$m])*
        pub fn $f(mut self, $($a: $T),*) -> Self {
            let cold = self.vis.cold_mut();
            cold.shape = None;
            cold.shape_builder = Some(std::rc::Rc::new($val));
            self
        }
    };
    (@one $(#[$m:meta])* [cold($field:ident)] $f:ident ($($a:ident : $T:ty),*) => $val:expr) => {
        $(#[$m])* #[inline]
        pub fn $f(mut self, $($a: $T),*) -> Self { self.cold_mut().$field = $val; self }
    };
    (@one $(#[$m:meta])* [live($Prop:ident)] $f:ident ($a:ident : $T:ty)) => {
        $(#[$m])*
        pub fn $f(mut self, $a: $T) -> Self {
            self.bind_live($crate::live::Bound::new($a, $crate::live::Property::$Prop));
            self
        }
    };
    (@one $(#[$m:meta])* [a11y($field:ident)] $f:ident ($($a:ident : $T:ty),*) => $val:expr) => {
        $(#[$m])* #[inline]
        pub fn $f(mut self, $($a: $T),*) -> Self {
            let v = $val;
            if self.cold.a11y.$field != v { self.cold_mut().a11y.$field = v; }
            self
        }
    };
    (@one $(#[$m:meta])* [a11y_more($field:ident)] $f:ident ($($a:ident : $T:ty),*) => $val:expr) => {
        $(#[$m])* #[inline]
        pub fn $f(mut self, $($a: $T),*) -> Self {
            let v = $val;
            if self.cold.a11y.more.as_deref().map_or(v.is_some(), |m| m.$field != v) {
                self.cold_mut().a11y.more().$field = v;
            }
            self
        }
    };
    (@one $(#[$m:meta])* [a11y_more_bool($field:ident)] $f:ident ($a:ident : $T:ty)) => {
        $(#[$m])* #[inline]
        pub fn $f(mut self, $a: $T) -> Self {
            if self.cold.a11y.more.as_deref().is_some_and(|m| m.$field) != $a {
                self.cold_mut().a11y.more().$field = $a;
            }
            self
        }
    };
    (@one $(#[$m:meta])* [a11y_more_str($field:ident)] $f:ident ($a:ident : $T:ty)) => {
        $(#[$m])*
        pub fn $f(mut self, $a: $T) -> Self {
            let s: String = $a.into();
            if s.is_empty() {
                if let Some(more) = self.cold.a11y.more.as_ref() && more.$field.is_some() {
                    self.cold_mut().a11y.more().$field = None;
                }
                return self;
            }
            self.cold_mut().a11y.more().$field = Some(s.into_boxed_str());
            self
        }
    };
    (@one $(#[$m:meta])* [focus($($field:ident).+)] $f:ident ($($a:ident : $T:ty),*) => $val:expr) => {
        $(#[$m])* #[inline]
        pub fn $f(mut self, $($a: $T),*) -> Self { self.cold_mut().focus.$($field).+ = $val; self }
    };
    (@one $(#[$m:meta])* [focus_bool($($field:ident).+)] $f:ident ($a:ident : $T:ty)) => {
        $(#[$m])* #[inline]
        pub fn $f(mut self, $a: $T) -> Self {
            if self.cold.focus.$($field).+ != $a { self.cold_mut().focus.$($field).+ = $a; }
            self
        }
    };
    (@one $(#[$m:meta])* [focus_default($($field:ident).+, $default:expr)] $f:ident ($a:ident : $T:ty)) => {
        $(#[$m])* #[inline]
        pub fn $f(mut self, $a: $T) -> Self {
            if self.cold.focus.$($field).+ != $a { self.cold_mut().focus.$($field).+ = $a; }
            self
        }
    };
    (@cb_ty key) => { $crate::el::InputKeyFn }; (@cb_ty key_preview) => { $crate::el::InputKeyFn };
    (@cb_ty step_limit) => { $crate::el::WindowFocusFn }; (@cb_ty set_value) => { $crate::el::SetValueFn };
    (@cb_ty on_focus_change) => { $crate::el::WindowFocusFn }; (@cb_ty on_focus_within_change) => { $crate::el::WindowFocusFn };
    (@cb_ty on_spellcheck_languages) => { $crate::el::LanguagesFn };
    (@cb_ty change) => { $crate::el::PressFn }; (@cb_ty selection_change) => { $crate::el::PressFn };
    (@cb_ty paste) => { $crate::el::InputPasteFn }; (@cb_ty copy) => { $crate::el::InputCopyFn };
    (@one $(#[$m:meta])* [focus_cb1($slot:ident)] $f:ident <$S:ident> ($cb:ident : $CbTy:ty)) => {
        $(#[$m])*
        pub fn $f<$S: 'static>(mut self, $cb: $CbTy) -> Self {
            struct Tag; type Slot = $crate::el::layout::el_cold_setters!(@cb_ty $slot);
            rune_core::render_used::mark_layer_isolation();
            self.cold_mut().focus.$slot = Some(<Slot as $crate::el::handlers::zst_cache::CachedHandler>::get_or_init::<Tag, $S, _>($cb, |f| -> Slot {
                std::rc::Rc::new(move |s, a, tx| f($crate::states::downcast::<$S>(s), a, tx))
            }));
            self
        }
    };
    (@one $(#[$m:meta])* [handlers_cb1($slot:ident)] $f:ident <$S:ident> ($cb:ident : $CbTy:ty)) => {
        $(#[$m])*
        pub fn $f<$S: 'static>(mut self, $cb: $CbTy) -> Self {
            struct Tag; type Slot = $crate::el::layout::el_cold_setters!(@cb_ty $slot);
            rune_core::render_used::mark_layer_isolation();
            self.handlers.$slot = Some(<Slot as $crate::el::handlers::zst_cache::CachedHandler>::get_or_init::<Tag, $S, _>($cb, |f| -> Slot {
                std::rc::Rc::new(move |s, a, tx| f($crate::states::downcast::<$S>(s), a, tx))
            }));
            self
        }
    };
    (@one $(#[$m:meta])* [handlers_any1($slot:ident)] $f:ident ($cb:ident : $CbTy:ty)) => {
        $(#[$m])*
        pub fn $f(mut self, $cb: $CbTy) -> Self {
            struct Tag; type Slot = $crate::el::layout::el_cold_setters!(@cb_ty $slot);
            rune_core::render_used::mark_layer_isolation();
            self.handlers.$slot = Some(<Slot as $crate::el::handlers::zst_cache::CachedHandler>::get_or_init::<Tag, (), _>($cb, |f| -> Slot {
                std::rc::Rc::new(move |_, a, tx| f(a, tx))
            }));
            self
        }
    };
    (@one $(#[$m:meta])* [input($inp:ident)] $f:ident ($($a:ident : $T:ty),*) => $body:expr) => {
        $(#[$m])* #[inline]
        pub fn $f(mut self, $($a: $T),*) -> Self {
            if let Some($inp) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
                $body;
            }
            self
        }
    };
    (@one $(#[$m:meta])* [input_cb0($slot:ident)] $f:ident <$S:ident> ($cb:ident : $CbTy:ty)) => {
        $(#[$m])*
        pub fn $f<$S: 'static>(mut self, $cb: $CbTy) -> Self {
            struct Tag; type Slot = $crate::el::layout::el_cold_setters!(@cb_ty $slot);
            rune_core::render_used::mark_layer_isolation();
            if let Some(input) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
                input.$slot = Some(<Slot as $crate::el::handlers::zst_cache::CachedHandler>::get_or_init::<Tag, $S, _>($cb, |f| -> Slot {
                    std::rc::Rc::new(move |s, tx| f($crate::states::downcast::<$S>(s), tx))
                }));
            }
            self
        }
    };
    (@one $(#[$m:meta])* [input_cb1($slot:ident)] $f:ident <$S:ident> ($cb:ident : $CbTy:ty)) => {
        $(#[$m])*
        pub fn $f<$S: 'static>(mut self, $cb: $CbTy) -> Self {
            struct Tag; type Slot = $crate::el::layout::el_cold_setters!(@cb_ty $slot);
            rune_core::render_used::mark_layer_isolation();
            if let Some(input) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
                input.$slot = Some(<Slot as $crate::el::handlers::zst_cache::CachedHandler>::get_or_init::<Tag, $S, _>($cb, |f| -> Slot {
                    std::rc::Rc::new(move |s, a, tx| f($crate::states::downcast::<$S>(s), a, tx))
                }));
            }
            self
        }
    };
    (@one $(#[$m:meta])* [text($t:ident)] $f:ident ($($a:ident : $T:ty),*) => $body:expr) => {
        $(#[$m])* #[inline]
        pub fn $f(mut self, $($a: $T),*) -> Self {
            if let Some($t) = &mut self.text {
                $body;
            }
            self
        }
    };
    (@one $(#[$m:meta])* [el($e:ident)] $f:ident ($($a:ident : $T:ty),*) => $body:expr) => {
        $(#[$m])* #[inline]
        pub fn $f(mut self, $($a: $T),*) -> Self {
            let $e = &mut self;
            $body;
            self
        }
    };
    ($(
        $(#[$meta:meta])*
        [$($spec:tt)+] $method:ident $(<$S:ident>)? ($($arg:ident : $ty:ty),* $(,)?) $(=> $rhs:expr)?;
    )*) => {
        $(
            $crate::el::layout::el_cold_setters!(
                @one $(#[$meta])* [$($spec)+] $method $(<$S>)? ($($arg : $ty),*) $(=> $rhs)?
            );
        )*
    };
}

pub(crate) use {el_cold_setters, el_setter_pairs};

impl El {
    el_setter_pairs! {
        [style(set_width)] w / set_w(w: f32) => length(w);
        [style(set_height)] h / set_h(h: f32) => length(h);
        [fn(e)] size / set_size(w: f32, h: f32) => { e.set_w(w); e.set_h(h); };
        /// Width over height, as CSS `aspect-ratio`: with one side set (or stretched by the parent)
        /// the other follows; a box with both sides set ignores it. A picture that sets only one
        /// side already takes its image's ratio ([`pixels`](Self::pixels)); use this for video or
        /// any other box. Anything not positive removes it.
        [style(set_aspect_ratio)] aspect_ratio / set_aspect_ratio(ratio: f32) =>
            (ratio.is_finite() && ratio > 0.0).then_some(ratio);
        [style(set_width)] w_full / set_w_full() => percent(1.0);
        /// Width as a fraction of the parent's (CSS `width: 40%` is `.w_frac(0.4)`).
        [style(set_width)] w_frac / set_w_frac(f: f32) => percent(f);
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
        [style(set_width)] w_fit /
        /// [`El::w_fit`] in place.
        ///
        /// ```
        /// # use rune::row;
        /// let mut e = row();
        /// e.set_w_fit();
        /// ```
        set_w_fit() => Dimension::fit_content();
        [style(set_height)] h_full / set_h_full() => percent(1.0);
        /// Height as a fraction of the parent's (CSS `height: 40%` is `.h_frac(0.4)`).
        ///
        /// ```
        /// # use rune::{col, el};
        /// # let _ =
        /// col().h(200.0).child(el().h_frac(0.4))
        /// # ;
        /// ```
        [style(set_height)] h_frac /
        /// [`El::h_frac`] in place.
        ///
        /// ```
        /// # use rune::el;
        /// let mut e = el();
        /// e.set_h_frac(0.4);
        /// ```
        set_h_frac(f: f32) => percent(f);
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
        [style(set_height)] h_fit /
        /// [`El::h_fit`] in place.
        ///
        /// ```
        /// # use rune::col;
        /// let mut e = col();
        /// e.set_h_fit();
        /// ```
        set_h_fit() => Dimension::fit_content();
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
        [style(set_hidden)] hidden / set_hidden(hidden: bool) => hidden;
    }

    el_cold_setters! {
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
        [live(Width)] live_width(value: impl Into<crate::live::Binding<f32>>);
        /// Bind the element's laid-out height in logical points to a [`Live<f32>`](crate::Live)
        /// (also accepts [`Live::smooth`](crate::Live::smooth) / [`&Tween<f32>`](crate::Tween)).
        ///
        /// See [`live_width`](Self::live_width) for sanitization, reflow and reconciliation semantics.
        [live(Height)] live_height(value: impl Into<crate::live::Binding<f32>>);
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
        let ratio = if ratio.is_finite() && ratio > 0.0 {
            ratio
        } else {
            0.0
        };
        if ratio > 0.0 || self.cold.aspect_fit != 0.0 {
            self.cold_mut().aspect_fit = ratio;
        }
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

macro_rules! grid_track_ctors {
    ($( $(#[$m:meta])* $f:ident ($($a:ident : $T:ty),*) => ($min:expr, $share:expr, $sizing:expr); )*) => {
        $(
            $(#[$m])*
            pub const fn $f($($a: $T),*) -> Self {
                GridTrack { min: $min, share: $share, sizing: $sizing }
            }
        )*
    };
}

impl GridTrack {
    grid_track_ctors! {
        /// At least `min` points, and `share` of the axis (`minmax(min, share fr)` when `share > 0`,
        /// otherwise fixed `min`).
        new(min: f32, share: f32) => (min, share, GridTrackSizing::MinShare);
        /// Exactly `width` points along the track's axis.
        fixed(width: f32) => (width, 0.0, GridTrackSizing::MinShare);
        /// Flexible share of leftover space with an `auto` minimum (CSS `<share>fr`, equivalent to
        /// `minmax(auto, <share>fr)`). Use [`GridTrack::new`] with `min = 0.0` for
        /// `minmax(0, <share>fr)` when the track should shrink below its content's minimum size.
        fr(share: f32) => (0.0, share, GridTrackSizing::Fr);
        /// Content-sized track that grows to fill leftover space (CSS `auto`).
        auto() => (0.0, 0.0, GridTrackSizing::Auto);
        /// Smallest size that fits the track's contents with all soft wraps taken (CSS `min-content`).
        min_content() => (0.0, 0.0, GridTrackSizing::MinContent);
        /// Smallest size that fits the track's contents without soft wrapping (CSS `max-content`).
        max_content() => (0.0, 0.0, GridTrackSizing::MaxContent);
        /// Content-sized track clamped to at most `max` points (CSS `fit-content(<max>px)`):
        /// `max(min-content, min(max-content, max))`.
        fit_content(max: f32) => (0.0, 0.0, GridTrackSizing::FitContent(max));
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
            GridTrackSizing::Auto | GridTrackSizing::FitContent(_) | GridTrackSizing::Fr => {
                MinTrackBound::Auto
            }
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

    #[doc(hidden)] pub fn to_taffy(self) -> TrackSizingFunction {
        let non_neg = |v: f32| if v.is_finite() { v.max(0.0) } else { 0.0 };
        match self.sizing {
            GridTrackSizing::MinShare => TrackSizingFunction::from_min_share(self.min, self.share),
            GridTrackSizing::Auto => TrackSizingFunction::AUTO,
            GridTrackSizing::MinContent => TrackSizingFunction::MIN_CONTENT,
            GridTrackSizing::MaxContent => TrackSizingFunction::MAX_CONTENT,
            GridTrackSizing::FitContent(max) => TrackSizingFunction::fit_content_px(non_neg(max)),
            GridTrackSizing::Fr => TrackSizingFunction::fr(non_neg(self.share)),
            GridTrackSizing::MinMax(min_b, max_b) => {
                let min = match min_b {
                    MinTrackBound::Length(v) => TrackSizingFunction::fixed(non_neg(v)),
                    MinTrackBound::Auto => TrackSizingFunction::AUTO,
                    MinTrackBound::MinContent => TrackSizingFunction::MIN_CONTENT,
                    MinTrackBound::MaxContent => TrackSizingFunction::MAX_CONTENT,
                };
                let max = match max_b {
                    MaxTrackBound::Length(v) => TrackSizingFunction::fixed(non_neg(v)),
                    MaxTrackBound::Auto => TrackSizingFunction::AUTO,
                    MaxTrackBound::MinContent => TrackSizingFunction::MIN_CONTENT,
                    MaxTrackBound::MaxContent => TrackSizingFunction::MAX_CONTENT,
                    MaxTrackBound::Fr(s) => TrackSizingFunction::fr(non_neg(s)),
                };
                TrackSizingFunction::minmax(min, max)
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
    #[doc(hidden)] pub on_pointer_move: Option<Rc<dyn Fn(PointerEvent, &mut Tx)>>,
    #[allow(clippy::type_complexity)]
    #[doc(hidden)] pub on_hover_change: Option<Rc<dyn Fn(bool, &mut Tx)>>,
    pub on_scroll_offset: Option<ScrollOffsetFn>,
    #[doc(hidden)] pub scroll_chrome: Option<Rc<dyn crate::present::ScrollChromeDriver>>,
    #[cfg(debug_assertions)]
    #[doc(hidden)] pub pointer_move_site: Option<&'static std::panic::Location<'static>>,
    #[cfg(debug_assertions)]
    #[doc(hidden)] pub hover_change_site: Option<&'static std::panic::Location<'static>>,
    pub children: Vec<El>,
}

#[allow(clippy::type_complexity)]
fn chain_any_tx<T: Copy + 'static>(
    slot: &mut Option<Rc<dyn Fn(T, &mut Tx)>>,
    f: impl Fn(T, &mut Tx) + 'static,
) {
    *slot = Some(match slot.take() {
        Some(prev) => Rc::new(move |arg, tx| {
            prev(arg, tx);
            let flags = take_chain_flags(tx);
            f(arg, tx);
            merge_chain_flags(tx, flags);
        }),
        None => Rc::new(f),
    });
}

impl PathBind {
    #[cfg_attr(debug_assertions, track_caller)]
    pub fn on_pointer_move_any(
        &mut self,
        f: impl Fn(PointerEvent, &mut Tx) + 'static,
    ) -> &mut Self {
        chain_any_tx(&mut self.on_pointer_move, f);
        #[cfg(debug_assertions)]
        {
            self.pointer_move_site = Some(std::panic::Location::caller());
        }
        self
    }

    #[cfg_attr(debug_assertions, track_caller)]
    pub fn on_hover_change_any(&mut self, f: impl Fn(bool, &mut Tx) + 'static) -> &mut Self {
        chain_any_tx(&mut self.on_hover_change, f);
        #[cfg(debug_assertions)]
        {
            self.hover_change_site = Some(std::panic::Location::caller());
        }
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

    #[doc(hidden)]
    pub fn native_scroll_chrome(
        &mut self,
        chrome: Rc<dyn crate::present::ScrollChromeDriver>,
    ) -> &mut Self {
        if let Some(prev) = self.scroll_chrome.take() {
            // Multiple scroll-chrome bindings on one element fall back cleanly to normal observers.
            self.on_scroll_offset(move |at| {
                let (scrolled, instant, now) = crate::scroll_watch_state();
                prev.on_normal_scroll(at, scrolled, instant, now);
            });
            self.on_scroll_offset(move |at| {
                let (scrolled, instant, now) = crate::scroll_watch_state();
                chrome.on_normal_scroll(at, scrolled, instant, now);
            });
        } else {
            self.scroll_chrome = Some(chrome);
        }
        self
    }

    pub fn child(&mut self, child: El) -> &mut Self {
        self.children.push(child);
        self
    }
}
/// Maximum element-tree depth traversed by [`intrinsic_width_with`].
const MAX_INTRINSIC_DEPTH: usize = 32;

fn intrinsic_finite(v: f32) -> f32 {
    if v.is_finite() { v.max(0.0) } else { 0.0 }
}

fn intrinsic_signed_finite(v: f32) -> f32 {
    if v.is_finite() { v } else { 0.0 }
}

fn intrinsic_signed_len(raw: CompactLength) -> Option<f32> {
    raw.resolve_to_option(None).filter(|v| v.is_finite())
}

fn intrinsic_len(raw: CompactLength) -> Option<f32> {
    intrinsic_signed_len(raw).map(|v| v.max(0.0))
}

fn intrinsic_chrome(style: &CompactStyle) -> f32 {
    let pad = style.padding();
    let border = style.border();
    intrinsic_finite(
        intrinsic_len(pad.left.into_raw()).unwrap_or(0.0)
            + intrinsic_len(pad.right.into_raw()).unwrap_or(0.0)
            + intrinsic_len(border.left.into_raw()).unwrap_or(0.0)
            + intrinsic_len(border.right.into_raw()).unwrap_or(0.0),
    )
}

fn intrinsic_margin(style: &CompactStyle) -> f32 {
    let m = style.margin();
    intrinsic_signed_finite(
        intrinsic_signed_len(m.left.into_raw()).unwrap_or(0.0)
            + intrinsic_signed_len(m.right.into_raw()).unwrap_or(0.0),
    )
}

fn clamp_intrinsic_width(w: f32, style: &CompactStyle, chrome: f32) -> f32 {
    let content_box = matches!(style.box_sizing(), BoxSizing::ContentBox);
    let to_border = |v: f32| if content_box { intrinsic_finite(v + chrome) } else { v };
    let mut out = intrinsic_finite(w);
    if let Some(max_w) = intrinsic_len(style.max_size().width.into_raw()) {
        out = out.min(to_border(max_w));
    }
    if let Some(min_w) = intrinsic_len(style.min_size().width.into_raw()) {
        out = out.max(to_border(min_w));
    }
    out.max(chrome)
}

fn intrinsic_node_width(
    el: &El,
    depth: usize,
    measure_text: &mut impl FnMut(&str, &[Span], TextStyle) -> f32,
) -> f32 {
    if el.style.is_hidden() {
        return 0.0;
    }
    let chrome = intrinsic_chrome(&el.style);
    if let Some(explicit) = intrinsic_len(el.style.size().width.into_raw()) {
        let border_w = if matches!(el.style.box_sizing(), BoxSizing::ContentBox) {
            intrinsic_finite(explicit + chrome)
        } else {
            explicit
        };
        return clamp_intrinsic_width(border_w, &el.style, chrome);
    }
    let mut inner = 0.0f32;
    if let Some(ts) = &el.text {
        inner = inner.max(intrinsic_finite(measure_text(
            ts.content.as_str(),
            ts.spans.as_slice(),
            ts.style,
        )));
    }
    if !el.children.is_empty() && depth < MAX_INTRINSIC_DEPTH {
        let is_row =
            matches!(el.style.display(), Display::Flex) && el.style.flex_direction().is_row();
        let mut flow_count = 0usize;
        let mut children_w = 0.0f32;
        for child in &el.children {
            if child.style.is_hidden() || child.style.position().is_out_of_flow() {
                continue;
            }
            let cw = intrinsic_signed_finite(
                intrinsic_node_width(child, depth + 1, measure_text)
                    + intrinsic_margin(&child.style),
            );
            if is_row {
                children_w = intrinsic_signed_finite(children_w + cw);
                flow_count += 1;
            } else {
                children_w = children_w.max(cw);
            }
        }
        if is_row && flow_count > 1 {
            let gap = intrinsic_len(el.style.gap().width.into_raw()).unwrap_or(0.0);
            children_w = intrinsic_signed_finite(children_w + gap * (flow_count - 1) as f32);
        }
        inner = inner.max(intrinsic_finite(children_w));
    }
    clamp_intrinsic_width(intrinsic_finite(inner + chrome), &el.style, chrome)
}

/// Computes the unwrapped natural (max-content) border-box width of `el` in logical points,
/// delegating text shaping to `measure_text`.
///
/// Definite pixel `width` / `min_width` / `max_width`, horizontal padding, layout border, child
/// margins, flex `row` summation with column gaps, and `column` / block max are resolved without
/// requiring a live `Runtime`. Hidden (`display: none`) and out-of-flow (`absolute` / `fixed`)
/// children are excluded, and percentage widths are treated as `auto` for intrinsic sizing.
#[doc(hidden)]
pub fn intrinsic_width_with(
    el: &El,
    measure_text: &mut impl FnMut(&str, &[Span], TextStyle) -> f32,
) -> f32 {
    intrinsic_node_width(el, 0, measure_text)
}
