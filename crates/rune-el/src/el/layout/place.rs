//! Shrinking, alignment, grid columns/flow/cells, and absolute pins.

use super::*;

#[inline]
fn finite_inset(v: f32) -> f32 {
    if v.is_finite() {
        if v == 0.0 { 0.0 } else { v }
    } else {
        0.0
    }
}

macro_rules! taffy_enum {
    ($(
        $(#[$emeta:meta])*
        pub enum $Name:ident -> $Out:ty {
            $( $(#[$vmeta:meta])* $Variant:ident => $out:expr, )+
        }
    )*) => {
        $(
            $(#[$emeta])*
            #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
            pub enum $Name {
                $( $(#[$vmeta])* $Variant, )+
            }

            impl $Name {
                #[inline]
                #[doc(hidden)] pub const fn to_taffy(self) -> $Out {
                    match self {
                        $( Self::$Variant => $out, )+
                    }
                }
            }
        )*
    };
}

taffy_enum! {
    /// Cross-axis line or track packing for wrapped flex containers and CSS Grid containers
    /// ([`El::align_content`], [`El::set_align_content`]; CSS `align-content`).
    pub enum AlignContent -> rune_layout::prelude::AlignContent {
        /// Default packing (`normal`: behaves as `stretch` in flex and grid containers).
        #[default]
        Normal => rune_layout::prelude::AlignContent::NORMAL,
        /// Pack lines or tracks toward the logical start of the cross/block axis (`start`).
        Start => rune_layout::prelude::AlignContent::START,
        /// Pack lines or tracks toward the logical end of the cross/block axis (`end`).
        End => rune_layout::prelude::AlignContent::END,
        /// Pack lines or tracks toward the flex start of the cross axis (`flex-start`).
        FlexStart => rune_layout::prelude::AlignContent::FLEX_START,
        /// Pack lines or tracks toward the flex end of the cross axis (`flex-end`).
        FlexEnd => rune_layout::prelude::AlignContent::FLEX_END,
        /// Center lines or tracks along the cross/block axis (`center`).
        Center => rune_layout::prelude::AlignContent::CENTER,
        /// Stretch auto-sized lines or tracks to fill the container (`stretch`).
        Stretch => rune_layout::prelude::AlignContent::STRETCH,
        /// Place the first and last lines/tracks flush with the edges and distribute space evenly between (`space-between`).
        SpaceBetween => rune_layout::prelude::AlignContent::SPACE_BETWEEN,
        /// Distribute equal space between and around every line/track (`space-evenly`).
        SpaceEvenly => rune_layout::prelude::AlignContent::SPACE_EVENLY,
        /// Distribute space around lines/tracks with half-size outer margins (`space-around`).
        SpaceAround => rune_layout::prelude::AlignContent::SPACE_AROUND,
    }

    /// Default inline-axis alignment of children inside their grid cells
    /// ([`El::justify_items`], [`El::set_justify_items`]; CSS `justify-items`).
    pub enum JustifyItems -> rune_layout::prelude::JustifyItems {
        /// Default alignment (`normal`: stretches auto-sized grid items to fill their cell).
        #[default]
        Normal => rune_layout::prelude::JustifyItems::NORMAL,
        /// Align items to the logical inline start of their cell (`start`).
        Start => rune_layout::prelude::JustifyItems::START,
        /// Align items to the logical inline end of their cell (`end`).
        End => rune_layout::prelude::JustifyItems::END,
        /// Align items to the flex start of their cell (`flex-start`).
        FlexStart => rune_layout::prelude::JustifyItems::FLEX_START,
        /// Align items to the flex end of their cell (`flex-end`).
        FlexEnd => rune_layout::prelude::JustifyItems::FLEX_END,
        /// Align items to their own inline start (`self-start`).
        SelfStart => rune_layout::prelude::JustifyItems::SELF_START,
        /// Align items to their own inline end (`self-end`).
        SelfEnd => rune_layout::prelude::JustifyItems::SELF_END,
        /// Center items horizontally within their cell (`center`).
        Center => rune_layout::prelude::JustifyItems::CENTER,
        /// Align items along their baseline (`baseline`).
        Baseline => rune_layout::prelude::JustifyItems::BASELINE,
        /// Stretch items to fill their cell's inline size (`stretch`).
        Stretch => rune_layout::prelude::JustifyItems::STRETCH,
    }

    /// Per-item inline-axis alignment inside a grid cell, overriding the container's
    /// [`El::justify_items`] ([`El::justify_self`], [`El::set_justify_self`]; CSS `justify-self`).
    pub enum JustifySelf -> Option<rune_layout::prelude::JustifySelf> {
        /// Defer to the parent container's `justify-items` (`auto`).
        #[default]
        Auto => None,
        /// Align this item to the logical inline start of its cell (`start`).
        Start => Some(rune_layout::prelude::JustifySelf::START),
        /// Align this item to the logical inline end of its cell (`end`).
        End => Some(rune_layout::prelude::JustifySelf::END),
        /// Align this item to the flex start of its cell (`flex-start`).
        FlexStart => Some(rune_layout::prelude::JustifySelf::FLEX_START),
        /// Align this item to the flex end of its cell (`flex-end`).
        FlexEnd => Some(rune_layout::prelude::JustifySelf::FLEX_END),
        /// Align this item to its own inline start (`self-start`).
        SelfStart => Some(rune_layout::prelude::JustifySelf::SELF_START),
        /// Align this item to its own inline end (`self-end`).
        SelfEnd => Some(rune_layout::prelude::JustifySelf::SELF_END),
        /// Center this item horizontally within its cell (`center`).
        Center => Some(rune_layout::prelude::JustifySelf::CENTER),
        /// Align this item along its baseline (`baseline`).
        Baseline => Some(rune_layout::prelude::JustifySelf::BASELINE),
        /// Stretch this item to fill its cell's inline size (`stretch`).
        Stretch => Some(rune_layout::prelude::JustifySelf::STRETCH),
    }

    /// Auto-placement direction and packing density for CSS Grid containers
    /// ([`El::grid_auto_flow`], [`El::set_grid_auto_flow`]; CSS `grid-auto-flow`).
    pub enum GridAutoFlow -> rune_layout::prelude::GridAutoFlow {
        /// Fill each row in turn, adding new rows as needed (`row`).
        #[default]
        Row => rune_layout::prelude::GridAutoFlow::Row,
        /// Fill each column in turn, adding new columns as needed (`column`).
        Column => rune_layout::prelude::GridAutoFlow::Column,
        /// Fill each row in turn, backfilling earlier holes when smaller items fit (`row dense`).
        RowDense => rune_layout::prelude::GridAutoFlow::RowDense,
        /// Fill each column in turn, backfilling earlier holes when smaller items fit (`column dense`).
        ColumnDense => rune_layout::prelude::GridAutoFlow::ColumnDense,
    }
}

impl El {
    el_setter_pairs! {
        /// Sets `flex-shrink: 1` and lowers an automatic `min-width` to `0`, preserving any explicit
        /// [`El::min_w`] regardless of call order and leaving `min-height` untouched (nested vertical
        /// flex columns still need explicit [`El::min_h`]`(0.0)`). To override an earlier explicit
        /// minimum down to zero, call `.min_w(0.0)` after.
        ///
        /// ```
        /// use rune::{Env, Runtime, el, row};
        ///
        /// let mut rt = Runtime::new(
        ///     (),
        ///     |_: &(), _| row().w(100.0)
        ///         .child(el().key("a").w(300.0).min_w(160.0).shrink())
        ///         .child(el().key("b").w(300.0).shrink().min_w(160.0)),
        ///     (100.0, 100.0),
        ///     Env::new(true, 1.0),
        /// );
        /// rt.frame(0.0);
        /// assert_eq!(rt.presented("a").unwrap().0[2], 160.0);
        /// assert_eq!(rt.presented("b").unwrap().0[2], 160.0);
        /// ```
        [fn(e)] shrink /
        /// [`El::shrink`] in place: sets `flex-shrink: 1` and lowers an automatic `min-width` to `0`
        /// while preserving any explicit [`El::min_w`] and leaving `min-height` untouched.
        set_shrink() => { e.set_shrink_by(1.0); };
        /// Sets `flex-shrink` to `factor`, so siblings give up space at different rates when a flex
        /// container narrows. As in CSS Flexbox, overflow is split in proportion to `factor * basis`;
        /// if the sum of unfrozen items' shrink factors is below `1.0`, only that fraction of the
        /// overflow is absorbed (so to keep a final sibling shrinking all the way to fit after
        /// earlier siblings hit their minimums, give it [`El::shrink`] (`1.0`) and give the earlier
        /// siblings a larger factor such as `shrink_by(20.0)`).
        ///
        /// When `factor` is positive, this lowers an automatic `min-width` to `0` while preserving
        /// any explicit [`El::min_w`] regardless of call order and leaving `min-height` untouched
        /// (the same rules as [`El::shrink`]). Non-positive or non-finite values (`<= 0.0`, `NaN`,
        /// `±∞`) clamp to `0.0` (no shrinking) without changing `min-width`.
        ///
        /// ```
        /// use rune::{Env, Runtime, el, row};
        ///
        /// let mut rt = Runtime::new(
        ///     (),
        ///     |_: &(), _| row().w(200.0)
        ///         .child(el().key("steady").w(200.0).h(20.0).shrink())
        ///         .child(el().key("yielding").w(200.0).h(20.0).shrink_by(3.0)),
        ///     (200.0, 40.0),
        ///     Env::new(true, 1.0),
        /// );
        /// rt.frame(0.0);
        /// assert_eq!(rt.presented("steady").unwrap().0[2], 150.0);
        /// assert_eq!(rt.presented("yielding").unwrap().0[2], 50.0);
        /// ```
        [fn(e)] shrink_by /
        /// [`El::shrink_by`] in place: sets `flex-shrink` to `factor` (clamping non-positive or
        /// non-finite values to `0.0`), lowering an automatic `min-width` to `0` when positive while
        /// preserving any explicit [`El::min_w`] and leaving `min-height` untouched.
        set_shrink_by(factor: f32) => {
            let factor = if factor.is_finite() && factor > 0.0 { factor } else { 0.0 };
            e.style.set_flex_shrink(factor);
            if factor > 0.0 && e.style.min_size().width.is_auto() {
                e.style.set_min_width(length(0.0));
            }
        };
        /// Lay children out in `n` equal rows, each as tall as the tallest child needs (CSS
        /// `grid-template-rows: repeat(n, 1fr)`), or sharing the height the element is given.
        /// Existing column tracks are preserved; children fill cells in order unless placed with
        /// [`El::grid_place`].
        [style(set_equal_rows)] equal_rows / set_equal_rows(n: usize) => n;
        /// Lay children out in as many equal columns of at least `min_width` points as fit the
        /// element's width (CSS `grid-template-columns: repeat(auto-fit, minmax(min_width, 1fr))`).
        ///
        /// Empty trailing tracks collapse when fewer children exist than columns that fit, so a
        /// single row of items stretches across the full width; a non-positive or non-finite
        /// `min_width` falls back to one full-width column (`1fr`).
        ///
        /// ```
        /// # use rune::{col, el};
        /// # let _ =
        /// el().w_full().auto_fit_columns(240.0).gap(12.0)
        ///     .child(col().h(60.0))
        ///     .child(col().h(60.0))
        /// # ;
        /// ```
        [style(set_auto_fit_columns)] auto_fit_columns /
        /// [`El::auto_fit_columns`] in place.
        ///
        /// ```
        /// # use rune::el;
        /// let mut e = el().w_full();
        /// e.set_auto_fit_columns(240.0);
        /// ```
        set_auto_fit_columns(min_width: f32) => min_width;
        /// Lay children out in as many equal columns of at least `min_width` points as fit the
        /// element's width, keeping empty trailing tracks (CSS
        /// `grid-template-columns: repeat(auto-fill, minmax(min_width, 1fr))`).
        ///
        /// Unlike [`El::auto_fit_columns`], when fewer children exist than columns that fit, each
        /// child keeps one column's share instead of expanding into the unused trailing tracks. A
        /// non-positive or non-finite `min_width` falls back to one full-width column (`1fr`).
        ///
        /// ```
        /// # use rune::{col, el};
        /// # let _ =
        /// el().w_full().auto_fill_columns(240.0).gap(12.0)
        ///     .child(col().h(60.0))
        ///     .child(col().h(60.0))
        /// # ;
        /// ```
        [style(set_auto_fill_columns)] auto_fill_columns /
        /// [`El::auto_fill_columns`] in place.
        ///
        /// ```
        /// # use rune::el;
        /// let mut e = el().w_full();
        /// e.set_auto_fill_columns(240.0);
        /// ```
        set_auto_fill_columns(min_width: f32) => min_width;
        /// Lay children out in as many equal rows of at least `min_height` points as fit the
        /// element's height (CSS `grid-template-rows: repeat(auto-fit, minmax(min_height, 1fr))`).
        ///
        /// Empty trailing tracks collapse when fewer rows are occupied than fit, so occupied rows
        /// stretch across the full height; a non-positive or non-finite `min_height` falls back to
        /// one full-height row (`1fr`). Existing column tracks are preserved.
        ///
        /// ```
        /// # use rune::{col, el};
        /// # let _ =
        /// el().w_full().h(300.0).auto_fit_rows(100.0).gap(12.0)
        ///     .child(col())
        ///     .child(col())
        /// # ;
        /// ```
        [style(set_auto_fit_rows)] auto_fit_rows /
        /// [`El::auto_fit_rows`] in place.
        ///
        /// ```
        /// # use rune::el;
        /// let mut e = el().h(300.0);
        /// e.set_auto_fit_rows(100.0);
        /// ```
        set_auto_fit_rows(min_height: f32) => min_height;
        /// Lay children out in as many equal rows of at least `min_height` points as fit the
        /// element's height, keeping empty trailing tracks (CSS
        /// `grid-template-rows: repeat(auto-fill, minmax(min_height, 1fr))`).
        ///
        /// Unlike [`El::auto_fit_rows`], when fewer rows are occupied than fit, each row keeps one
        /// track's share instead of expanding into unused trailing tracks. A non-positive or
        /// non-finite `min_height` falls back to one full-height row (`1fr`). Existing column tracks
        /// are preserved.
        ///
        /// ```
        /// # use rune::{col, el};
        /// # let _ =
        /// el().w_full().h(300.0).auto_fill_rows(100.0).gap(12.0)
        ///     .child(col())
        ///     .child(col())
        /// # ;
        /// ```
        [style(set_auto_fill_rows)] auto_fill_rows /
        /// [`El::auto_fill_rows`] in place.
        ///
        /// ```
        /// # use rune::el;
        /// let mut e = el().h(300.0);
        /// e.set_auto_fill_rows(100.0);
        /// ```
        set_auto_fill_rows(min_height: f32) => min_height;
        /// Lay children out in a grid of these columns (CSS `grid-template-columns`), supporting fixed
        /// point lengths ([`GridTrack::fixed`]), flexible shares ([`GridTrack::fr`],
        /// [`GridTrack::new`]), intrinsic content sizing ([`GridTrack::auto`],
        /// [`GridTrack::min_content`], [`GridTrack::max_content`], [`GridTrack::fit_content`]), and
        /// bounded ranges ([`GridTrack::minmax`]). Existing row tracks are preserved (or remain
        /// automatic), and a cell over several rows shares the height it needs beyond theirs among
        /// them (CSS `grid-auto-rows: auto`), as a table's merged cell does. Children fill the cells in
        /// order unless placed with [`El::grid_place`].
        ///
        /// ```
        /// # use rune::{GridTrack, col, text};
        /// // An auto-sized label column beside a flexible value column.
        /// # let _ =
        /// col().grid_columns(&[GridTrack::auto(), GridTrack::fr(1.0)])
        ///     .child(text("Label"))
        ///     .child(text("Value"));
        /// ```
        [fn(e)] grid_columns / set_grid_columns(tracks: &[GridTrack]) => {
            let tracks: Vec<TrackSizingFunction> = tracks.iter().map(|t| t.to_taffy()).collect();
            e.style.set_grid_column_tracks(&tracks);
        };
        /// Lay children out in a grid of these rows (CSS `grid-template-rows`), supporting fixed point
        /// lengths ([`GridTrack::fixed`]), flexible shares ([`GridTrack::fr`], [`GridTrack::new`]),
        /// intrinsic content sizing ([`GridTrack::auto`], [`GridTrack::min_content`],
        /// [`GridTrack::max_content`], [`GridTrack::fit_content`]), and bounded ranges
        /// ([`GridTrack::minmax`]). Existing column tracks are preserved (or remain automatic).
        /// Children fill the cells in order unless placed with [`El::grid_place`].
        ///
        /// ```
        /// # use rune::{GridTrack, col, text};
        /// // A fixed header row, a flexible body row, and an auto-sized footer row.
        /// # let _ =
        /// col().h(400.0).grid_rows(&[GridTrack::fixed(40.0), GridTrack::new(80.0, 1.0), GridTrack::auto()])
        ///     .child(text("header"))
        ///     .child(text("body"))
        ///     .child(text("footer"));
        /// ```
        [fn(e)] grid_rows / set_grid_rows(tracks: &[GridTrack]) => {
            let tracks: Vec<TrackSizingFunction> = tracks.iter().map(|t| t.to_taffy()).collect();
            e.style.set_grid_row_tracks(&tracks);
        };
        /// Pack wrapped flex lines or grid tracks along the cross/block axis (CSS `align-content`).
        ///
        /// ```
        /// # use rune::{AlignContent, el, row};
        /// # let _ =
        /// row().size(100.0, 100.0).flex_wrap().align_content(AlignContent::Start)
        ///     .child(el().size(40.0, 20.0))
        ///     .child(el().size(40.0, 20.0))
        ///     .child(el().size(40.0, 20.0))
        /// # ;
        /// ```
        [style(set_align_content)] align_content / set_align_content(align: AlignContent) => align.to_taffy();
        /// Default inline-axis alignment for children inside their grid cells (CSS `justify-items`).
        ///
        /// ```
        /// # use rune::{JustifyItems, el};
        /// # let _ =
        /// el().w(200.0).equal_columns(2).justify_items(JustifyItems::Center)
        ///     .child(el().size(40.0, 20.0))
        /// # ;
        /// ```
        [style(set_justify_items)] justify_items / set_justify_items(align: JustifyItems) => align.to_taffy();
        /// Per-item inline-axis alignment inside a grid cell, overriding the container's
        /// [`El::justify_items`] (CSS `justify-self`). Pass [`JustifySelf::Auto`] to clear an
        /// earlier override and defer back to the container.
        ///
        /// ```
        /// # use rune::{JustifyItems, JustifySelf, el};
        /// # let _ =
        /// el().w(200.0).equal_columns(2).justify_items(JustifyItems::Start)
        ///     .child(el().size(40.0, 20.0).justify_self(JustifySelf::End))
        /// # ;
        /// ```
        [style(set_justify_self)] justify_self / set_justify_self(align: JustifySelf) => align.to_taffy();
        /// Direction and packing density for auto-placed grid items (CSS `grid-auto-flow`).
        ///
        /// ```
        /// # use rune::{GridAutoFlow, el};
        /// # let _ =
        /// el().size(200.0, 100.0).equal_columns(2).equal_rows(2)
        ///     .grid_auto_flow(GridAutoFlow::Column)
        /// # ;
        /// ```
        [style(set_grid_auto_flow)] grid_auto_flow / set_grid_auto_flow(flow: GridAutoFlow) => flow.to_taffy();
        /// Out of flow, positioned at `left, top` inside the parent's padding box.
        [style(set_absolute_inset)] absolute / set_absolute(left: f32, top: f32) =>
            Rect { left: length(left), top: length(top), right: auto(), bottom: auto() };
        /// Out of flow, positioned at fractions `left, top` of the parent's padding box (`0.5` is
        /// `50%`, negative values overhang outside the edge; non-finite values clamp to `0.0`).
        ///
        /// ```
        /// # use rune::{col, el};
        /// # let _ =
        /// col().w_full().h(40.0).child(
        ///     el().absolute_frac(0.375, 0.0).size(2.0, 40.0),
        /// )
        /// # ;
        /// ```
        [style(set_absolute_inset)] absolute_frac / set_absolute_frac(left: f32, top: f32) => Rect {
            left: percent(finite_inset(left)),
            top: percent(finite_inset(top)),
            right: auto(),
            bottom: auto(),
        };
        /// Out of flow, pinned to the given edges of the parent's padding box (`None` leaves an
        /// edge free); pinning both opposite edges stretches the element between them.
        [fn(e)] pin / set_pin(left: Option<f32>, top: Option<f32>, right: Option<f32>, bottom: Option<f32>) => {
            let edge = |v: Option<f32>| v.map_or(auto(), length);
            e.style.set_absolute_inset(Rect {
                left: edge(left),
                top: edge(top),
                right: edge(right),
                bottom: edge(bottom),
            });
        };
        /// Out of flow, pinned to the given edges of the parent's padding box as fractions of its
        /// width (`left`, `right`) and height (`top`, `bottom`); `None` leaves an edge free, and
        /// pinning both opposite edges stretches the element between them. Negative finite values
        /// overhang outside the edge; non-finite values clamp to `0.0`.
        ///
        /// ```
        /// # use rune::{col, el};
        /// # let _ =
        /// col().w_full().h(40.0).child(
        ///     el().pin_frac(Some(0.25), Some(0.0), Some(0.25), Some(0.0)),
        /// )
        /// # ;
        /// ```
        [fn(e)] pin_frac / set_pin_frac(left: Option<f32>, top: Option<f32>, right: Option<f32>, bottom: Option<f32>) => {
            let edge = |v: Option<f32>| -> LengthPercentageAuto {
                v.map_or(auto(), |f| percent(finite_inset(f)))
            };
            e.style.set_absolute_inset(Rect {
                left: edge(left),
                top: edge(top),
                right: edge(right),
                bottom: edge(bottom),
            });
        };
        /// Out of flow, sets the `left` inset to fraction `f` of the parent's padding-box width
        /// (`0.375` is `37.5%`), preserving the other three edges so fixed and fractional insets
        /// compose (for example `.pin(None, Some(8.0), None, Some(8.0)).left_frac(0.375)`).
        /// Negative finite values overhang outside the edge; non-finite values clamp to `0.0`.
        [fn(e)] left_frac / set_left_frac(f: f32) => {
            let mut inset = e.style.inset();
            inset.left = percent(finite_inset(f));
            e.style.set_absolute_inset(inset);
        };
        /// Out of flow, sets the `top` inset to fraction `f` of the parent's padding-box height
        /// (`0.25` is `25%`), preserving the other three edges so fixed and fractional insets
        /// compose. Negative finite values overhang outside the edge; non-finite values clamp to
        /// `0.0`.
        [fn(e)] top_frac / set_top_frac(f: f32) => {
            let mut inset = e.style.inset();
            inset.top = percent(finite_inset(f));
            e.style.set_absolute_inset(inset);
        };
        /// Out of flow, sets the `right` inset to fraction `f` of the parent's padding-box width
        /// (`0.25` is `25%`), preserving the other three edges so fixed and fractional insets
        /// compose. Negative finite values overhang outside the edge; non-finite values clamp to
        /// `0.0`.
        [fn(e)] right_frac / set_right_frac(f: f32) => {
            let mut inset = e.style.inset();
            inset.right = percent(finite_inset(f));
            e.style.set_absolute_inset(inset);
        };
        /// Out of flow, sets the `bottom` inset to fraction `f` of the parent's padding-box height
        /// (`0.25` is `25%`), preserving the other three edges so fixed and fractional insets
        /// compose. Negative finite values overhang outside the edge; non-finite values clamp to
        /// `0.0`.
        [fn(e)] bottom_frac / set_bottom_frac(f: f32) => {
            let mut inset = e.style.inset();
            inset.bottom = percent(finite_inset(f));
            e.style.set_absolute_inset(inset);
        };
    }

    el_cold_setters! {
        /// Lay children out in `n` equal columns, each as wide as the widest child needs (CSS
        /// `grid-template-columns: repeat(n, 1fr)`), or sharing the width the element is given.
        /// Children fill the cells in order unless placed with `grid_cell`.
        [style(set_equal_columns)] equal_columns(n: usize) => n;
        /// Place this child of an `equal_columns` element in `column` (0-based) of the first row.
        /// Children in the same cell overlap in order, so a moving highlight can sit under a label.
        [style(set_grid_cell)] grid_cell(column: usize) => column;
    }

    /// Place this child of an [`El::grid_columns`] or [`El::grid_rows`] grid over columns
    /// `col..col + cols` and rows `row..row + rows` (0-based; a span under 1 is 1), as CSS
    /// `grid-column` and `grid-row` place it. Rows past the last are added as needed.
    #[inline]
    pub fn grid_place(mut self, col: usize, cols: usize, row: usize, rows: usize) -> Self {
        self.style.set_grid_place(col, cols, row, rows);
        self
    }
}
