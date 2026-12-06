//! Index-built virtual rows: [`El::virtual_rows`](crate::El::virtual_rows) gives a virtual
//! list a row count, a key per index and a builder per index. Layout builds only the rows in
//! the mounted window, so a commit costs a key check per row plus the rows it mounts, however
//! long the list is.

use std::borrow::Cow;
use std::rc::Rc;

use crate::El;
use crate::el::ElFlags;
use crate::states::downcast;

impl El {
    /// Window keyed rows of a growth stack inside a vertical scroll viewport.
    /// Unvisited rows use an estimated height; measurement preserves the visible anchor.
    /// Offscreen rows have no layout, text or scene nodes.
    ///
    /// Use [`El::virtual_rows`] unless the list is short: the view still builds every row
    /// handed to `virtualize` on every commit, mounted or not. Debug builds warn once per list
    /// that builds more than 200 rows and four times what it mounts.
    ///
    /// The same element must also be a growth stack: call `.growth(GrowthSpec)` on it as well
    /// as `.virtualize(..)`, and put it inside a `.scroll(..)` viewport: as its content, or
    /// under or among other content in it, at any depth (a page whose figures sit above a long
    /// list in one scroll). It windows against the nearest viewport around it. Layout panics
    /// with the element's path otherwise.
    ///
    /// ```
    /// # use rune::{El, GrowthSpec, ScrollSpec, col};
    /// # let rows: Vec<El> = Vec::new();
    /// # let _ =
    /// col().scroll(ScrollSpec { stick_bottom: false }).grow(1.0).child(
    ///     col().key("rows").growth(GrowthSpec::default()).virtualize(32.0).children(rows),
    /// )
    /// # ;
    /// ```
    #[cfg_attr(debug_assertions, track_caller)]
    pub fn virtualize(mut self, estimated_row_height: f32) -> Self {
        self.cold_mut().virtual_estimate = Some(estimated_row_height.max(1.0));
        self.flags.set(ElFlags::HAS_VIRTUAL, true);
        #[cfg(debug_assertions)]
        { self.cold_mut().virtual_source = Some(std::panic::Location::caller()); }
        self
    }

