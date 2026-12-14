//! Index-built virtual rows: [`El::virtual_rows`](crate::El::virtual_rows) gives a virtual
//! list a row count, a key per index and a builder per index. Layout builds only the rows in
//! the mounted window, so a commit costs a key check per row plus the rows it mounts, however
//! long the list is.

use std::borrow::Cow;
use std::rc::Rc;

use crate::El;

mod builders;
mod erased;
mod estimates;
mod sections;

pub use sections::{GridSection, GridSectionItem};

type RowHeightFn = dyn Fn(crate::states::StatesRef<'_>, usize) -> Option<f32>;

static NEXT_ROW_HEIGHTS_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Callback from [`El::virtual_row_heights`](crate::El::virtual_row_heights), supplying an
/// optional known main-axis extent per item index from window state.
#[derive(Clone)]
pub(crate) struct RowHeights {
    id: std::num::NonZeroU64,
    func: Rc<RowHeightFn>,
}

impl RowHeights {
    pub(crate) fn new<S: 'static, H: Into<Option<f32>>>(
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
    pub(crate) fn id(&self) -> std::num::NonZeroU64 {
        self.id
    }

    #[inline]
    pub(crate) fn ptr_eq(&self, other: &Self) -> bool {
        self.id == other.id && Rc::ptr_eq(&self.func, &other.func)
    }

    #[inline]
    pub(crate) fn get(&self, state: crate::states::StatesRef<'_>, index: usize) -> Option<f32> {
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
pub(crate) struct RowSetPos(pub(crate) Rc<RowSetPosFn>);

impl RowSetPos {
    #[inline]
    pub(crate) fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }

    #[inline]
    pub(crate) fn get(&self, index: usize) -> Option<(usize, Option<usize>)> {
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
pub(crate) struct RowLabels(pub(crate) Rc<RowLabelFn>);

impl RowLabels {
    pub(crate) fn new<S: 'static>(
        f: impl for<'a> Fn(&'a S, usize) -> Cow<'a, str> + 'static,
    ) -> Self {
        Self(Rc::new(key_fn(move |s, i| f(state::<S>(s), i))))
    }

    pub(crate) fn new_erased(
        f: impl for<'a> Fn(crate::states::StateRef<'a>, usize) -> Cow<'a, str> + 'static,
    ) -> Self {
        Self(Rc::new(key_fn(move |s, i| f(crate::states::StateRef::new(s), i))))
    }

    #[inline]
    pub(crate) fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }

    #[inline]
    pub(crate) fn get<'a>(&self, state: crate::states::StatesRef<'a>, index: usize) -> Cow<'a, str> {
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
pub(crate) struct EagerSetItems {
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
        || el.style.display() == taffy::style::Display::None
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
    if role == accesskit::Role::Row {
        EagerRowKind::Row
    } else if crate::a11y::roles::ordered_set_item_in(role, accesskit::Role::Window) {
        EagerRowKind::Item
    } else {
        EagerRowKind::None
    }
}

