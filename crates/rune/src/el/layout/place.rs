//! Shrinking, alignment, grid columns/flow/cells, and absolute pins.

use super::*;

/// Cross-axis line or track packing for wrapped flex containers and CSS Grid containers
/// ([`El::align_content`], [`El::set_align_content`]; CSS `align-content`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum AlignContent {
    /// Default packing (`normal`: behaves as `stretch` in flex and grid containers).
    #[default]
    Normal,
    /// Pack lines or tracks toward the logical start of the cross/block axis (`start`).
    Start,
    /// Pack lines or tracks toward the logical end of the cross/block axis (`end`).
    End,
    /// Pack lines or tracks toward the flex start of the cross axis (`flex-start`).
    FlexStart,
    /// Pack lines or tracks toward the flex end of the cross axis (`flex-end`).
    FlexEnd,
    /// Center lines or tracks along the cross/block axis (`center`).
    Center,
    /// Stretch auto-sized lines or tracks to fill the container (`stretch`).
    Stretch,
    /// Place the first and last lines/tracks flush with the edges and distribute space evenly between (`space-between`).
    SpaceBetween,
    /// Distribute equal space between and around every line/track (`space-evenly`).
    SpaceEvenly,
    /// Distribute space around lines/tracks with half-size outer margins (`space-around`).
    SpaceAround,
}

impl AlignContent {
    #[inline]
    pub(crate) const fn to_taffy(self) -> taffy::style::AlignContent {
        match self {
            Self::Normal => taffy::style::AlignContent::NORMAL,
            Self::Start => taffy::style::AlignContent::START,
            Self::End => taffy::style::AlignContent::END,
            Self::FlexStart => taffy::style::AlignContent::FLEX_START,
            Self::FlexEnd => taffy::style::AlignContent::FLEX_END,
            Self::Center => taffy::style::AlignContent::CENTER,
            Self::Stretch => taffy::style::AlignContent::STRETCH,
            Self::SpaceBetween => taffy::style::AlignContent::SPACE_BETWEEN,
            Self::SpaceEvenly => taffy::style::AlignContent::SPACE_EVENLY,
            Self::SpaceAround => taffy::style::AlignContent::SPACE_AROUND,
        }
    }
}

/// Default inline-axis alignment of children inside their grid cells
/// ([`El::justify_items`], [`El::set_justify_items`]; CSS `justify-items`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum JustifyItems {
    /// Default alignment (`normal`: stretches auto-sized grid items to fill their cell).
    #[default]
    Normal,
    /// Align items to the logical inline start of their cell (`start`).
    Start,
    /// Align items to the logical inline end of their cell (`end`).
    End,
    /// Align items to the flex start of their cell (`flex-start`).
    FlexStart,
    /// Align items to the flex end of their cell (`flex-end`).
    FlexEnd,
    /// Align items to their own inline start (`self-start`).
    SelfStart,
    /// Align items to their own inline end (`self-end`).
    SelfEnd,
    /// Center items horizontally within their cell (`center`).
    Center,
    /// Align items along their baseline (`baseline`).
    Baseline,
    /// Stretch items to fill their cell's inline size (`stretch`).
    Stretch,
}

impl JustifyItems {
    #[inline]
    pub(crate) const fn to_taffy(self) -> taffy::style::JustifyItems {
        match self {
            Self::Normal => taffy::style::JustifyItems::NORMAL,
            Self::Start => taffy::style::JustifyItems::START,
            Self::End => taffy::style::JustifyItems::END,
            Self::FlexStart => taffy::style::JustifyItems::FLEX_START,
            Self::FlexEnd => taffy::style::JustifyItems::FLEX_END,
            Self::SelfStart => taffy::style::JustifyItems::SELF_START,
            Self::SelfEnd => taffy::style::JustifyItems::SELF_END,
            Self::Center => taffy::style::JustifyItems::CENTER,
            Self::Baseline => taffy::style::JustifyItems::BASELINE,
            Self::Stretch => taffy::style::JustifyItems::STRETCH,
        }
    }
}