    /// [`El::virtualize`] with rows built by index: `count` rows, row `i` keyed `key(s, i)` and
    /// built by `build(s, i)`. Layout calls `build` only for the rows in the mounted window (the
    /// viewport and up to two viewports either side), after it knows where that window is, so a
    /// commit costs one `key` call per row plus the rows it mounts, however long the list is.
    /// Rows new to the window beyond the viewport mount half a viewport per side per frame, so a
    /// jump or a prepended page doesn't lay out three viewports of text at once.
    /// Both closures get the window's state, so they capture nothing borrowed.
    ///
    /// Everything `virtualize` does holds: rows keep their measured heights by key while the key
    /// stays, unvisited rows use the estimate, inserting or prepending rows keeps the reader's row
    /// in place, and [`Tx::scroll_into_view`](crate::Tx::scroll_into_view) reaches any row by key.
    /// [`El::reveal_selected`] needs the selected row's key from
    /// [`El::virtual_selected_row`], since rows outside the window aren't built to say they are
    /// selected (without it, debug builds warn once per list); or reveal rows from
    /// selection-moving handlers via [`Tx::scroll_into_view`](crate::Tx::scroll_into_view) or
    /// [`Tx::scroll_into_view_in`](crate::Tx::scroll_into_view_in) (or
    /// [`Tx::scroll_center`](crate::Tx::scroll_center) /
    /// [`Tx::scroll_key_to`](crate::Tx::scroll_key_to)). A row's key is `key(s, i)`, whatever
    /// key its element had. The same element needs `.growth(GrowthSpec)` and must be inside a
    /// `.scroll(..)` viewport (see [`El::virtualize`]), and holds no other children.
    ///
    /// A row outside the window isn't built, so it has no elements at all: the inspector,
    /// `Runtime::elements`, accessibility, Tab order, text selection and matched elements see the
    /// built rows only. A focused field in a row that scrolls out keeps its focus and typing (its
    /// row is built for that, not mounted); a field focused from state in a row that isn't built
    /// takes focus once the row is. A [`memo`](crate::memo()) inside `build` keeps its subtree while
    /// the row stays built; a row built again after scrolling out builds afresh.
    ///
    /// Handlers in a row must find their item by its key or id, never by `i`. An index is only
    /// where the item sat when the row was built: a row kept by `memo` keeps its handlers while
    /// rows are inserted or removed above it, so a handler holding `i` would act on whatever
    /// item moved into that slot.
    ///
    /// ```
    /// # use rune::{El, GrowthSpec, ScrollSpec, col, el, memo};
    /// # struct Message { id: String, revision: u64 }
    /// # struct App { messages: Vec<Message> }
    /// # impl App { fn open(&mut self, _: &str) {} }
    /// # fn message(_: &Message) -> El { el() }
    /// # let s = App { messages: Vec::new() };
    /// # let _ =
    /// col().scroll(ScrollSpec { stick_bottom: true }).grow(1.0).child(
    ///     col().key("rows").growth(GrowthSpec::default()).virtual_rows(s.messages.len(), 72.0,
    ///         |s: &App, i| s.messages[i].id.as_str().into(),
    ///         |s: &App, i| {
    ///             let m = &s.messages[i];
    ///             let id = m.id.clone();
    ///             memo(&m.id, m.revision, || message(m).on_press(move |s: &mut App| s.open(&id)))
    ///         }),
    /// )
    /// # ;
    /// ```
    ///
    /// Tracked values read by the lazy row builder invalidate any enclosing region, even
    /// though rows build later during layout or a scroll-only remount.
    #[cfg_attr(debug_assertions, track_caller)]
    pub fn virtual_rows<S: 'static>(
        mut self,
        count: usize,
        estimated_row_height: f32,
        key: impl for<'a> Fn(&'a S, usize) -> Cow<'a, str> + 'static,
        build: impl Fn(&S, usize) -> El + 'static,
    ) -> Self {
        let cold = self.cold_mut();
        cold.virtual_axis = Some(crate::el::virtual_list::VirtualAxis::Vertical);
        cold.virtual_rows = Some(Rc::new(RowSource::new(count, key, build)));
        self.virtualize(estimated_row_height)
    }

    /// Horizontal counterpart to [`El::virtual_rows`]: windows `count` items along the X axis
    /// inside a [`scroll_x`](El::scroll_x) or [`scroll_xy`](El::scroll_xy) viewport.
    ///
    /// Only items intersecting the horizontal viewport plus overscan are built and mounted,
    /// and horizontal scrolling takes the cheap `CommitKind::Remount` fast path without
    /// re-running `view`. Unlike vertical [`El::virtual_rows`], `.growth(GrowthSpec)` is optional
    /// (if present, vertical growth stacking is skipped so items never stack diagonally).
    ///
    /// Works with [`El::virtual_rows_version`], [`El::virtual_rows_append_only`],
    /// [`El::virtual_overscan`] and [`El::on_visible_rows`].
    ///
    /// ```
    /// # use rune::{El, el, row};
    /// # struct App { count: usize }
    /// # let s = App { count: 10_000 };
    /// # let _ =
    /// row().key("strip").size(800.0, 120.0).scroll_x().child(
    ///     row().key("cols").h_full().gap(8.0).virtual_cols(
    ///         s.count,
    ///         96.0,
    ///         |_: &App, i| format!("c{i}").into(),
    ///         |_: &App, _| el().size(96.0, 96.0),
    ///     ),
    /// )
    /// # ;
    /// ```
    #[cfg_attr(debug_assertions, track_caller)]
    pub fn virtual_cols<S: 'static>(
        mut self,
        count: usize,
        estimated_col_width: f32,
        key: impl for<'a> Fn(&'a S, usize) -> Cow<'a, str> + 'static,
        build: impl Fn(&S, usize) -> El + 'static,
    ) -> Self {
        if matches!(
            self.style.flex_direction(),
            taffy::style::FlexDirection::Column | taffy::style::FlexDirection::ColumnReverse
        ) {
            self.style.set_flex_direction(taffy::style::FlexDirection::Row);
        }
        let cold = self.cold_mut();
        cold.virtual_axis = Some(crate::el::virtual_list::VirtualAxis::Horizontal);
        cold.virtual_rows = Some(Rc::new(RowSource::new(count, key, build)));
        self.virtualize(estimated_col_width)
    }

    /// Virtualized 2D wrapped grid of `count` tiles inside a vertical [`scroll`](El::scroll) or
    /// [`scroll_xy`](El::scroll_xy) viewport.
    ///
    /// Each tile has width `cell_size.0` and estimated height `cell_size.1`; row and column gaps
    /// come from this element's [`El::gap`] / [`El::gaps`]. By default the column count is
    /// derived automatically from the container's available width and reflows on resize without
    /// re-keying tiles (preserving tile `NodeId`s, memos, and scroll anchor); pass
    /// [`El::virtual_grid_cols`] to lock a fixed column count.
    ///
    /// Only tiles belonging to grid rows in the vertical viewport plus overscan are built and
    /// mounted, and scrolling takes the `CommitKind::Remount` fast path without re-running `view`.
    ///
    /// ```
    /// # use rune::{El, ScrollSpec, col, el};
    /// # struct App { count: usize }
    /// # let s = App { count: 20_000 };
    /// # let _ =
    /// col().key("scroll").size(800.0, 600.0).scroll(ScrollSpec { stick_bottom: false }).child(
    ///     col().key("grid").w_full().gap(8.0).virtual_grid(
    ///         s.count,
    ///         (96.0, 96.0),
    ///         |_: &App, i| format!("t{i}").into(),
    ///         |_: &App, _| el().size(96.0, 96.0),
    ///     ),
    /// )
    /// # ;
    /// ```
    #[cfg_attr(debug_assertions, track_caller)]
    pub fn virtual_grid<S: 'static>(
        mut self,
        count: usize,
        cell_size: (f32, f32),
        key: impl for<'a> Fn(&'a S, usize) -> Cow<'a, str> + 'static,
        build: impl Fn(&S, usize) -> El + 'static,
    ) -> Self {
        let cell_w = if cell_size.0.is_finite() { cell_size.0.max(1.0) } else { 1.0 };
        let cell_h = if cell_size.1.is_finite() { cell_size.1.max(1.0) } else { 1.0 };
        let prev_cols = self.cold.virtual_grid.and_then(|g| g.cols);
        let cold = self.cold_mut();
        cold.virtual_axis = Some(crate::el::virtual_list::VirtualAxis::Vertical);
        cold.virtual_grid = Some(crate::el::virtual_list::VirtualGridSpec { cell_w, cols: prev_cols });
        cold.virtual_rows = Some(Rc::new(RowSource::new(count, key, build)));
        self.virtualize(cell_h)
    }

    /// Locks an [`El::virtual_grid`] container to a fixed column count (`cols.max(1)`) instead
    /// of deriving columns from the container's available width. May be called before or after
    /// [`El::virtual_grid`].
    pub fn virtual_grid_cols(mut self, cols: usize) -> Self {
        let cols = Some(cols.max(1));
        let cold = self.cold_mut();
        match &mut cold.virtual_grid {
            Some(g) => g.cols = cols,
            None => cold.virtual_grid = Some(crate::el::virtual_list::VirtualGridSpec { cell_w: 0.0, cols }),
        }
        self
    }

    /// Tells [`El::virtual_rows`] its keys are those of the last commit that gave the same
    /// `version`, so layout skips calling `key` for every row to find out. A list of tens of
    /// thousands of rows then commits in time independent of its length. Change `version`
    /// whenever rows are reordered, replaced or any row's key changes while the row count stays
    /// the same (a change in `count` is always detected without a bump; add
    /// [`El::virtual_rows_append_only`] when a growing count only appends at the end); with a
    /// stale version on an in-place change the rows keep their old keys.
    pub fn virtual_rows_version(mut self, version: impl std::hash::Hash) -> Self {
        self.cold_mut().virtual_rows_version = Some(crate::memo::hash_of(&version));
        self
    }

    /// Promises [`El::virtual_rows`] that when `count` grows (and [`El::virtual_rows_version`],
    /// if set, is unchanged), the existing rows keep their keys in order and the extra rows are
    /// appended at the end. Layout then reads only the new keys and updates row bookkeeping in
    /// time proportional to the appended rows rather than the full list.
    ///
    /// A shrinking list or a changed [`El::virtual_rows_version`] still takes the full rekey
    /// path, so a growing list can combine `virtual_rows_append_only()` with a version bump
    /// whenever it filters, sorts or resets.
    ///
    /// If the promise is broken (an existing row's key changes alongside an append without a
    /// version bump), start, midpoint and end checks (plus mounted rows in debug builds) detect
    /// the mismatch and fall back to the full rekey path; debug builds warn once per list when
    /// a broken prefix or stale mounted row is seen.
    #[cfg_attr(debug_assertions, track_caller)]
    pub fn virtual_rows_append_only(mut self) -> Self {
        self.cold_mut().virtual_rows_append_only = true;
        #[cfg(debug_assertions)]
        { self.cold_mut().virtual_append_source = Some(std::panic::Location::caller()); }
        self
    }

    /// Sets how far a virtual list ([`El::virtual_rows`] or [`El::virtualize`]) keeps rows
    /// mounted beyond its scroll viewport, in multiples of the viewport height.
    ///
    /// - `overscan`: viewports of rows mounted on each side of the viewport (default `2.0`, so
    ///   about 5 viewports total in the middle of a long list).
    /// - `edge`: how close the viewport may come to either end of the mounted window before a
    ///   commit moves the window (default `1.75` for [`El::virtual_rows`], `0.5` for
    ///   [`El::virtualize`]).
    ///
    /// Smaller values mount fewer offscreen rows and reduce per-frame scroll work, at the cost of
    /// more frequent window-move commits while scrolling (good for long fixed-height tables).
    /// Larger values commit less often while keeping more offscreen nodes mounted.
    ///
    /// `overscan` is clamped to `0.0..=8.0`. When `overscan == 0.0`, `edge` is clamped to `0.0`
    /// (viewport rows only); otherwise `edge` is clamped to `0.0..=(overscan - 0.05).min(overscan * 0.95).max(0.0)`
    /// so consecutive frames never oscillate. Non-finite inputs (`NaN`, `±∞`) are ignored.
    ///
    /// Setting `virtual_overscan` also disables the default 32-row minimum mounted floor when the
    /// list is pinned to its end inside a `stick_bottom` viewport, so small viewports mount only
    /// what the viewport and `overscan` ask for.
    ///
    /// ```
    /// # use rune::{GrowthSpec, ScrollSpec, col, text};
    /// # struct App { rows: Vec<String> }
    /// # let s = App { rows: vec!["row-0".into()] };
    /// # let _ =
    /// col().scroll(ScrollSpec { stick_bottom: false }).grow(1.0).child(
    ///     col().key("rows").growth(GrowthSpec::default())
    ///         .virtual_rows(
    ///             s.rows.len(),
    ///             22.0,
    ///             |s: &App, i| s.rows[i].as_str().into(),
    ///             |s: &App, i| text(&s.rows[i]),
    ///         )
    ///         .virtual_overscan(0.5, 0.25),
    /// )
    /// # ;
    /// ```
    pub fn virtual_overscan(mut self, overscan: f32, edge: f32) -> Self {
        if let Some(pair) = crate::el::virtual_list::clamp_virtual_overscan(overscan, edge) {
            self.cold_mut().virtual_overscan = Some(pair);
        }
        self
    }

    /// Supplies a known main-axis extent for each item index `0..count` in a virtual list
    /// ([`El::virtual_rows`], [`El::virtualize`], [`El::virtual_cols`], or [`El::virtual_grid`]),
    /// used in place of the uniform estimate for rows not yet mounted.
    ///
    /// Return either an `f32` when every item has a known extent, or an `Option<f32>` (`Some(h)`
    /// for known items, `None` to fall back to the uniform estimate). Non-finite values (`NaN`,
    /// `±∞`) fall back to the uniform estimate; negative finite values clamp to `0.0`.
    ///
    /// - Before a row mounts, its known extent determines the total content extent (and scroll bar
    ///   size), [`El::on_visible_rows`], and jump targets ([`Tx::scroll_key_to`](crate::Tx::scroll_key_to),
    ///   [`Tx::scroll_into_view`](crate::Tx::scroll_into_view), [`Tx::scroll_center`](crate::Tx::scroll_center))
    ///   from the first frame without laying out offscreen rows.
    /// - Once a row mounts and lays out, its measured extent takes precedence while its known
    ///   extent stays unchanged.
    /// - When a row's known extent changes on a later commit (for example after a zoom change),
    ///   its cached measurement is invalidated so both mounted and offscreen rows update together
    ///   and scroll anchoring compensates accurately.
    /// - For [`El::virtual_grid`], each wrapped grid row takes the maximum known height among the
    ///   items in that row.
    ///
    /// ```
    /// # use rune::{El, GrowthSpec, ScrollSpec, col, el};
    /// # struct Page { id: String, height: f32 }
    /// # struct Pdf { pages: Vec<Page>, zoom: f32 }
    /// # let s = Pdf { pages: vec![Page { id: "p0".into(), height: 842.0 }], zoom: 1.0 };
    /// # let _ =
    /// col().scroll(ScrollSpec { stick_bottom: false }).grow(1.0).child(
    ///     col().key("pages").growth(GrowthSpec::default())
    ///         .virtual_rows(
    ///             s.pages.len(),
    ///             842.0,
    ///             |s: &Pdf, i| s.pages[i].id.as_str().into(),
    ///             |s: &Pdf, i| el().w_full().h(s.pages[i].height * s.zoom),
    ///         )
    ///         .virtual_row_heights(|s: &Pdf, i| s.pages[i].height * s.zoom),
    /// )
    /// # ;
    /// ```
    pub fn virtual_row_heights<S: 'static, H: Into<Option<f32>>>(
        mut self,
        height: impl Fn(&S, usize) -> H + 'static,
    ) -> Self {
        self.cold_mut().virtual_row_heights = Some(RowHeights::new(height));
        self
    }

    /// Tells [`El::virtual_row_heights`] its per-row extents are unchanged while `version`
    /// (together with row count, keys, grid column count, display/text scale, zoom, languages,
    /// icon swap size, cross-axis size and any `Tracked` values read by the callback) matches
    /// the last scan, so steady frames skip the `0..count` scan. Hash every input the height
    /// callback depends on (such as height-mark/recall generation, width bucket, zoom or row
    /// expansion state); bump it whenever any existing row's known height changes. On non-grid
    /// [`El::virtual_rows_append_only`] growth with an unchanged `version`, only the appended
    /// suffix is queried.
    pub fn virtual_row_heights_version(mut self, version: impl std::hash::Hash) -> Self {
        self.cold_mut().virtual_row_heights_version = Some(crate::memo::hash_of(&version));
        self
    }

    /// Supplies each mounted virtual row's accessibility set position without attaching
    /// [`El::position_in_set`] to the row element itself, so [`memo`](crate::memo()) rows do not
    /// invalidate when rows are prepended or inserted above them.
    ///
    /// Called only for mounted rows during accessibility passes, with the row's 0-based index in
    /// the virtual list:
    /// - Return `None` for non-item rows (date headers, section dividers, loaders): no
    ///   `position_in_set` / `aria-posinset` or `size_of_set` / `aria-setsize` is emitted.
    /// - Return `Some((pos, size))` with a 1-based `pos` and optional set `size`. Passing `None`
    ///   for `size` indicates an unknown total: web emits `aria-setsize="-1"`, AccessKit omits
    ///   `size_of_set`, and the container does not fall back to the loaded row count.
    ///
    /// An explicit [`El::position_in_set`] on a row still takes precedence over this callback.
    ///
    /// ```
    /// # use rune::{GrowthSpec, ScrollSpec, col, el};
    /// # struct Row { is_divider: bool, item_pos: usize }
    /// # let rows: Vec<Row> = Vec::new();
    /// # let total_items: Option<usize> = Some(0);
    /// let positions: Vec<Option<(usize, Option<usize>)>> = rows
    ///     .iter()
    ///     .map(|r| (!r.is_divider).then_some((r.item_pos, total_items)))
    ///     .collect();
    /// let _ = col().scroll(ScrollSpec { stick_bottom: false }).grow(1.0).child(
    ///     col().key("feed").role("feed").growth(GrowthSpec::default())
    ///         .virtual_rows(
    ///             rows.len(),
    ///             48.0,
    ///             |_: &(), i| format!("r{i}").into(),
    ///             |_: &(), _| el().role("article").h(48.0),
    ///         )
    ///         .virtual_row_set_pos(move |i| positions.get(i).copied().flatten()),
    /// );
    /// ```
    pub fn virtual_row_set_pos(
        mut self,
        f: impl Fn(usize) -> Option<(usize, Option<usize>)> + 'static,
    ) -> Self {
        self.cold_mut().virtual_row_set_pos = Some(RowSetPos(Rc::new(f)));
        self
    }

    /// Marks the given 0-based row indices in a virtual list ([`El::virtual_rows`] or
    /// [`El::virtualize`]) as sticky section headers.
    ///
    /// Each marked row sticks to the top of its scroll viewport across every row of its section
    /// (up to the next marked header, or the end of the list for the last section), even after
    /// scrolling far past the header's own index so it leaves the normal mounted window. As the
    /// next section's header rises from below, it smoothly pushes the active header out of view,
    /// matching iOS `UITableView` and CSS `position: sticky`.
    ///
    /// A marked header row automatically receives `sticky_top(0.0)` if it does not already set
    /// one; setting [`El::sticky_top`], [`El::sticky_top_showing`], [`El::stuck_shadow`],
    /// [`El::stuck_fade`] or [`El::stuck_reveal`] on the header row element customizes its inset
    /// and visuals. Indices may be passed in any order; duplicates and out-of-bounds indices are
    /// ignored.
    ///
    /// ```
    /// # use rune::{GrowthSpec, ScrollSpec, col, el, text};
    /// # struct App { count: usize }
    /// # let s = App { count: 200 };
    /// # let _ =
    /// col().scroll(ScrollSpec { stick_bottom: false }).grow(1.0).child(
    ///     col().key("list").growth(GrowthSpec::default())
    ///         .virtual_rows(
    ///             s.count,
    ///             24.0,
    ///             |_: &App, i| format!("r{i}").into(),
    ///             |_: &App, i| {
    ///                 if i % 50 == 0 {
    ///                     el().h(30.0).sticky_top(0.0).child(text(format!("Section {}", i / 50)))
    ///                 } else {
    ///                     el().h(24.0).child(text(format!("Item {i}")))
    ///                 }
    ///             },
    ///         )
    ///         .virtual_sticky_headers([0, 50, 100, 150]),
    /// )
    /// # ;
    /// ```
    pub fn virtual_sticky_headers(mut self, headers: impl IntoIterator<Item = usize>) -> Self {
        let mut indices: Vec<usize> = headers.into_iter().collect();
        indices.sort_unstable();
        indices.dedup();
        self.cold_mut().virtual_sticky_headers = (!indices.is_empty()).then(|| Rc::from(indices));
        self
    }

    /// On a virtual list ([`El::virtualize`] or [`El::virtual_rows`]), called with the index
    /// range `start..end` of rows currently visible in its scroll viewport: on its first layout,
    /// and whenever that range or the rows change. Changes from commits, rekeys, wheel scrolls
    /// and scroll requests are delivered in the same frame (bounded against feedback loops);
    /// range changes during scroll momentum or glides arrive on the next animation frame. Return
    /// `true` when `f` changed state the view reads (so the view runs again in that frame), or
    /// `false` when it only updated bookkeeping (so scrolling or rekeying when the view's output
    /// does not depend on the range skips an extra view run and frame).
    #[track_caller]
    pub fn on_visible_rows<S: 'static>(
        mut self,
        f: impl Fn(&mut S, std::ops::Range<usize>) -> bool + 'static,
    ) -> Self {
        self.handlers.on_visible_rows = Some(Rc::new(move |s, r| f(downcast::<S>(s), r)));
        #[cfg(debug_assertions)]
        { self.handlers.sites.visible_rows = Some(std::panic::Location::caller()); }
        self
    }
}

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
        let id = std::num::NonZeroU64::new(
            NEXT_ROW_HEIGHTS_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        )
        .expect("row heights id counter");
        RowHeights { id, func: Rc::new(move |s, i| f(state::<S>(s), i).into()) }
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

