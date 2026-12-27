//! Element builders for virtual rows, columns and grids.

use std::borrow::Cow;
use std::rc::Rc;

use crate::El;
use crate::el::ElFlags;
use crate::states::downcast;

use super::{RowHeights, RowLabels, RowSetPos, RowSource};

impl El {
    /// Window keyed rows of a growth stack inside a vertical scroll viewport.
    /// Unvisited rows use an estimated height; measurement preserves the visible anchor.
    /// Offscreen rows have no layout, text or scene nodes.
    ///
    /// Use [`El::virtual_rows`] unless the list is short: the view still builds every row
    /// handed to `virtualize` on every commit, mounted or not. Debug builds warn once per list
    /// that builds more than 200 rows and four times what it mounts.
    ///
    /// `.growth(GrowthSpec)` is optional: add it for animated row growth/feathering/closing
    /// holds, or omit it for plain, non-animated vertical stacking (for example in editable
    /// documents). Put it inside a `.scroll(..)` viewport: as its content, or under or among other
    /// content in it, at any depth (a page whose figures sit above a long list in one scroll). It
    /// windows against the nearest enclosing scroll viewport; without one, layout warns once and
    /// falls back to the window's viewport bounds. Requires the default-on `virtual-list` feature
    /// on `rune`; under `default-features = false` without it, every row mounts without windowing.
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
        crate::el::used::mark_virtual();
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
    /// key its element had. `.growth(GrowthSpec)` is optional; the element must be inside a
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
    ///
    /// Requires the default-on `virtual-list` feature on `rune`; under `default-features = false`
    /// without it, no rows are built and the container lays out 0 px tall (with a one-time stderr
    /// warning).
    #[cfg_attr(debug_assertions, track_caller)]
    pub fn virtual_rows<S: 'static>(
        self,
        count: usize,
        estimated_row_height: f32,
        key: impl for<'a> Fn(&'a S, usize) -> Cow<'a, str> + 'static,
        build: impl Fn(&S, usize) -> El + 'static,
    ) -> Self {
        self.set_virtual_rows(RowSource::new(count, key, build), estimated_row_height)
    }

    /// Like [`El::virtual_rows`], except `key` passes each row's key as a short-lived `&str`
    /// to `emit` instead of returning `Cow<'_, str>`.
    ///
    /// Use this when keys are formatted on the fly into a stack buffer: layout copies keys up to
    /// 22 UTF-8 bytes directly into inline row-key storage with zero heap allocation per row.
    #[cfg_attr(debug_assertions, track_caller)]
    pub fn virtual_rows_key_with<S: 'static>(
        self,
        count: usize,
        estimated_row_height: f32,
        key: impl Fn(&S, usize, &mut dyn FnMut(&str)) + 'static,
        build: impl Fn(&S, usize) -> El + 'static,
    ) -> Self {
        self.set_virtual_rows(RowSource::new_with_key(count, key, build), estimated_row_height)
    }

    /// Horizontal counterpart to [`El::virtual_rows`]: windows `count` items along the X axis
    /// inside a [`scroll_x`](El::scroll_x) or [`scroll_xy`](El::scroll_xy) viewport.
    ///
    /// Only items intersecting the horizontal viewport plus overscan are built and mounted,
    /// and horizontal scrolling takes the cheap `CommitKind::Remount` fast path without
    /// re-running `view`. Like vertical [`El::virtual_rows`], `.growth(GrowthSpec)` is optional
    /// (if present, vertical growth stacking is skipped so items never stack diagonally).
    ///
    /// Works with [`El::virtual_rows_version`], [`El::virtual_rows_append_only`],
    /// [`El::virtual_overscan`] and [`El::on_visible_rows`]. Requires the default-on
    /// `virtual-list` feature on `rune`; under `default-features = false` without it, no columns
    /// are built (with a one-time stderr warning).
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
        self,
        count: usize,
        estimated_col_width: f32,
        key: impl for<'a> Fn(&'a S, usize) -> Cow<'a, str> + 'static,
        build: impl Fn(&S, usize) -> El + 'static,
    ) -> Self {
        self.set_virtual_cols(RowSource::new(count, key, build), estimated_col_width)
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
    /// Requires the default-on `virtual-list` feature on `rune` (which also enables `css-grid`);
    /// under `default-features = false` without it, no tiles are built (with a one-time stderr
    /// warning).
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
        self,
        count: usize,
        cell_size: (f32, f32),
        key: impl for<'a> Fn(&'a S, usize) -> Cow<'a, str> + 'static,
        build: impl Fn(&S, usize) -> El + 'static,
    ) -> Self {
        self.set_virtual_grid(RowSource::new(count, key, build), cell_size)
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

    /// Explicitly versions the existing prefix `[0..prev_len)` of a
    /// [`El::virtual_rows_append_only`] list separately from [`El::virtual_rows_version`].
    ///
    /// When `count` grows and `virtual_rows_version` bumps on append, layout still fails closed to
    /// full key reconciliation unless `virtual_rows_prefix_version` is set and unchanged (proving
    /// `[0..prev_len)` keys remained invariant while only tail rows were appended). Bump this
    /// version whenever existing prefix keys are filtered, sorted, replaced, or reset.
    pub fn virtual_rows_prefix_version(mut self, version: impl std::hash::Hash) -> Self {
        self.cold_mut().virtual_rows_prefix_version = Some(crate::memo::hash_of(&version));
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
    /// Setting `virtual_overscan` also disables the default pixel-capped 32-row minimum mounted
    /// floor when the list is pinned to its end inside a `stick_bottom` viewport, so small
    /// viewports mount only what the viewport and `overscan` ask for.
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

    /// Keeps every item of a virtual list ([`El::virtual_rows`], [`El::virtualize`],
    /// [`El::virtual_cols`], or [`El::virtual_grid`]) mounted when its total item count is at most
    /// `cap` (`0`, the default, disables this policy and uses the normal overscan window).
    ///
    /// Preserves known heights, stamp caching, [`El::virtual_rows_append_only`], scroll anchoring,
    /// and strictly viewport-only [`El::on_visible_rows`], [`El::on_fully_visible_rows`], and
    /// [`El::on_visible_rows_detail`] reporting (reporting only rows overlapping the real scroll
    /// viewport, not `0..count`) without exceeding [`El::virtual_overscan`]'s cap. Once the item
    /// count exceeds `cap`, the list reverts to its normal overscan window. When active, all
    /// `0..count` items mount in one pass regardless of [`El::virtual_fill`]; mounted offscreen
    /// rows behave like overscanned rows in layout and accessibility (including any `rune-a11y`
    /// scroll-clipping filter and offscreen state). Values above `u32::MAX` clamp to `u32::MAX`.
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
    ///             80.0,
    ///             |s: &App, i| s.rows[i].as_str().into(),
    ///             |s: &App, i| text(&s.rows[i]),
    ///         )
    ///         .virtual_keep_mounted_up_to(200),
    /// )
    /// # ;
    /// ```
    pub fn virtual_keep_mounted_up_to(mut self, cap: usize) -> Self {
        self.cold_mut().virtual_keep_mounted_up_to = u32::try_from(cap).unwrap_or(u32::MAX);
        self
    }

    /// Sets how an index-built virtual list ([`El::virtual_rows`], [`El::virtual_cols`], or
    /// [`El::virtual_grid`]) fills its offscreen overscan window after mounting the visible
    /// viewport.
    ///
    /// - [`VirtualFill::Budgeted`](crate::VirtualFill::Budgeted) (default): mounts visible rows
    ///   plus a small guard on the first frame, then progressively fills offscreen overscan over
    ///   follow-up frames.
    /// - [`VirtualFill::Lazy`](crate::VirtualFill::Lazy): mounts visible rows plus a small guard
    ///   on the first frame and stops — scheduling zero idle fill frames. Offscreen overscan
    ///   still tops up within budget on subsequent scroll, input, or animation frames and commits
    ///   whenever scrolling reaches the overscan edge.
    /// - [`VirtualFill::Eager`](crate::VirtualFill::Eager): mounts the full target window
    ///   (viewport plus overscan) in one commit with no follow-up fill frames.
    ///
    /// ```
    /// # use rune::{GrowthSpec, ScrollSpec, VirtualFill, col, text};
    /// # struct App { rows: Vec<String> }
    /// # let s = App { rows: vec!["row-0".into()] };
    /// # let _ =
    /// col().scroll(ScrollSpec { stick_bottom: false }).grow(1.0).child(
    ///     col().key("rows").growth(GrowthSpec::default())
    ///         .virtual_rows(
    ///             s.rows.len(),
    ///             58.0,
    ///             |s: &App, i| s.rows[i].as_str().into(),
    ///             |s: &App, i| text(&s.rows[i]),
    ///         )
    ///         .virtual_fill(VirtualFill::Lazy),
    /// )
    /// # ;
    /// ```
    pub fn virtual_fill(mut self, fill: crate::VirtualFill) -> Self {
        self.cold_mut().virtual_fill = fill;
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
    /// - For heuristic cold-open estimates that must never invalidate measured heights, use
    ///   [`El::virtual_row_estimates`] instead.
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

    /// Supplies a lightweight searchable label per item index `0..count` for a virtual list
    /// inside an [`El::focus_group`] (`menu`, `listbox`, `list`, `tree`, `tablist`), so
    /// type-select jumps to matching unmounted rows and scrolls them into view without eagerly
    /// building every row.
    ///
    /// Return an empty string (`""`) for non-selectable rows such as section headers or dividers
    /// so type-select skips them. When omitted, type-select searches mounted rows' [`El::label`]s
    /// only.
    ///
    /// ```
    /// # use rune::{GrowthSpec, ScrollSpec, col, el};
    /// # struct App { names: Vec<String> }
    /// # let s = App { names: vec!["Apple".into(), "Zebra".into()] };
    /// # let _list: rune::El =
    /// col().scroll(ScrollSpec { stick_bottom: false }).grow(1.0).child(
    ///     col().key("list").role("listbox").focus_group().growth(GrowthSpec::default())
    ///         .virtual_rows(
    ///             s.names.len(),
    ///             24.0,
    ///             |_: &App, i| format!("row-{i}").into(),
    ///             |s: &App, i| el().h(24.0).role("option").label(&s.names[i]).focusable(true),
    ///         )
    ///         .virtual_row_labels(|s: &App, i| s.names[i].as_str().into()),
    /// )
    /// # ;
    /// ```
    pub fn virtual_row_labels<S: 'static>(
        mut self,
        label: impl for<'a> Fn(&'a S, usize) -> Cow<'a, str> + 'static,
    ) -> Self {
        self.cold_mut().virtual_row_labels = Some(RowLabels::new(label));
        self
    }

    /// Marks the given 0-based item indices in a vertical virtual list ([`El::virtual_rows`],
    /// [`El::virtualize`], or [`El::virtual_grid`]) as sticky section headers. On
    /// [`El::virtual_grid`], pair with [`El::virtual_grid_full_rows`] (or use
    /// [`El::virtual_grid_sections`] with [`crate::GridSection::sticky`]) so each header spans
    /// its own full-width row.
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
    pub fn virtual_sticky_headers(self, headers: impl IntoIterator<Item = usize>) -> Self {
        self.virtual_sticky_header_levels(headers.into_iter().map(|i| (i, 0)))
    }

    /// Marks row indices in an [`El::virtual_rows`], [`El::virtualize`], or [`El::virtual_grid`]
    /// list as multi-depth nested sticky section headers (`(row_index, depth)` where `0` is the
    /// outermost level, `1` nests directly beneath `0`, `2` beneath `1`, and so on).
    ///
    /// Active ancestor headers strictly above the mounted window stay mounted out of flow and
    /// stack vertically below one another while scrolling. A header at depth `d` is smoothly
    /// pushed out by the next sticky header with `depth <= d` (or an intervening non-sticky
    /// full-width grid section break): entering a sibling header at depth `d` pushes out active
    /// headers at depth `>= d`, while a parent header at depth `< d` pushes out the entire
    /// child stack. The combined height of all actively stuck headers is reported as leading
    /// occlusion to [`El::on_fully_visible_rows`] and [`El::on_visible_rows_detail`].
    ///
    /// Entries may be passed in any order; duplicate row indices keep the shallowest depth,
    /// out-of-bounds indices are ignored, and an empty iterator clears sticky headers. For
    /// single-level (depth `0`) headers, [`El::virtual_sticky_headers`] is shorthand for
    /// `depth = 0`.
    pub fn virtual_sticky_header_levels(
        mut self,
        headers: impl IntoIterator<Item = (usize, u8)>,
    ) -> Self {
        let mut entries: Vec<(usize, u8)> = headers.into_iter().collect();
        rune_core::sort::small_sort_unstable_by(&mut entries, |a, b| a < b);
        entries.dedup_by_key(|h| h.0);
        self.cold_mut().virtual_sticky_headers = (!entries.is_empty()).then(|| Rc::from(entries));
        self
    }

    /// On a virtual list ([`El::virtualize`] or [`El::virtual_rows`]), called with the index
    /// range `start..end` of rows currently overlapping its scroll viewport: on its first layout,
    /// and whenever that range or the rows change. Any row intersecting `offset .. offset + viewport`
    /// is included (including partially visible edge rows and rows behind stuck sticky headers);
    /// use [`El::on_fully_visible_rows`] or [`El::on_visible_rows_detail`] (optionally paired with
    /// [`El::visible_rows_inset`]) when you need wholly contained rows or occlusion insets.
    ///
    /// Changes from commits, rekeys, wheel scrolls and scroll requests are delivered in the same
    /// frame (bounded against feedback loops); range changes during scroll momentum or glides
    /// arrive on the next animation frame. Return `true` when `f` changed state the view reads (so
    /// the view runs again in that frame), or `false` when it only updated bookkeeping (so
    /// scrolling or rekeying when the view's output does not depend on the range skips an extra
    /// view run and frame).
    #[cfg_attr(debug_assertions, track_caller)]
    pub fn on_visible_rows<S: 'static>(
        mut self,
        f: impl Fn(&mut S, std::ops::Range<usize>) -> bool + 'static,
    ) -> Self {
        self.handlers.on_visible_rows = Some(Rc::new(move |s, r| f(downcast::<S>(s), r)));
        #[cfg(debug_assertions)]
        { self.handlers.sites.visible_rows = Some(std::panic::Location::caller()); }
        self
    }

    /// On a virtual list ([`El::virtualize`], [`El::virtual_rows`], [`El::virtual_cols`], or
    /// [`El::virtual_grid`]), called with the index range `start..end` of rows wholly contained
    /// inside its scroll viewport (within a 1 pt tolerance for fractional scroll offsets),
    /// excluding rows tucked under any active stuck sticky header/footer (such as
    /// [`El::sticky_top`] or [`El::sticky_bottom`]) or explicit [`El::visible_rows_inset`] band.
    ///
    /// Reports `0..0` when no row fits completely inside the inset viewport. Delivery timing and
    /// return-value semantics match [`El::on_visible_rows`]: return `true` when `f` changed state
    /// the view reads, or `false` when it only updated bookkeeping (such as marking rows seen).
    #[cfg_attr(debug_assertions, track_caller)]
    pub fn on_fully_visible_rows<S: 'static>(
        mut self,
        f: impl Fn(&mut S, std::ops::Range<usize>) -> bool + 'static,
    ) -> Self {
        self.handlers.on_fully_visible_rows = Some(Rc::new(move |s, r| f(downcast::<S>(s), r)));
        #[cfg(debug_assertions)]
        { self.handlers.sites.fully_visible_rows = Some(std::panic::Location::caller()); }
        self
    }

    /// On a virtual list ([`El::virtualize`], [`El::virtual_rows`], [`El::virtual_cols`], or
    /// [`El::virtual_grid`]), called with [`VisibleRows`](crate::VisibleRows) containing both the
    /// `overlapping` and `fully_visible` index ranges measured against the scroll viewport after
    /// applying any active stuck sticky header/footer cover and [`El::visible_rows_inset`].
    ///
    /// Delivery timing and return-value semantics match [`El::on_visible_rows`]: fires only when
    /// either range changes; return `true` when `f` changed state the view reads, or `false` for
    /// bookkeeping only.
    #[cfg_attr(debug_assertions, track_caller)]
    pub fn on_visible_rows_detail<S: 'static>(
        mut self,
        f: impl Fn(&mut S, crate::el::VisibleRows) -> bool + 'static,
    ) -> Self {
        self.handlers.on_visible_rows_detail = Some(Rc::new(move |s, r| f(downcast::<S>(s), r)));
        #[cfg(debug_assertions)]
        { self.handlers.sites.visible_rows_detail = Some(std::panic::Location::caller()); }
        self
    }

    /// Sets leading (`start`) and trailing (`end`) viewport occlusion insets in points along a
    /// virtual list's scroll axis for [`El::on_fully_visible_rows`] and
    /// [`El::on_visible_rows_detail`] (top/bottom for vertical lists and grids; left/right for
    /// [`El::virtual_cols`]).
    ///
    /// Both values are measured from the scroll viewport's edges and combine via `max` with any
    /// active stuck sticky header/footer cover (such as [`El::sticky_top`] or
    /// [`El::sticky_bottom`]), so setting this to a floating overlay header or fade-band height
    /// never double-counts a sticky header of the same size. Negative finite values clamp to
    /// `0.0`; non-finite inputs (`NaN`, `±∞`) are ignored.
    pub fn visible_rows_inset(mut self, start: f32, end: f32) -> Self {
        if let Some(pair) = crate::el::virtual_list::clamp_visible_rows_inset(start, end) {
            self.cold_mut().virtual_visible_inset = Some(pair);
        }
        self
    }

    #[doc(hidden)]
    pub fn virtual_initial_quiet_prefix(mut self, count: usize) -> Self {
        let count = u32::try_from(count).unwrap_or(u32::MAX);
        if self.cold.virtual_initial_quiet_prefix != count {
            self.cold_mut().virtual_initial_quiet_prefix = count;
        }
        self
    }
}
