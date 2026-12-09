//! Shrinking, grid columns and cells, and absolute pins.

use super::*;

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
    /// Lay children out in a grid of these columns (CSS `grid-template-columns`, each track
    /// `minmax(min, share fr)`): each column as wide as its share of the width, never narrower
    /// than its `min`, and a column with no share exactly its `min`. Rows are as tall as their
    /// cells need, and a cell over several rows shares the height it needs beyond theirs among
    /// them (CSS `grid-auto-rows: auto`), as a table's merged cell does. Children fill the
    /// cells in order unless placed with [`El::grid_place`].
    ///
    /// ```
    /// # use rune::{GridTrack, col, text};
    /// // A label column at least 80 points wide, a value column taking twice its share.
    /// # let _ =
    /// col().grid_columns(&[GridTrack::new(80.0, 1.0), GridTrack::new(40.0, 2.0)])
    ///     .child(text("Rows that span").grid_place(0, 1, 0, 2))
    ///     .child(text("first"))
    ///     .child(text("second").grid_place(1, 1, 1, 1));
    /// ```
    pub fn grid_columns(mut self, tracks: &[GridTrack]) -> Self {
        let tracks: Vec<(f32, f32)> = tracks.iter().map(|t| (t.min, t.share)).collect();
        self.style.set_grid_columns(&tracks);
        self
    }
    /// Lay children out in a grid of these rows (CSS `grid-template-rows`, each track
    /// `minmax(min, share fr)`): each row as tall as its share of the height, never shorter than
    /// its `min`, and a row with no share exactly its `min`. Existing column tracks are preserved
    /// (or remain automatic). Children fill the cells in order unless placed with
    /// [`El::grid_place`].
    ///
    /// ```
    /// # use rune::{GridTrack, col, text};
    /// // A fixed header row, a flexible body row, and a fixed footer row.
    /// # let _ =
    /// col().h(400.0).grid_rows(&[GridTrack::fixed(40.0), GridTrack::new(80.0, 1.0), GridTrack::fixed(32.0)])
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
        let tracks: Vec<(f32, f32)> = tracks.iter().map(|t| (t.min, t.share)).collect();
        self.style.set_grid_rows(&tracks);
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