/// Ordered-set item ordinals computed from all eager [`El::virtualize`](crate::El::virtualize)
/// children before windowing culls offscreen rows, matching Chromium's `ComputeSetSizePosInSet`.
#[derive(Debug, Default)]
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

pub(crate) type KeyFn = dyn for<'a> Fn(crate::states::StatesRef<'a>, usize) -> Cow<'a, str>;
pub(crate) type BuildFn = dyn Fn(crate::states::StatesRef<'_>, usize) -> El;

static NEXT_ROW_SOURCE_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// The rows of an index-built list, built at layout time from the window's state.
pub(crate) struct RowSource {
    pub(crate) id: std::num::NonZeroU64,
    pub(crate) count: usize,
    pub(crate) key: Box<KeyFn>,
    pub(crate) build: Box<BuildFn>,
    pub(crate) deps: Option<crate::memo::deferred::Deferred>,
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
        self.record_row(index, || (self.build)(state, index))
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
        let id = std::num::NonZeroU64::new(
            NEXT_ROW_SOURCE_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        )
        .expect("row source id counter");
        RowSource {
            id,
            count,
            key: Box::new(key_fn(move |s, i| key(state::<S>(s), i))),
            build: Box::new(move |s, i| build(state::<S>(s), i)),
            deps: crate::memo::deferred::Deferred::capture(),
            tracked: crate::tracked::is_recording(),
        }
    }
}

