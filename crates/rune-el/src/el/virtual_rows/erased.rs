//! Type-erased index-built virtual list, column strip, grid, and known row-height setters on
//! [`El`], backed directly by `RowSource` and `RowHeights` with zero extra `Rc` wrapping.

use std::borrow::Cow;
use std::rc::Rc;

use super::{ErasedRowSource, PlainRowText, RowHeights, RowLabels, RowSource, plain_text_fn};
use crate::El;
use crate::states::StateRef;

const MAX_POOLED_ROW_SOURCES: usize = 8;

struct EmptyRowSource;

impl ErasedRowSource for EmptyRowSource {
    fn build_row(&self, _: crate::states::StatesRef<'_>, _: usize) -> El { crate::el::el() }
    fn common_prefix(&self, _: crate::states::StatesRef<'_>, _: &std::collections::VecDeque<crate::el::virtual_list::RowKey>, _: usize) -> usize { 0 }
    fn common_suffix(&self, _: crate::states::StatesRef<'_>, _: &std::collections::VecDeque<crate::el::virtual_list::RowKey>, _: usize, _: usize) -> usize { 0 }
    fn key_mismatch(&self, _: crate::states::StatesRef<'_>, _: usize, _: &str) -> Option<String> { None }
    fn collect_range(&self, _: crate::states::StatesRef<'_>, _: std::ops::Range<usize>, _: &mut Vec<crate::el::virtual_list::RowKey>) {}
    #[cfg(any(test, feature = "test-helpers"))]
    fn cow_key<'a>(&self, _: crate::states::StatesRef<'a>, _: usize) -> Cow<'a, str> { Cow::Borrowed("") }
}

rune_core::tls::thread_local! {
    static ROW_SOURCE_POOL: std::cell::RefCell<Vec<Rc<RowSource>>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

impl RowSource {
    /// Wraps `self` in an `Rc`, reusing a previously recycled `Rc<RowSource>` allocation when one
    /// is available on this thread.
    #[inline]
    #[doc(hidden)] pub fn into_rc(self) -> Rc<Self> {
        let pooled = ROW_SOURCE_POOL
            .try_with(|p| p.try_borrow_mut().ok().and_then(|mut v| v.pop()))
            .ok()
            .flatten();
        if let Some(mut rc) = pooled && let Some(slot) = Rc::get_mut(&mut rc) {
            *slot = self;
            return rc;
        }
        Rc::new(self)
    }

    /// Clears captured closures and metadata from a uniquely owned `Rc<RowSource>` and returns its
    /// `RcBox` allocation to the bounded thread-local pool.
    #[doc(hidden)] pub fn recycle_rc(mut rc: Rc<Self>) {
        let Some(slot) = Rc::get_mut(&mut rc) else { return };
        // Drop user closures and `Rc` handles outside the pool borrow so nested drops cannot re-enter.
        slot.ops = Box::new(EmptyRowSource);
        slot.deps = None;
        slot.provided = None;
        slot.plain_text = None;
        slot.count = 0;
        slot.tracked = false;
        slot.evicted = None;
        ROW_SOURCE_POOL
            .try_with(|p| {
                if let Ok(mut v) = p.try_borrow_mut() && v.len() < MAX_POOLED_ROW_SOURCES {
                    v.push(rc);
                }
            })
            .ok();
    }

    /// Releases pooled `Rc<RowSource>` allocations on idle rest.
    #[doc(hidden)] pub fn trim_rc_pool() {
        ROW_SOURCE_POOL
            .try_with(|p| {
                if let Ok(mut v) = p.try_borrow_mut() {
                    v.clear();
                    v.shrink_to_fit();
                }
            })
            .ok();
    }
}

impl El {
    #[cfg_attr(debug_assertions, track_caller)]
    #[doc(hidden)] pub fn set_virtual_rows(mut self, source: RowSource, estimated_row_height: f32) -> Self {
        let cold = self.cold_mut();
        cold.virtual_axis = Some(crate::el::virtual_list::VirtualAxis::Vertical);
        cold.virtual_rows = Some(source.into_rc());
        self.virtualize(estimated_row_height)
    }

    #[cfg_attr(debug_assertions, track_caller)]
    #[doc(hidden)] pub fn set_virtual_cols(mut self, source: RowSource, estimated_col_width: f32) -> Self {
        if matches!(
            self.style.flex_direction(),
            rune_layout::prelude::FlexDirection::Column | rune_layout::prelude::FlexDirection::ColumnReverse
        ) {
            self.style.set_flex_direction(rune_layout::prelude::FlexDirection::Row);
        }
        let cold = self.cold_mut();
        cold.virtual_axis = Some(crate::el::virtual_list::VirtualAxis::Horizontal);
        cold.virtual_rows = Some(source.into_rc());
        self.virtualize(estimated_col_width)
    }

