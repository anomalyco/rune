//! Index-built virtual rows: [`El::virtual_rows`](crate::El::virtual_rows) gives a virtual
//! list a row count, a key per index and a builder per index. Layout builds only the rows in
//! the mounted window, so a commit costs a key check per row plus the rows it mounts, however
//! long the list is.

use std::borrow::Cow;
use std::collections::VecDeque;
use std::rc::Rc;

use crate::El;
use crate::el::virtual_list::RowKey;

mod builders;
mod erased;
mod estimates;
mod ops;
mod sections;

use ops::{
    ErasedRowSource, TypedRowSource, WithKeyRowSource, cow_common_prefix_deque,
    cow_common_suffix_deque, with_key_collect_range, with_key_common_prefix_deque,
    with_key_common_suffix_deque, with_key_mismatch,
};

pub use sections::{GridSection, GridSectionItem};

type RowHeightFn = dyn Fn(crate::states::StatesRef<'_>, usize) -> Option<f32>;

static NEXT_ROW_HEIGHTS_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Callback from [`El::virtual_row_heights`](crate::El::virtual_row_heights), supplying an
/// optional known main-axis extent per item index from window state.
#[derive(Clone)]
#[doc(hidden)] pub struct RowHeights {
    id: std::num::NonZeroU64,
    func: Rc<RowHeightFn>,
}

impl RowHeights {
    #[doc(hidden)] pub fn new<S: 'static, H: Into<Option<f32>>>(
        f: impl Fn(&S, usize) -> H + 'static,
    ) -> Self {
        Self::from_raw(Rc::new(move |s, i| f(state::<S>(s), i).into()))
    }

    fn from_raw(func: Rc<RowHeightFn>) -> Self {
        let id = std::num::NonZeroU64::new(
            NEXT_ROW_HEIGHTS_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        )
        .expect("row heights id counter");
        RowHeights { id, func }
    }

    #[inline]
    #[doc(hidden)] pub fn id(&self) -> std::num::NonZeroU64 {
        self.id
    }

    #[inline]
    #[doc(hidden)] pub fn ptr_eq(&self, other: &Self) -> bool {
        self.id == other.id && Rc::ptr_eq(&self.func, &other.func)
    }

    #[inline]
    #[doc(hidden)] pub fn get(&self, state: crate::states::StatesRef<'_>, index: usize) -> Option<f32> {
        (self.func)(state, index)
    }
}

impl std::fmt::Debug for RowHeights {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RowHeights(..)")
    }
}

type RowSetPosFn = dyn Fn(usize) -> Option<(usize, Option<usize>)>;

/// Callback from [`El::virtual_row_set_pos`](crate::El::virtual_row_set_pos), invoked only for
/// mounted rows during accessibility passes.
#[derive(Clone)]
#[doc(hidden)] pub struct RowSetPos(#[doc(hidden)] pub Rc<RowSetPosFn>);

impl RowSetPos {
    #[inline]
    #[doc(hidden)] pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }

    #[inline]
    #[doc(hidden)] pub fn get(&self, index: usize) -> Option<(usize, Option<usize>)> {
        (self.0)(index)
    }
}

impl std::fmt::Debug for RowSetPos {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RowSetPos(..)")
    }
}

type RowLabelFn = dyn for<'a> Fn(crate::states::StatesRef<'a>, usize) -> Cow<'a, str>;

/// Callback from [`El::virtual_row_labels`](crate::El::virtual_row_labels), supplying a
/// searchable label per item index from window state for type-select across unmounted rows.
#[derive(Clone)]
#[doc(hidden)] pub struct RowLabels(#[doc(hidden)] pub Rc<RowLabelFn>);

impl RowLabels {
    #[doc(hidden)] pub fn new<S: 'static>(
        f: impl for<'a> Fn(&'a S, usize) -> Cow<'a, str> + 'static,
    ) -> Self {
        Self(Rc::new(key_fn(move |s, i| f(state::<S>(s), i))))
    }

    #[doc(hidden)] pub fn new_erased(
        f: impl for<'a> Fn(crate::states::StateRef<'a>, usize) -> Cow<'a, str> + 'static,
    ) -> Self {
        Self(Rc::new(key_fn(move |s, i| f(crate::states::StateRef::new(s), i))))
    }

    #[inline]
    #[doc(hidden)] pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }

    #[inline]
    #[doc(hidden)] pub fn get<'a>(&self, state: crate::states::StatesRef<'a>, index: usize) -> Cow<'a, str> {
        (self.0)(state, index)
    }
}