impl crate::el::virtual_list::VirtualList {
    /// Selection changes can unpin a row without a layout pass.
    pub(crate) fn retain_row_reads(&self) {
        if let Some(rows) = self.selection.pins.source().and_then(|s| s.rebuild()) {
            rows.retain_rows(|i| self.is_mounted(i) || self.keys.get(i).is_some_and(|key| {
                self.focused_row.as_ref() == Some(key) || self.selection.pins.rows().contains(key)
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
        v.selected_row = selected.as_deref().map(str::to_owned);
        v.reveal_selected = v.selected_row.clone();
    }
}

/// Prepares a virtual row marked by [`El::virtual_sticky_headers`]: ensures it carries
/// `StickyEdge::Top` (preserving any explicit `.sticky_top(inset)` / `stuck_shadow` / `stuck_fade`
/// / `stuck_reveal` on the row), and when `pinned_out_of_window` is `Some((top, pad_left, pad_right))`,
/// places it out of flow at its exact logical `top` inside the virtual list so `v.range` layout,
/// `v.before` padding and flex gaps remain unchanged.
pub(crate) fn prepare_sticky_row(row: &mut El, pinned_out_of_window: Option<(f32, f32, f32)>) {
    let sticky = row.cold_mut().sticky.get_or_insert_with(Default::default);
    if sticky.edge.is_none() {
        sticky.edge = Some(crate::el::StickyEdge::Top);
    }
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
#[path = "virtual_rows_overscan_tests.rs"]
mod overscan_tests;

#[cfg(test)]
#[path = "virtual_rows_reveal_tests.rs"]
mod reveal_tests;