    #[cfg_attr(debug_assertions, track_caller)]
    #[doc(hidden)] pub fn set_virtual_grid(mut self, source: RowSource, cell_size: (f32, f32)) -> Self {
        crate::el::used::mark_virtual_grid();
        let cell_w = if cell_size.0.is_finite() { cell_size.0.max(1.0) } else { 1.0 };
        let cell_h = if cell_size.1.is_finite() { cell_size.1.max(1.0) } else { 1.0 };
        let prev_cols = self.cold.virtual_grid.and_then(|g| g.cols);
        let cold = self.cold_mut();
        cold.virtual_axis = Some(crate::el::virtual_list::VirtualAxis::Vertical);
        cold.virtual_grid = Some(crate::el::virtual_list::VirtualGridSpec { cell_w, cols: prev_cols });
        cold.virtual_rows = Some(source.into_rc());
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

    /// Like [`El::virtual_rows_erased`], except `key` passes each row's key as a short-lived
    /// `&str` to `emit` instead of returning `Cow<'_, str>` (type-erased counterpart to
    /// [`El::virtual_rows_key_with`]).
    ///
    /// Use this in non-generic component builders when keys are formatted into a stack buffer:
    /// layout copies keys up to 22 UTF-8 bytes directly into inline row-key storage with zero heap
    /// allocation per row. If `key` returns without invoking `emit`, the row's key defaults to `""`.
    #[cfg_attr(debug_assertions, track_caller)]
    pub fn virtual_rows_erased_key_with(
        self,
        count: usize,
        estimated_row_height: f32,
        key: impl Fn(StateRef<'_>, usize, &mut dyn FnMut(&str)) + 'static,
        build: impl Fn(StateRef<'_>, usize) -> El + 'static,
    ) -> Self {
        self.set_virtual_rows(RowSource::new_erased_with_key(count, key, build), estimated_row_height)
    }

    /// Like [`El::virtual_cols_erased`], except `key` passes each item's key as a short-lived
    /// `&str` to `emit` instead of returning `Cow<'_, str>`.
    ///
    /// Avoids per-item `Cow::Owned` allocation when formatting keys into a stack buffer, sharing
    /// the exact same column-to-row normalization, versioning, and remount fast path as
    /// [`El::virtual_cols_erased`].
    #[cfg_attr(debug_assertions, track_caller)]
    pub fn virtual_cols_erased_key_with(
        self,
        count: usize,
        estimated_col_width: f32,
        key: impl Fn(StateRef<'_>, usize, &mut dyn FnMut(&str)) + 'static,
        build: impl Fn(StateRef<'_>, usize) -> El + 'static,
    ) -> Self {
        self.set_virtual_cols(RowSource::new_erased_with_key(count, key, build), estimated_col_width)
    }

    /// Like [`El::virtual_grid_erased`], except `key` passes each tile's key as a short-lived
    /// `&str` to `emit` instead of returning `Cow<'_, str>`.
    ///
    /// Avoids per-tile `Cow::Owned` allocation when formatting keys into a stack buffer, sharing
    /// the exact same `cell_size` clamping, [`El::virtual_grid_cols`] preservation, versioning,
    /// and remount fast path as [`El::virtual_grid_erased`].
    #[cfg_attr(debug_assertions, track_caller)]
    pub fn virtual_grid_erased_key_with(
        self,
        count: usize,
        cell_size: (f32, f32),
        key: impl Fn(StateRef<'_>, usize, &mut dyn FnMut(&str)) + 'static,
        build: impl Fn(StateRef<'_>, usize) -> El + 'static,
    ) -> Self {
        self.set_virtual_grid(RowSource::new_erased_with_key(count, key, build), cell_size)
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

    /// Attaches a `(stream_id, evicted_count)` cursor to this element's virtual row source so
    /// capped append-only lists can shift evicted front rows in `O(drop_front + added + log N)`.
    /// Must be called after `virtual_rows*` while the source is uniquely owned; otherwise this is
    /// a no-op and layout falls back to full rekeying.
    #[doc(hidden)]
    pub fn virtual_rows_evicted(mut self, stream_id: u64, evicted: u64) -> Self {
        if let Some(rc) = self.cold_mut().virtual_rows.as_mut()
            && let Some(source) = Rc::get_mut(rc)
        {
            source.evicted = Some((stream_id, evicted));
        }
        self
    }

    /// Attaches an optional zero-element plain-text reader to this element's virtual row source so
    /// plain text copy and `Tx::text_selection` snapshots across strictly interior unmounted rows
    /// can avoid building row `El` subtrees. Callers must only attach this when every non-`None`
    /// row emits a single selectable plain-text leaf at `child_path` (relative to the row root, or
    /// `""` when the row root itself is the leaf) with key `leaf_key`, matching the returned string
    /// (default `[1, 1]` `copy_breaks`, no `copy_prefix`, `uncopied`, `copy_edit`, or `redacted`
    /// spans). Must be called after `virtual_rows*` while the source is uniquely owned; returning
    /// `None` or calling later falls back to building the row.
    #[doc(hidden)]
    pub fn virtual_rows_plain_text_erased(
        mut self,
        child_path: &'static str,
        leaf_key: Option<&'static str>,
        text: impl for<'a> Fn(StateRef<'a>, usize) -> Option<&'a str> + 'static,
    ) -> Self {
        if let Some(rc) = self.cold_mut().virtual_rows.as_mut()
            && let Some(source) = Rc::get_mut(rc)
        {
            source.plain_text = Some(Rc::new(PlainRowText {
                child_path,
                leaf_key,
                text: Box::new(plain_text_fn(move |s, i| text(StateRef::new(s), i))),
            }));
        }
        self
    }
}

impl RowHeights {
    #[doc(hidden)] pub fn new_erased<H: Into<Option<f32>>>(
        f: impl Fn(StateRef<'_>, usize) -> H + 'static,
    ) -> Self {
        Self::from_raw(Rc::new(move |s, i| f(StateRef::new(s), i).into()))
    }
}

struct ErasedCowRowSource<K, B> {
    key: K,
    build: B,
}

impl<K, B> ErasedRowSource for ErasedCowRowSource<K, B>
where
    K: for<'a> Fn(StateRef<'a>, usize) -> Cow<'a, str> + 'static,
    B: Fn(StateRef<'_>, usize) -> El + 'static,
{
    fn build_row(&self, s: crate::states::StatesRef<'_>, index: usize) -> El {
        (self.build)(StateRef::new(s), index)
    }

    fn common_prefix(
        &self,
        s: crate::states::StatesRef<'_>,
        existing: &std::collections::VecDeque<crate::el::virtual_list::RowKey>,
        limit: usize,
    ) -> usize {
        super::cow_common_prefix_deque(StateRef::new(s), &self.key, existing, limit)
    }

    fn common_suffix(
        &self,
        s: crate::states::StatesRef<'_>,
        existing: &std::collections::VecDeque<crate::el::virtual_list::RowKey>,
        prefix: usize,
        count: usize,
    ) -> usize {
        super::cow_common_suffix_deque(StateRef::new(s), &self.key, existing, prefix, count)
    }

    fn key_mismatch(
        &self,
        s: crate::states::StatesRef<'_>,
        index: usize,
        expected: &str,
    ) -> Option<String> {
        let got = (self.key)(StateRef::new(s), index);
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
            out.push(crate::el::virtual_list::RowKey::from((self.key)(st, i)));
        }
    }

    #[cfg(any(test, feature = "test-helpers"))]
    fn cow_key<'a>(&self, s: crate::states::StatesRef<'a>, index: usize) -> Cow<'a, str> {
        (self.key)(StateRef::new(s), index)
    }
}

struct ErasedWithKeyRowSource<K, B> {
    key: K,
    build: B,
}

impl<K, B> ErasedRowSource for ErasedWithKeyRowSource<K, B>
where
    K: Fn(StateRef<'_>, usize, &mut dyn FnMut(&str)) + 'static,
    B: Fn(StateRef<'_>, usize) -> El + 'static,
{
    fn build_row(&self, s: crate::states::StatesRef<'_>, index: usize) -> El {
        (self.build)(StateRef::new(s), index)
    }

    fn common_prefix(
        &self,
        s: crate::states::StatesRef<'_>,
        existing: &std::collections::VecDeque<crate::el::virtual_list::RowKey>,
        limit: usize,
    ) -> usize {
        super::with_key_common_prefix_deque(StateRef::new(s), &self.key, existing, limit)
    }

    fn common_suffix(
        &self,
        s: crate::states::StatesRef<'_>,
        existing: &std::collections::VecDeque<crate::el::virtual_list::RowKey>,
        prefix: usize,
        count: usize,
    ) -> usize {
        super::with_key_common_suffix_deque(StateRef::new(s), &self.key, existing, prefix, count)
    }

    fn key_mismatch(
        &self,
        s: crate::states::StatesRef<'_>,
        index: usize,
        expected: &str,
    ) -> Option<String> {
        super::with_key_mismatch(StateRef::new(s), &self.key, index, expected)
    }

    fn collect_range(
        &self,
        s: crate::states::StatesRef<'_>,
        range: std::ops::Range<usize>,
        out: &mut Vec<crate::el::virtual_list::RowKey>,
    ) {
        super::with_key_collect_range(StateRef::new(s), &self.key, range, out);
    }

    #[cfg(any(test, feature = "test-helpers"))]
    fn cow_key<'a>(&self, _s: crate::states::StatesRef<'a>, _index: usize) -> Cow<'a, str> {
        panic!("expected Cow key source")
    }
}

impl RowSource {
    #[doc(hidden)] pub fn new_erased(
        count: usize,
        key: impl for<'a> Fn(StateRef<'a>, usize) -> Cow<'a, str> + 'static,
        build: impl Fn(StateRef<'_>, usize) -> El + 'static,
    ) -> Self {
        Self::from_ops(count, Box::new(ErasedCowRowSource { key, build }))
    }

    #[doc(hidden)] pub fn new_erased_with_key(
        count: usize,
        key: impl Fn(StateRef<'_>, usize, &mut dyn FnMut(&str)) + 'static,
        build: impl Fn(StateRef<'_>, usize) -> El + 'static,
    ) -> Self {
        Self::from_ops(count, Box::new(ErasedWithKeyRowSource { key, build }))
    }
}
