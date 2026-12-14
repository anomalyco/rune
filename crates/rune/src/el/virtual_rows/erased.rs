//! Type-erased index-built virtual list, column strip, grid, and known row-height setters on
//! [`El`], backed directly by `RowSource` and `RowHeights` with zero extra `Rc` wrapping.

use std::borrow::Cow;
use std::rc::Rc;

use super::{RowHeights, RowKeyOps, RowLabels, RowSource};
use crate::El;
use crate::states::StateRef;

impl El {
    #[cfg_attr(debug_assertions, track_caller)]
    pub(super) fn set_virtual_rows(mut self, source: RowSource, estimated_row_height: f32) -> Self {
        let cold = self.cold_mut();
        cold.virtual_axis = Some(crate::el::virtual_list::VirtualAxis::Vertical);
        cold.virtual_rows = Some(Rc::new(source));
        self.virtualize(estimated_row_height)
    }

    #[cfg_attr(debug_assertions, track_caller)]
    pub(super) fn set_virtual_cols(mut self, source: RowSource, estimated_col_width: f32) -> Self {
        if matches!(
            self.style.flex_direction(),
            taffy::style::FlexDirection::Column | taffy::style::FlexDirection::ColumnReverse
        ) {
            self.style.set_flex_direction(taffy::style::FlexDirection::Row);
        }
        let cold = self.cold_mut();
        cold.virtual_axis = Some(crate::el::virtual_list::VirtualAxis::Horizontal);
        cold.virtual_rows = Some(Rc::new(source));
        self.virtualize(estimated_col_width)
    }

    #[cfg_attr(debug_assertions, track_caller)]
    pub(super) fn set_virtual_grid(mut self, source: RowSource, cell_size: (f32, f32)) -> Self {
        let cell_w = if cell_size.0.is_finite() { cell_size.0.max(1.0) } else { 1.0 };
        let cell_h = if cell_size.1.is_finite() { cell_size.1.max(1.0) } else { 1.0 };
        let prev_cols = self.cold.virtual_grid.and_then(|g| g.cols);
        let cold = self.cold_mut();
        cold.virtual_axis = Some(crate::el::virtual_list::VirtualAxis::Vertical);
        cold.virtual_grid = Some(crate::el::virtual_list::VirtualGridSpec { cell_w, cols: prev_cols });
        cold.virtual_rows = Some(Rc::new(source));
        self.virtualize(cell_h)
    }

    /// Type-erased counterpart to [`El::virtual_rows`], delivering the window's active state via
    /// [`StateRef`] so non-generic component builders can virtualize vertical lists without naming
    /// `S`.
    ///
    /// Shares the exact same `RowSource` storage, `#[track_caller]` diagnostics, `Tracked` read
    /// recording, [`El::virtual_rows_version`], [`El::virtual_rows_append_only`],
    /// [`El::virtual_overscan`], and `CommitKind::Remount` fast path as [`El::virtual_rows`], with
    /// zero extra `Rc` wrapping. Call [`StateRef::cast`] inside `key` / `build` to handle a
    /// dropped playground stage without panicking, or [`StateRef::downcast`] to require `S`.
    #[cfg_attr(debug_assertions, track_caller)]
    pub fn virtual_rows_erased(
        self,
        count: usize,
        estimated_row_height: f32,
        key: impl for<'a> Fn(StateRef<'a>, usize) -> Cow<'a, str> + 'static,
        build: impl Fn(StateRef<'_>, usize) -> El + 'static,
    ) -> Self {
        self.set_virtual_rows(RowSource::new_erased(count, key, build), estimated_row_height)
    }

    /// Type-erased counterpart to [`El::virtual_cols`], delivering the window's active state via
    /// [`StateRef`] so non-generic component builders can virtualize horizontal strips without
    /// naming `S`.
    ///
    /// Shares the exact same `RowSource` storage, column-to-row flex-direction normalization,
    /// `#[track_caller]` diagnostics, `Tracked` read recording, versioning, and remount fast path
    /// as [`El::virtual_cols`], with zero extra `Rc` wrapping.
    #[cfg_attr(debug_assertions, track_caller)]
    pub fn virtual_cols_erased(
        self,
        count: usize,
        estimated_col_width: f32,
        key: impl for<'a> Fn(StateRef<'a>, usize) -> Cow<'a, str> + 'static,
        build: impl Fn(StateRef<'_>, usize) -> El + 'static,
    ) -> Self {
        self.set_virtual_cols(RowSource::new_erased(count, key, build), estimated_col_width)
    }

    /// Type-erased counterpart to [`El::virtual_grid`], delivering the window's active state via
    /// [`StateRef`] so non-generic component builders can virtualize 2D wrapped grids without
    /// naming `S`.
    ///
    /// Shares the exact same `RowSource` storage, `cell_size` clamping, [`El::virtual_grid_cols`]
    /// preservation, `#[track_caller]` diagnostics, `Tracked` read recording, versioning, and
    /// remount fast path as [`El::virtual_grid`], with zero extra `Rc` wrapping.
    #[cfg_attr(debug_assertions, track_caller)]
    pub fn virtual_grid_erased(
        self,
        count: usize,
        cell_size: (f32, f32),
        key: impl for<'a> Fn(StateRef<'a>, usize) -> Cow<'a, str> + 'static,
        build: impl Fn(StateRef<'_>, usize) -> El + 'static,
    ) -> Self {
        self.set_virtual_grid(RowSource::new_erased(count, key, build), cell_size)
    }