impl EagerSetItems {
    pub(crate) fn from_children(children: &[El]) -> Self {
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
    pub(crate) fn pos_of(&self, index: usize, container_is_ordered_set: bool) -> Option<(usize, usize)> {
        if container_is_ordered_set && !self.with_rows.is_empty() {
            Some((*self.with_rows.get(index)?.as_ref()?, self.with_rows_total))
        } else {
            Some((*self.items.get(index)?.as_ref()?, self.item_total))
        }
    }

    #[inline]
    pub(crate) fn total(&self, container_is_ordered_set: bool) -> usize {
        if container_is_ordered_set && !self.with_rows.is_empty() {
            self.with_rows_total
        } else {
            self.item_total
        }
    }
}

pub(crate) type BuildFn = dyn Fn(crate::states::StatesRef<'_>, usize) -> El;

/// Monomorphized batch key operations for [`RowSource`].
///
/// Hoists the `StatesRef` downcast and virtual dispatch once per commit/splice instead of once
/// per row, letting LLVM inline the key closure and compare UTF-8 bytes directly via
/// `RowKey::as_bytes()` without per-row UTF-8 validation.
pub(crate) trait RowKeyOps {
    fn common_prefix(
        &self,
        state: crate::states::StatesRef<'_>,
        existing: &[crate::el::virtual_list::RowKey],
        limit: usize,
    ) -> usize;

    fn common_suffix(
        &self,
        state: crate::states::StatesRef<'_>,
        existing: &[crate::el::virtual_list::RowKey],
        prefix: usize,
        count: usize,
    ) -> usize;

    fn key_mismatch(
        &self,
        state: crate::states::StatesRef<'_>,
        index: usize,
        expected: &str,
    ) -> Option<String>;

    fn collect_range(
        &self,
        state: crate::states::StatesRef<'_>,
        range: std::ops::Range<usize>,
        out: &mut Vec<crate::el::virtual_list::RowKey>,
    );

    #[cfg(test)]
    fn cow_key<'a>(&self, state: crate::states::StatesRef<'a>, index: usize) -> Cow<'a, str>;
}

struct CowKeyOps<S, F> {
    key: F,
    _state: std::marker::PhantomData<fn(&S)>,
}

impl<S: 'static, F> RowKeyOps for CowKeyOps<S, F>
where
    F: for<'a> Fn(&'a S, usize) -> Cow<'a, str> + 'static,
{
    fn common_prefix(
        &self,
        s: crate::states::StatesRef<'_>,
        existing: &[crate::el::virtual_list::RowKey],
        limit: usize,
    ) -> usize {
        let st = state::<S>(s);
        for (i, exp) in existing[..limit].iter().enumerate() {
            if (self.key)(st, i).as_bytes() != exp.as_bytes() {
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
        let st = state::<S>(s);
        let old_len = existing.len();
        let max_suf = (old_len - prefix).min(count - prefix);
        let mut k = 0usize;
        while k < max_suf {
            let old_i = old_len - 1 - k;
            let new_i = count - 1 - k;
            if (self.key)(st, new_i).as_bytes() != existing[old_i].as_bytes() {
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
        let got = (self.key)(state::<S>(s), index);
        (got.as_bytes() != expected.as_bytes()).then(|| got.into_owned())
    }

    fn collect_range(
        &self,
        s: crate::states::StatesRef<'_>,
        range: std::ops::Range<usize>,
        out: &mut Vec<crate::el::virtual_list::RowKey>,
    ) {
        let st = state::<S>(s);
        for i in range {
            out.push(crate::el::virtual_list::RowKey::from((self.key)(st, i)));
        }
    }

    #[cfg(test)]
    fn cow_key<'a>(&self, s: crate::states::StatesRef<'a>, index: usize) -> Cow<'a, str> {
        (self.key)(state::<S>(s), index)
    }
}

struct WithKeyOps<S, F> {
    key: F,
    _state: std::marker::PhantomData<fn(&S)>,
}

impl<S: 'static, F> RowKeyOps for WithKeyOps<S, F>
where
    F: Fn(&S, usize, &mut dyn FnMut(&str)) + 'static,
{
    fn common_prefix(
        &self,
        s: crate::states::StatesRef<'_>,
        existing: &[crate::el::virtual_list::RowKey],
        limit: usize,
    ) -> usize {
        let st = state::<S>(s);
        for (i, exp) in existing[..limit].iter().enumerate() {
            let expected = exp.as_bytes();
            let mut matched = expected.is_empty();
            (self.key)(st, i, &mut |k| matched = k.as_bytes() == expected);
            if !matched {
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
        let st = state::<S>(s);
        let old_len = existing.len();
        let max_suf = (old_len - prefix).min(count - prefix);
        let mut k = 0usize;
        while k < max_suf {
            let old_i = old_len - 1 - k;
            let new_i = count - 1 - k;
            let expected = existing[old_i].as_bytes();
            let mut matched = expected.is_empty();
            (self.key)(st, new_i, &mut |got| matched = got.as_bytes() == expected);
            if !matched {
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
        let st = state::<S>(s);
        let mut mismatch: Option<String> = None;
        let mut called = false;
        (self.key)(st, index, &mut |k| {
            called = true;
            mismatch = (k.as_bytes() != expected.as_bytes()).then(|| k.to_owned());
        });
        if called {
            mismatch
        } else {
            (!expected.is_empty()).then(String::new)
        }
    }

    fn collect_range(
        &self,
        s: crate::states::StatesRef<'_>,
        range: std::ops::Range<usize>,
        out: &mut Vec<crate::el::virtual_list::RowKey>,
    ) {
        let st = state::<S>(s);
        for i in range {
            let mut key: Option<crate::el::virtual_list::RowKey> = None;
            (self.key)(st, i, &mut |k| key = Some(crate::el::virtual_list::RowKey::new(k)));
            out.push(key.unwrap_or_default());
        }
    }

    #[cfg(test)]
    fn cow_key<'a>(&self, _s: crate::states::StatesRef<'a>, _index: usize) -> Cow<'a, str> {
        panic!("expected Cow key source")
    }
}

static NEXT_ROW_SOURCE_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// The rows of an index-built list, built at layout time from the window's state.
pub(crate) struct RowSource {
    pub(crate) id: std::num::NonZeroU64,
    pub(crate) count: usize,
    key: Box<dyn RowKeyOps>,
    pub(crate) build: Box<BuildFn>,
    pub(crate) deps: Option<crate::memo::deferred::Deferred>,
    pub(crate) provided: Option<Rc<crate::runtime::ScopeNode>>,
    tracked: bool,
}

fn key_fn<F: for<'a> Fn(crate::states::StatesRef<'a>, usize) -> Cow<'a, str>>(f: F) -> F {
    f
}

fn state<S: 'static>(s: crate::states::StatesRef<'_>) -> &S {
    s.cast::<S>().expect("virtual rows registered for a different state type than the window's")
}

impl RowSource {
    /// A full mounted window replaces the live row set. Outside a memo, retain the existing
    /// whole-list recorder; memo-owned sources record each row so remounts can evict its reads.
    pub(crate) fn record<R>(&self, build: impl FnOnce() -> R) -> (R, crate::memo::Reads) {
        let Some(deps) = &self.deps else { return crate::memo::recording(build) };
        deps.retain(|_| false);
        let out = build();
        (out, deps.reads())
    }

    pub(crate) fn record_row<R>(&self, index: usize, build: impl FnOnce() -> R) -> R {
        let Some(deps) = &self.deps else { return build() };
        let (out, reads) = crate::memo::recording_with(self.tracked, build);
        deps.insert(index, reads);
        out
    }

    pub(crate) fn build_row(&self, state: crate::states::StatesRef<'_>, index: usize) -> El {
        crate::runtime::with_provided(self.provided.as_ref(), || {
            self.record_row(index, || (self.build)(state, index))
        })
    }

    pub(crate) fn build_row_unrecorded(&self, state: crate::states::StatesRef<'_>, index: usize) -> El {
        crate::runtime::with_provided(self.provided.as_ref(), || (self.build)(state, index))
    }

    pub(crate) fn retain_rows(&self, live: impl FnMut(usize) -> bool) {
        if let Some(deps) = &self.deps { deps.retain(live); }
    }

    #[inline]
    pub(crate) fn is_tracked(&self) -> bool {
        self.tracked
    }

    pub(crate) fn new<S: 'static>(
        count: usize,
        key: impl for<'a> Fn(&'a S, usize) -> Cow<'a, str> + 'static,
        build: impl Fn(&S, usize) -> El + 'static,
    ) -> Self {
        Self::from_parts(
            count,
            Box::new(CowKeyOps { key, _state: std::marker::PhantomData::<fn(&S)> }),
            Box::new(move |s, i| build(state::<S>(s), i)),
        )
    }

    pub(crate) fn new_with_key<S: 'static>(
        count: usize,
        key: impl Fn(&S, usize, &mut dyn FnMut(&str)) + 'static,
        build: impl Fn(&S, usize) -> El + 'static,
    ) -> Self {
        Self::from_parts(
            count,
            Box::new(WithKeyOps { key, _state: std::marker::PhantomData::<fn(&S)> }),
            Box::new(move |s, i| build(state::<S>(s), i)),
        )
    }

    #[cfg(test)]
    pub(super) fn cow_key<'a>(&self, state: crate::states::StatesRef<'a>, index: usize) -> Cow<'a, str> {
        self.key.cow_key(state, index)
    }

    /// Length of the longest matching prefix between `self` and `existing`.
    #[inline]
    pub(crate) fn common_prefix_len(
        &self,
        state: crate::states::StatesRef<'_>,
        existing: &[crate::el::virtual_list::RowKey],
    ) -> usize {
        let limit = self.count.min(existing.len());
        if limit == 0 {
            return 0;
        }
        self.key.common_prefix(state, existing, limit)
    }

    /// Length of the longest matching suffix between `self` and `existing` after `prefix`.
    #[inline]
    pub(crate) fn common_suffix_len(
        &self,
        state: crate::states::StatesRef<'_>,
        existing: &[crate::el::virtual_list::RowKey],
        prefix: usize,
    ) -> usize {
        if prefix >= self.count || prefix >= existing.len() {
            return 0;
        }
        self.key.common_suffix(state, existing, prefix, self.count)
    }

    pub(crate) fn all_keys_match(
        &self,
        state: crate::states::StatesRef<'_>,
        existing: &[crate::el::virtual_list::RowKey],
    ) -> bool {
        self.count == existing.len() && self.common_prefix_len(state, existing) == self.count
    }

    pub(crate) fn key_mismatch(
        &self,
        state: crate::states::StatesRef<'_>,
        index: usize,
        expected: &str,
    ) -> Option<String> {
        self.key.key_mismatch(state, index, expected)
    }

    pub(crate) fn collect_keys(
        &self,
        state: crate::states::StatesRef<'_>,
    ) -> Vec<crate::el::virtual_list::RowKey> {
        self.collect_keys_range(state, 0..self.count)
    }

    pub(crate) fn collect_keys_range(
        &self,
        state: crate::states::StatesRef<'_>,
        range: std::ops::Range<usize>,
    ) -> Vec<crate::el::virtual_list::RowKey> {
        let mut out = Vec::with_capacity(range.len());
        if !range.is_empty() {
            self.key.collect_range(state, range, &mut out);
        }
        out
    }

    fn from_parts(count: usize, key: Box<dyn RowKeyOps>, build: Box<BuildFn>) -> Self {
        let id = std::num::NonZeroU64::new(
            NEXT_ROW_SOURCE_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        )
        .expect("row source id counter");
        RowSource {
            id,
            count,
            key,
            build,
            deps: crate::memo::deferred::Deferred::capture(),
            provided: crate::runtime::capture_provided(),
            tracked: crate::tracked::is_recording(),
        }
    }
}