impl std::fmt::Debug for RowLabels {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RowLabels(..)")
    }
}

/// Ordered-set item ordinals computed from all eager [`El::virtualize`](crate::El::virtualize)
/// children before windowing culls offscreen rows, matching Chromium's `ComputeSetSizePosInSet`.
#[derive(Clone, Debug, Default)]
#[doc(hidden)] pub struct EagerSetItems {
    /// 0-based ordinal among unconditional ordered-set item roles (`article`, `listitem`,
    /// `option`, `treeitem`, `tab`, `radio`, `menuitem*`); `None` for non-items and `Row`.
    items: Vec<Option<usize>>,
    item_total: usize,
    /// When any child carries `role("row")`, 0-based ordinal counting both unconditional item
    /// roles and `Role::Row` (used inside ordered-set containers like `treegrid` or `rowgroup`).
    with_rows: Vec<Option<usize>>,
    with_rows_total: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EagerRowKind {
    None,
    Item,
    Row,
}

fn eager_row_kind(el: &El) -> EagerRowKind {
    if el.cold.a11y.hidden
        || el.vis.opacity <= 0.01
        || el.style.display() == rune_layout::prelude::Display::None
        || el.cold.input.is_some()
    {
        return EagerRowKind::None;
    }
    let Some(spec) = crate::a11y::roles::spec(el.role_name()) else {
        return EagerRowKind::None;
    };
    let crate::a11y::roles::AkRole::Fixed(role) = spec.ak else {
        return EagerRowKind::None;
    };
    if role == crate::a11y::Role::Row {
        EagerRowKind::Row
    } else if crate::a11y::roles::ordered_set_item_in(role, crate::a11y::Role::Window) {
        EagerRowKind::Item
    } else {
        EagerRowKind::None
    }
}

impl EagerSetItems {
    #[doc(hidden)] pub fn from_children(children: &[El]) -> Self {
        let mut items = Vec::with_capacity(children.len());
        let mut item_total = 0usize;
        let mut has_row = false;
        for child in children {
            match eager_row_kind(child) {
                EagerRowKind::Item => {
                    items.push(Some(item_total));
                    item_total += 1;
                }
                EagerRowKind::Row => {
                    has_row = true;
                    items.push(None);
                }
                EagerRowKind::None => items.push(None),
            }
        }
        let mut with_rows = Vec::new();
        let mut with_rows_total = item_total;
        if has_row {
            with_rows.reserve(children.len());
            with_rows_total = 0;
            for child in children {
                match eager_row_kind(child) {
                    EagerRowKind::Item | EagerRowKind::Row => {
                        with_rows.push(Some(with_rows_total));
                        with_rows_total += 1;
                    }
                    EagerRowKind::None => with_rows.push(None),
                }
            }
        }
        Self { items, item_total, with_rows, with_rows_total }
    }

    /// 0-based `(ordinal, total)` for row `index`, or `None` if it is not an ordered-set item.
    #[inline]
    #[doc(hidden)] pub fn pos_of(&self, index: usize, container_is_ordered_set: bool) -> Option<(usize, usize)> {
        if container_is_ordered_set && !self.with_rows.is_empty() {
            Some((*self.with_rows.get(index)?.as_ref()?, self.with_rows_total))
        } else {
            Some((*self.items.get(index)?.as_ref()?, self.item_total))
        }
    }

    #[inline]
    #[doc(hidden)] pub fn total(&self, container_is_ordered_set: bool) -> usize {
        if container_is_ordered_set && !self.with_rows.is_empty() {
            self.with_rows_total
        } else {
            self.item_total
        }
    }
}

type RowPlainTextFn = dyn for<'a> Fn(crate::states::StatesRef<'a>, usize) -> Option<&'a str>;