/// Per-item inline-axis alignment inside a grid cell, overriding the container's
/// [`El::justify_items`] ([`El::justify_self`], [`El::set_justify_self`]; CSS `justify-self`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum JustifySelf {
    /// Defer to the parent container's `justify-items` (`auto`).
    #[default]
    Auto,
    /// Align this item to the logical inline start of its cell (`start`).
    Start,
    /// Align this item to the logical inline end of its cell (`end`).
    End,
    /// Align this item to the flex start of its cell (`flex-start`).
    FlexStart,
    /// Align this item to the flex end of its cell (`flex-end`).
    FlexEnd,
    /// Align this item to its own inline start (`self-start`).
    SelfStart,
    /// Align this item to its own inline end (`self-end`).
    SelfEnd,
    /// Center this item horizontally within its cell (`center`).
    Center,
    /// Align this item along its baseline (`baseline`).
    Baseline,
    /// Stretch this item to fill its cell's inline size (`stretch`).
    Stretch,
}

impl JustifySelf {
    #[inline]
    pub(crate) const fn to_taffy(self) -> Option<taffy::style::JustifySelf> {
        match self {
            Self::Auto => None,
            Self::Start => Some(taffy::style::JustifySelf::START),
            Self::End => Some(taffy::style::JustifySelf::END),
            Self::FlexStart => Some(taffy::style::JustifySelf::FLEX_START),
            Self::FlexEnd => Some(taffy::style::JustifySelf::FLEX_END),
            Self::SelfStart => Some(taffy::style::JustifySelf::SELF_START),
            Self::SelfEnd => Some(taffy::style::JustifySelf::SELF_END),
            Self::Center => Some(taffy::style::JustifySelf::CENTER),
            Self::Baseline => Some(taffy::style::JustifySelf::BASELINE),
            Self::Stretch => Some(taffy::style::JustifySelf::STRETCH),
        }
    }
}

/// Auto-placement direction and packing density for CSS Grid containers
/// ([`El::grid_auto_flow`], [`El::set_grid_auto_flow`]; CSS `grid-auto-flow`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum GridAutoFlow {
    /// Fill each row in turn, adding new rows as needed (`row`).
    #[default]
    Row,
    /// Fill each column in turn, adding new columns as needed (`column`).
    Column,
    /// Fill each row in turn, backfilling earlier holes when smaller items fit (`row dense`).
    RowDense,
    /// Fill each column in turn, backfilling earlier holes when smaller items fit (`column dense`).
    ColumnDense,
}

impl GridAutoFlow {
    #[inline]
    pub(crate) const fn to_taffy(self) -> taffy::style::GridAutoFlow {
        match self {
            Self::Row => taffy::style::GridAutoFlow::Row,
            Self::Column => taffy::style::GridAutoFlow::Column,
            Self::RowDense => taffy::style::GridAutoFlow::RowDense,
            Self::ColumnDense => taffy::style::GridAutoFlow::ColumnDense,
        }
    }
}