    /// Type-erased counterpart to [`El::virtual_row_heights`], delivering the window's active state
    /// via [`StateRef`] so non-generic component builders can supply known per-item extents without
    /// naming `S`.
    ///
    /// Shares the exact same `RowHeights` storage, [`El::virtual_row_heights_version`] scan skip,
    /// append-only suffix scan, and `Tracked` read tracking as [`El::virtual_row_heights`], with
    /// zero extra `Rc` wrapping. Returning `None` (for example after [`StateRef::cast`] misses a
    /// dropped playground stage) falls back to the list's uniform estimate.
    pub fn virtual_row_heights_erased<H: Into<Option<f32>>>(
        mut self,
        height: impl Fn(StateRef<'_>, usize) -> H + 'static,
    ) -> Self {
        self.cold_mut().virtual_row_heights = Some(RowHeights::new_erased(height));
        self
    }

    /// Type-erased counterpart to [`El::virtual_row_estimates`], delivering the window's active
    /// state via [`StateRef`] so non-generic component builders can supply unmeasured-only per-item
    /// estimates without naming `S`.
    ///
    /// Shares the exact same `RowHeights` storage, sanitization (`0.0 < est <= 1_000_000.0`),
    /// [`El::virtual_row_estimates_version`] scan skip, append-only suffix scan, non-clearing
    /// guarantee, and `Tracked` read tracking as [`El::virtual_row_estimates`], with zero extra
    /// `Rc` wrapping.
    pub fn virtual_row_estimates_erased<H: Into<Option<f32>>>(
        mut self,
        estimate: impl Fn(StateRef<'_>, usize) -> H + 'static,
    ) -> Self {
        self.cold_mut().virtual_row_estimates = Some(RowHeights::new_erased(estimate));
        self
    }

    /// Type-erased counterpart to [`El::virtual_row_labels`], delivering the window's active state
    /// via [`StateRef`] so non-generic component builders can supply per-row type-select labels
    /// without naming `S`.
    pub fn virtual_row_labels_erased(
        mut self,
        label: impl for<'a> Fn(StateRef<'a>, usize) -> Cow<'a, str> + 'static,
    ) -> Self {
        self.cold_mut().virtual_row_labels = Some(RowLabels::new_erased(label));
        self
    }
}

impl RowHeights {
    pub(crate) fn new_erased<H: Into<Option<f32>>>(
        f: impl Fn(StateRef<'_>, usize) -> H + 'static,
    ) -> Self {
        Self::from_raw(Rc::new(move |s, i| f(StateRef::new(s), i).into()))
    }
}

struct ErasedCowKeyOps<F>(F);

impl<F> RowKeyOps for ErasedCowKeyOps<F>
where
    F: for<'a> Fn(StateRef<'a>, usize) -> Cow<'a, str> + 'static,
{
    fn common_prefix(
        &self,
        s: crate::states::StatesRef<'_>,
        existing: &[crate::el::virtual_list::RowKey],
        limit: usize,
    ) -> usize {
        let st = StateRef::new(s);
        for (i, exp) in existing[..limit].iter().enumerate() {
            if (self.0)(st, i).as_bytes() != exp.as_bytes() {
                return i;
            }
        }
        limit
    }

    fn common_suffix(
        &self,
        s: crate::states::StatesRef<'_>,
        existing: &[crate::el::virtual_list::RowKey],
        prefix: usize,
        count: usize,
    ) -> usize {
        let st = StateRef::new(s);
        let old_len = existing.len();
        let max_suf = (old_len - prefix).min(count - prefix);
        let mut k = 0usize;
        while k < max_suf {
            let old_i = old_len - 1 - k;
            let new_i = count - 1 - k;
            if (self.0)(st, new_i).as_bytes() != existing[old_i].as_bytes() {
                break;
            }
            k += 1;
        }
        k
    }

    fn key_mismatch(
        &self,
        s: crate::states::StatesRef<'_>,
        index: usize,
        expected: &str,
    ) -> Option<String> {
        let got = (self.0)(StateRef::new(s), index);
        (got.as_bytes() != expected.as_bytes()).then(|| got.into_owned())
    }

    fn collect_range(
        &self,
        s: crate::states::StatesRef<'_>,
        range: std::ops::Range<usize>,
        out: &mut Vec<crate::el::virtual_list::RowKey>,
    ) {
        let st = StateRef::new(s);
        for i in range {
            out.push(crate::el::virtual_list::RowKey::from((self.0)(st, i)));
        }
    }

    #[cfg(test)]
    fn cow_key<'a>(&self, s: crate::states::StatesRef<'a>, index: usize) -> Cow<'a, str> {
        (self.0)(StateRef::new(s), index)
    }
}

impl RowSource {
    pub(crate) fn new_erased(
        count: usize,
        key: impl for<'a> Fn(StateRef<'a>, usize) -> Cow<'a, str> + 'static,
        build: impl Fn(StateRef<'_>, usize) -> El + 'static,
    ) -> Self {
        Self::from_parts(
            count,
            Box::new(ErasedCowKeyOps(key)),
            Box::new(move |s, i| build(StateRef::new(s), i)),
        )
    }
}