/// Unrecorded plain-text reader metadata boxed behind a thin `Rc` so `RowSource` stays compact.
#[doc(hidden)]
pub struct PlainRowText {
    pub child_path: &'static str,
    pub leaf_key: Option<&'static str>,
    pub(super) text: Box<RowPlainTextFn>,
}

static NEXT_ROW_SOURCE_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// The rows of an index-built list, built at layout time from the window's state.
#[doc(hidden)] pub struct RowSource {
    pub id: std::num::NonZeroU64,
    #[doc(hidden)] pub count: usize,
    ops: Box<dyn ErasedRowSource>,
    #[doc(hidden)] pub deps: Option<crate::memo::deferred::Deferred>,
    pub provided: Option<Rc<crate::runtime::ScopeNode>>,
    tracked: bool,
    #[doc(hidden)] pub evicted: Option<(u64, u64)>,
    #[doc(hidden)] pub plain_text: Option<Rc<PlainRowText>>,
}

fn key_fn<F: for<'a> Fn(crate::states::StatesRef<'a>, usize) -> Cow<'a, str>>(f: F) -> F {
    f
}

pub(super) fn plain_text_fn<F: for<'a> Fn(crate::states::StatesRef<'a>, usize) -> Option<&'a str>>(f: F) -> F {
    f
}

fn state<S: 'static>(s: crate::states::StatesRef<'_>) -> &S {
    s.cast::<S>().expect("virtual rows registered for a different state type than the window's")
}