impl El {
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
    #[inline]
    pub fn shrink(mut self) -> Self {
        self.set_shrink();
        self
    }
    /// [`El::shrink`] in place: sets `flex-shrink: 1` and lowers an automatic `min-width` to `0`
    /// while preserving any explicit [`El::min_w`] and leaving `min-height` untouched.
    #[inline]
    pub fn set_shrink(&mut self) -> &mut Self {
        self.set_shrink_by(1.0)
    }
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
    #[inline]
    pub fn shrink_by(mut self, factor: f32) -> Self {
        self.set_shrink_by(factor);
        self
    }
    /// [`El::shrink_by`] in place: sets `flex-shrink` to `factor` (clamping non-positive or
    /// non-finite values to `0.0`), lowering an automatic `min-width` to `0` when positive while
    /// preserving any explicit [`El::min_w`] and leaving `min-height` untouched.
    #[inline]
    pub fn set_shrink_by(&mut self, factor: f32) -> &mut Self {
        let factor = if factor.is_finite() && factor > 0.0 { factor } else { 0.0 };
        self.style.set_flex_shrink(factor);
        if factor > 0.0 && self.style.min_size().width.is_auto() {
            self.style.set_min_width(length(0.0));
        }
        self
    }
    /// Lay children out in `n` equal columns, each as wide as the widest child needs (CSS
    /// `grid-template-columns: repeat(n, 1fr)`), or sharing the width the element is given.
    /// Children fill the cells in order unless placed with `grid_cell`.
    pub fn equal_columns(mut self, n: usize) -> Self {
        self.style.set_equal_columns(n);
        self
    }
    /// Lay children out in `n` equal rows, each as tall as the tallest child needs (CSS
    /// `grid-template-rows: repeat(n, 1fr)`), or sharing the height the element is given.
    /// Existing column tracks are preserved; children fill cells in order unless placed with
    /// [`El::grid_place`].
    #[inline]
    pub fn equal_rows(mut self, n: usize) -> Self {
        self.set_equal_rows(n);
        self
    }
    /// [`El::equal_rows`] in place.
    #[inline]
    pub fn set_equal_rows(&mut self, n: usize) -> &mut Self {
        self.style.set_equal_rows(n);
        self
    }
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
    #[inline]
    pub fn auto_fit_columns(mut self, min_width: f32) -> Self {
        self.set_auto_fit_columns(min_width);
        self
    }
    /// [`El::auto_fit_columns`] in place.
    ///
    /// ```
    /// # use rune::el;
    /// let mut e = el().w_full();
    /// e.set_auto_fit_columns(240.0);
    /// ```
    #[inline]
    pub fn set_auto_fit_columns(&mut self, min_width: f32) -> &mut Self {
        self.style.set_auto_fit_columns(min_width);
        self
    }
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
    #[inline]
    pub fn auto_fill_columns(mut self, min_width: f32) -> Self {
        self.set_auto_fill_columns(min_width);
        self
    }
    /// [`El::auto_fill_columns`] in place.
    ///
    /// ```
    /// # use rune::el;
    /// let mut e = el().w_full();
    /// e.set_auto_fill_columns(240.0);
    /// ```
    #[inline]
    pub fn set_auto_fill_columns(&mut self, min_width: f32) -> &mut Self {
        self.style.set_auto_fill_columns(min_width);
        self
    }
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
    #[inline]
    pub fn auto_fit_rows(mut self, min_height: f32) -> Self {
        self.set_auto_fit_rows(min_height);
        self
    }
    /// [`El::auto_fit_rows`] in place.
    ///
    /// ```
    /// # use rune::el;
    /// let mut e = el().h(300.0);
    /// e.set_auto_fit_rows(100.0);
    /// ```
    #[inline]
    pub fn set_auto_fit_rows(&mut self, min_height: f32) -> &mut Self {
        self.style.set_auto_fit_rows(min_height);
        self
    }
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
    #[inline]
    pub fn auto_fill_rows(mut self, min_height: f32) -> Self {
        self.set_auto_fill_rows(min_height);
        self
    }
    /// [`El::auto_fill_rows`] in place.
    ///
    /// ```
    /// # use rune::el;
    /// let mut e = el().h(300.0);
    /// e.set_auto_fill_rows(100.0);
    /// ```
    #[inline]
    pub fn set_auto_fill_rows(&mut self, min_height: f32) -> &mut Self {
        self.style.set_auto_fill_rows(min_height);
        self
    }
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
    #[inline]
    pub fn grid_columns(mut self, tracks: &[GridTrack]) -> Self {
        self.set_grid_columns(tracks);
        self
    }
    /// [`El::grid_columns`] in place.
    #[inline]
    pub fn set_grid_columns(&mut self, tracks: &[GridTrack]) -> &mut Self {
        let tracks: Vec<TrackSizingFunction> = tracks.iter().map(|t| t.to_taffy()).collect();
        self.style.set_grid_column_tracks(&tracks);
        self
    }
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
    #[inline]
    pub fn grid_rows(mut self, tracks: &[GridTrack]) -> Self {
        self.set_grid_rows(tracks);
        self
    }
    /// [`El::grid_rows`] in place.
    #[inline]
    pub fn set_grid_rows(&mut self, tracks: &[GridTrack]) -> &mut Self {
        let tracks: Vec<TrackSizingFunction> = tracks.iter().map(|t| t.to_taffy()).collect();
        self.style.set_grid_row_tracks(&tracks);
        self
    }
    /// Place this child of an [`El::grid_columns`] or [`El::grid_rows`] grid over columns
    /// `col..col + cols` and rows `row..row + rows` (0-based; a span under 1 is 1), as CSS
    /// `grid-column` and `grid-row` place it. Rows past the last are added as needed.
    pub fn grid_place(mut self, col: usize, cols: usize, row: usize, rows: usize) -> Self {
        self.style.set_grid_place(col, cols, row, rows);
        self
    }
    /// Place this child of an `equal_columns` element in `column` (0-based) of the first row.
    /// Children in the same cell overlap in order, so a moving highlight can sit under a label.
    pub fn grid_cell(mut self, column: usize) -> Self {
        self.style.set_grid_cell(column);
        self
    }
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
    #[inline]
    pub fn align_content(mut self, align: AlignContent) -> Self {
        self.set_align_content(align);
        self
    }
    /// [`El::align_content`] in place.
    #[inline]
    pub fn set_align_content(&mut self, align: AlignContent) -> &mut Self {
        self.style.set_align_content(align.to_taffy());
        self
    }
    /// Default inline-axis alignment for children inside their grid cells (CSS `justify-items`).
    ///
    /// ```
    /// # use rune::{JustifyItems, el};
    /// # let _ =
    /// el().w(200.0).equal_columns(2).justify_items(JustifyItems::Center)
    ///     .child(el().size(40.0, 20.0))
    /// # ;
    /// ```
    #[inline]
    pub fn justify_items(mut self, align: JustifyItems) -> Self {
        self.set_justify_items(align);
        self
    }
    /// [`El::justify_items`] in place.
    #[inline]
    pub fn set_justify_items(&mut self, align: JustifyItems) -> &mut Self {
        self.style.set_justify_items(align.to_taffy());
        self
    }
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
    #[inline]
    pub fn justify_self(mut self, align: JustifySelf) -> Self {
        self.set_justify_self(align);
        self
    }
    /// [`El::justify_self`] in place.
    #[inline]
    pub fn set_justify_self(&mut self, align: JustifySelf) -> &mut Self {
        self.style.set_justify_self(align.to_taffy());
        self
    }
    /// Direction and packing density for auto-placed grid items (CSS `grid-auto-flow`).
    ///
    /// ```
    /// # use rune::{GridAutoFlow, el};
    /// # let _ =
    /// el().size(200.0, 100.0).equal_columns(2).equal_rows(2)
    ///     .grid_auto_flow(GridAutoFlow::Column)
    /// # ;
    /// ```
    #[inline]
    pub fn grid_auto_flow(mut self, flow: GridAutoFlow) -> Self {
        self.set_grid_auto_flow(flow);
        self
    }
    /// [`El::grid_auto_flow`] in place.
    #[inline]
    pub fn set_grid_auto_flow(&mut self, flow: GridAutoFlow) -> &mut Self {
        self.style.set_grid_auto_flow(flow.to_taffy());
        self
    }
    /// Out of flow, positioned at `left, top` inside the parent's padding box.
    #[inline]
    pub fn absolute(mut self, left: f32, top: f32) -> Self {
        self.set_absolute(left, top);
        self
    }
    /// [`El::absolute`] in place.
    #[inline]
    pub fn set_absolute(&mut self, left: f32, top: f32) -> &mut Self {
        self.style.set_absolute_inset(Rect { left: length(left), top: length(top), right: auto(), bottom: auto() });
        self
    }
    /// Out of flow, pinned to the given edges of the parent's padding box (`None` leaves an
    /// edge free); pinning both opposite edges stretches the element between them.
    #[inline]
    pub fn pin(mut self, left: Option<f32>, top: Option<f32>, right: Option<f32>, bottom: Option<f32>) -> Self {
        self.set_pin(left, top, right, bottom);
        self
    }
    /// [`El::pin`] in place.
    #[inline]
    pub fn set_pin(&mut self, left: Option<f32>, top: Option<f32>, right: Option<f32>, bottom: Option<f32>) -> &mut Self {
        let edge = |v: Option<f32>| v.map_or(auto(), length);
        self.style.set_absolute_inset(Rect { left: edge(left), top: edge(top), right: edge(right), bottom: edge(bottom) });
        self
    }
}