impl crate::el::virtual_list::VirtualList {
    /// Selection changes can unpin a row without a layout pass.
    pub(crate) fn retain_row_reads(&self) {
        if let Some(rows) = self.selection.pins.source().and_then(|s| s.rebuild()) {
            rows.retain_rows(|i| self.is_mounted(i) || self.keys.get(i).is_some_and(|key| {
                self.focused_row.as_deref() == Some(key.as_str()) || self.selection.pins.rows().iter().any(|r| r == key)
            }));
        }
    }
}

/// Queues a reveal when a `virtual_rows` list with `reveal_selected` names a new selected row
/// ([`El::virtual_selected_row`]) on a pass that reveals. Without a name, debug builds warn.
pub(crate) fn note_selected_row(v: &mut crate::el::virtual_list::VirtualList, el: &El, path: &str, reveals: bool) {
    let Some(selected) = &el.cold.focus.selected_row else {
        #[cfg(debug_assertions)]
        crate::tooling::perf_warn::reveal_selected_on_virtual_rows(path, el.cold.virtual_source);
        let _ = path;
        return;
    };
    if reveals && selected.as_deref() != v.selected_row.as_deref() {
        // Reuses both rows' existing `String` buffers (`clone_into` / `clone_from`) on reselection.
        match (selected.as_deref(), &mut v.selected_row) {
            (Some(key), Some(row)) => key.clone_into(row),
            (key, row) => *row = key.map(str::to_owned),
        }
        v.reveal_selected.clone_from(&v.selected_row);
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
pub(crate) fn prepare_grid_full_row(row: &mut El, full_row_width: f32) {
    row.style.set_grid_column_full();
    if full_row_width > 0.0 {
        let w = row.style.size().width;
        if w == taffy::style::Dimension::auto() || w == taffy::style::Dimension::percent(1.0) {
            row.style.set_width(taffy::style::Dimension::length(full_row_width));
        }
    }
}

pub(crate) fn prepare_sticky_row(row: &mut El, pinned_out_of_window: Option<(f32, f32, f32)>) {
    let sticky = row.cold_mut().sticky.get_or_insert_with(Default::default);
    sticky.ensure_top();
    if let Some((top, pad_left, pad_right)) = pinned_out_of_window {
        row.set_pin(Some(pad_left), Some(top), Some(pad_right), None);
        if (pad_left > 0.0 || pad_right > 0.0)
            && row.style.size().width == taffy::style::Dimension::percent(1.0)
        {
            row.style.set_width(taffy::style::Dimension::auto());
        }
    }
}

#[cfg(test)]
#[path = "virtual_rows_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "virtual_rows_append_tests.rs"]
mod append_tests;

#[cfg(test)]
#[path = "virtual_rows_heights_tests.rs"]
mod heights_tests;



#[cfg(test)]
#[path = "erased_virtual_tests.rs"]
mod erased_virtual_tests;

#[cfg(test)]
#[path = "virtual_rows_key_with_tests.rs"]
mod key_with_tests;