impl RowSource {
    /// A full mounted window replaces the live row set. Outside a memo, retain the existing
    /// whole-list recorder; memo-owned sources record each row so remounts can evict its reads.
    #[doc(hidden)] pub fn record<R>(&self, build: impl FnOnce() -> R) -> (R, crate::memo::Reads) {
        let Some(deps) = &self.deps else { return crate::memo::recording(build) };
        deps.retain(|_| false);
        let out = build();
        (out, deps.reads())
    }

    #[doc(hidden)] pub fn record_row<R>(&self, index: usize, build: impl FnOnce() -> R) -> R {
        let Some(deps) = &self.deps else { return build() };
        deps.record(index, self.tracked, build)
    }

    #[doc(hidden)] pub fn build_row(&self, state: crate::states::StatesRef<'_>, index: usize) -> El {
        crate::runtime::with_provided(self.provided.as_ref(), || {
            self.record_row(index, || self.ops.build_row(state, index))
        })
    }

    #[doc(hidden)] pub fn build_row_unrecorded(&self, state: crate::states::StatesRef<'_>, index: usize) -> El {
        crate::runtime::with_provided(self.provided.as_ref(), || self.ops.build_row(state, index))
    }

    #[doc(hidden)] pub fn plain_row_text_unrecorded<'a>(
        &self,
        state: crate::states::StatesRef<'a>,
        index: usize,
    ) -> Option<(&'static str, Option<&'static str>, &'a str)> {
        self.plain_text.as_ref().and_then(|p| {
            let line = crate::runtime::with_provided(self.provided.as_ref(), || (p.text)(state, index))?;
            Some((p.child_path, p.leaf_key, line))
        })
    }

    #[doc(hidden)] pub fn retain_rows(&self, live: impl FnMut(usize) -> bool) {
        if let Some(deps) = &self.deps { deps.retain(live); }
    }

    #[inline]
    #[doc(hidden)] pub fn is_tracked(&self) -> bool {
        self.tracked
    }

    #[doc(hidden)] pub fn new<S: 'static>(
        count: usize,
        key: impl for<'a> Fn(&'a S, usize) -> Cow<'a, str> + 'static,
        build: impl Fn(&S, usize) -> El + 'static,
    ) -> Self {
        Self::from_ops(
            count,
            Box::new(TypedRowSource { key, build, _state: std::marker::PhantomData::<fn(&S)> }),
        )
    }

    #[doc(hidden)] pub fn new_with_key<S: 'static>(
        count: usize,
        key: impl Fn(&S, usize, &mut dyn FnMut(&str)) + 'static,
        build: impl Fn(&S, usize) -> El + 'static,
    ) -> Self {
        Self::from_ops(
            count,
            Box::new(WithKeyRowSource { key, build, _state: std::marker::PhantomData::<fn(&S)> }),
        )
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn cow_key<'a>(&self, state: crate::states::StatesRef<'a>, index: usize) -> Cow<'a, str> {
        self.ops.cow_key(state, index)
    }

    /// Length of the longest matching prefix between `self` and `existing`.
    #[inline]
    #[doc(hidden)] pub fn common_prefix_len(
        &self,
        state: crate::states::StatesRef<'_>,
        existing: &VecDeque<RowKey>,
    ) -> usize {
        let limit = self.count.min(existing.len());
        if limit == 0 {
            return 0;
        }
        self.ops.common_prefix(state, existing, limit)
    }

    /// Length of the longest matching suffix between `self` and `existing` after `prefix`.
    #[inline]
    #[doc(hidden)] pub fn common_suffix_len(
        &self,
        state: crate::states::StatesRef<'_>,
        existing: &VecDeque<RowKey>,
        prefix: usize,
    ) -> usize {
        if prefix >= self.count || prefix >= existing.len() {
            return 0;
        }
        self.ops.common_suffix(state, existing, prefix, self.count)
    }

    #[doc(hidden)] pub fn all_keys_match(
        &self,
        state: crate::states::StatesRef<'_>,
        existing: &VecDeque<RowKey>,
    ) -> bool {
        self.count == existing.len() && self.common_prefix_len(state, existing) == self.count
    }

    #[doc(hidden)] pub fn key_mismatch(
        &self,
        state: crate::states::StatesRef<'_>,
        index: usize,
        expected: &str,
    ) -> Option<String> {
        self.ops.key_mismatch(state, index, expected)
    }

    #[doc(hidden)] pub fn collect_keys(&self, state: crate::states::StatesRef<'_>) -> Vec<RowKey> {
        self.collect_keys_range(state, 0..self.count)
    }

    #[doc(hidden)] pub fn collect_keys_range(
        &self,
        state: crate::states::StatesRef<'_>,
        range: std::ops::Range<usize>,
    ) -> Vec<RowKey> {
        let mut out = Vec::with_capacity(range.len());
        self.collect_keys_range_into(state, range, &mut out);
        out
    }

    #[doc(hidden)] pub fn collect_keys_range_into(
        &self,
        state: crate::states::StatesRef<'_>,
        range: std::ops::Range<usize>,
        out: &mut Vec<RowKey>,
    ) {
        out.clear();
        if !range.is_empty() {
            out.reserve(range.len());
            self.ops.collect_range(state, range, out);
        }
    }

    fn from_ops(count: usize, ops: Box<dyn ErasedRowSource>) -> Self {
        let id = std::num::NonZeroU64::new(
            NEXT_ROW_SOURCE_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        )
        .expect("row source id counter");
        RowSource {
            id,
            count,
            ops,
            deps: crate::memo::deferred::Deferred::capture(),
            provided: crate::runtime::capture_provided(),
            tracked: crate::tracked::is_recording(),
            evicted: None,
            plain_text: None,
        }
    }
}

impl crate::el::virtual_list::VirtualList {
    /// Selection changes can unpin a row without a layout pass.
    #[doc(hidden)] pub fn retain_row_reads(&self) {
        if let Some(rows) = self.selection.pins.source().and_then(|s| s.rebuild()) {
            rows.retain_rows(|i| self.is_mounted(i) || self.keys.get(i).is_some_and(|key| {
                self.focused_row.as_deref() == Some(key.as_str()) || self.selection.pins.rows().iter().any(|r| r == key)
            }));
        }
    }
}

/// Minimum row count before Frame-0 prefix bootstrap activates on fresh unpinned
/// `offset == 0.0` `virtual_rows` / `virtual_grid` lists.
#[doc(hidden)] pub const FRAME0_PREFIX_THRESHOLD: usize = 256;

