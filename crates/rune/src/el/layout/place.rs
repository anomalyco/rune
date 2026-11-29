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
        self.style.set_flex_shrink(1.0);
        if self.style.min_size().width.is_auto() {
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