/// Conservative Frame-0 prefix item cap for a fresh unpinned `offset == 0.0` virtual list or
/// grid, covering `viewport * (1.0 + PINNED_FIRST_GUARD)` plus two extra visual rows of margin.
/// Returns `None` when the list is within [`FRAME0_PREFIX_THRESHOLD`] or the prefix already
/// covers `total_count`.
#[doc(hidden)] pub fn frame0_prefix_cap(
    total_count: usize,
    viewport_main: f32,
    overscan_vp: f32,
    estimate: f32,
    gap: f32,
    grid_cols: usize,
) -> Option<usize> {
    if total_count <= FRAME0_PREFIX_THRESHOLD
        || !viewport_main.is_finite()
        || viewport_main <= 0.0
        || !estimate.is_finite()
        || estimate <= 0.0
    {
        return None;
    }
    let guard_vp = 0.05_f32.min(overscan_vp.max(0.0));
    let stride = (estimate + gap.max(0.0)).max(1.0);
    let visible_rows = ((viewport_main * (1.0 + guard_vp)) / stride).ceil().max(1.0) as usize;
    let cols = grid_cols.max(1);
    let cap = visible_rows.saturating_add(2).saturating_mul(cols);
    (cap > 0 && cap < total_count).then_some(cap)
}

/// Queues a reveal when a `virtual_rows` list with `reveal_selected` names a new selected row
/// ([`El::virtual_selected_row`]) on a pass that reveals. Without a name, debug builds warn.
#[doc(hidden)] pub fn note_selected_row(v: &mut crate::el::virtual_list::VirtualList, el: &El, path: &str, reveals: bool) {
    let Some(selected) = &el.cold.focus.selected_row else {
        #[cfg(debug_assertions)]
        crate::tooling::perf_warn::reveal_selected_on_virtual_rows(path, el.cold.virtual_source);
        let _ = path;
        return;
    };
    if reveals && selected.as_deref() != v.selected_row.as_deref() {
        v.selected_row = selected.as_deref().map(crate::el::virtual_list::RowKey::from);
        v.reveal_selected = v.selected_row.clone();
    }
}

/// Prepares a virtual row marked by [`El::virtual_sticky_headers`]: ensures it carries
/// `StickyEdge::Top` (preserving any explicit `.sticky_top(inset)` / `stuck_shadow` / `stuck_fade`
/// / `stuck_reveal` on the row), and when `pinned_out_of_window` is `Some((top, pad_left, pad_right))`,
/// places it out of flow at its exact logical `top` inside the virtual list so `v.range` layout,
/// `v.before` padding and flex gaps remain unchanged.
/// Prepares an in-flow full-width row inside a 2D [`El::virtual_grid`] (from
/// [`El::virtual_grid_full_rows`] or [`El::virtual_grid_sections`]): spans all explicit grid
/// columns (`grid-column: 1 / -1`) with `grid-row: auto` so any preceding partial tile row ends
/// cleanly and the following tile begins a new row. When `full_row_width > 0.0` (container inner
/// width exceeds the fixed column tracks), expands auto/`w_full` rows to span the full container
/// inner width.
#[doc(hidden)] pub fn prepare_grid_full_row(row: &mut El, full_row_width: f32) {
    row.style.set_grid_column_full();
    if full_row_width > 0.0 {
        let w = row.style.size().width;
        if w == rune_layout::prelude::Dimension::auto() || w == rune_layout::prelude::Dimension::percent(1.0) {
            row.style.set_width(rune_layout::prelude::Dimension::length(full_row_width));
        }
    }
}

#[doc(hidden)] pub fn prepare_pinned_row(row: &mut El, depth: Option<u8>, pinned_out_of_window: Option<(f32, f32, f32)>) {
    if let Some(depth) = depth {
        row.cold_mut().sticky.get_or_insert_with(Default::default).ensure_top_with_depth(depth);
    }
    if let Some((top, pad_left, pad_right)) = pinned_out_of_window {
        row.set_pin(Some(pad_left), Some(top), Some(pad_right), None);
        if (pad_left > 0.0 || pad_right > 0.0)
            && row.style.size().width == rune_layout::prelude::Dimension::percent(1.0)
        {
            row.style.set_width(rune_layout::prelude::Dimension::auto());
        }
    }
}
