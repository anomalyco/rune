use std::borrow::Cow;
use std::collections::HashMap;
use std::rc::Rc;

use rune::{El, PointerPress, Tx};

use super::{GetFn, GetMutFn, LenFn, RowIdFn, Table, TableBind, TableCore, TableHandlers};
use crate::Kit;
use crate::containers::table::render::{HeaderCellFn, resolve_header_fn};
use crate::containers::table::tree::DEFAULT_TREE_INDENT;
use crate::containers::table::{Cell, ColumnResizeMode, SortDir, TableColumn, TableRole, TableState, TableStyle, ViewportScrollBar, scroll_bar_setters};
use crate::overlays::combobox::builder_setters;

fn pin_get_opt<S, F: for<'a> Fn(&'a S) -> Option<&'a TableState> + 'static>(f: F) -> F {
    f
}

fn pin_get_mut_opt<S, F: for<'a> Fn(&'a mut S) -> Option<&'a mut TableState> + 'static>(f: F) -> F {
    f
}

#[inline(never)]
fn empty_table_core(role: Option<TableRole>) -> TableCore {
    TableCore {
        columns: Vec::new(), header_els: HashMap::default(), zebra: false, stick_bottom: false,
        cursor_outline: true, scroll_wide: false, resize_mode: ColumnResizeMode::Pair, keyboard_resize: false, resize_handle_hit_slop: 0.0, scroll_bar: ViewportScrollBar::None,
        scroll_fade: None, selectable_cells: false, virtual_columns: false, frozen_columns: 0,
        frozen_trailing_columns: 0, virtual_overscan: None, auto_row_height: false,
        tree_column: None, tree_indent: DEFAULT_TREE_INDENT, style: None, name: None,
        role, key: None,
    }
}

#[inline(never)]
fn set_table_key(core: &mut TableCore, key: String) {
    if !key.is_empty() {
        core.key = Some(key);
    }
}

#[inline(never)]
fn finish_table(
    mut core: TableCore,
    resolved: Option<&TableState>,
    count: Option<usize>,
    k: &Kit,
    bind: &dyn TableBind,
    has_nesting: bool,
    header_cell: &dyn Fn(&str) -> Option<El>,
) -> El {
    let fallback;
    let state = match resolved {
        Some(st) => st,
        None => {
            fallback = TableState::new();
            &fallback
        }
    };
    let mut header_els = std::mem::take(&mut core.header_els);
    let mut from_map = resolve_header_fn(&mut header_els, None::<&HeaderCellFn<()>>, &(), k);
    let mut custom = |col_id: &str| from_map(col_id).or_else(|| header_cell(col_id));
    match count {
        Some(n) => core.build(state, n, k, bind, has_nesting, &mut custom),
        None => core.header(state, k, bind, has_nesting, &mut custom),
    }
}

impl<S: 'static> Table<S> {
    #[inline(never)]
    fn empty(
        role: Option<TableRole>,
        get: Option<GetFn<S>>,
        get_mut: Option<GetMutFn<S>>,
        len: LenFn<S>,
        row_id: RowIdFn<S>,
    ) -> Self {
        Table {
            core: empty_table_core(role),
            handlers: TableHandlers {
                get, get_mut, len, row_id,
                cell: None, fit_measure: None, header_cell: None, row: None, rows_version: None, row_version: None, row_heights: None, row_heights_version: None, row_nesting: None,
                on_sort: None, on_select: None, on_open: None, on_toggle: None,
                on_header_secondary_press: None, on_column_fit: None, on_column_fit_with: None,
                on_column_resize_end: None, fit_on_double_click: false, on_reorder: None,
            },
        }
    }

    /// `get` and `get_mut` find the [`TableState`]; `len` counts the rows and `row_id` names
    /// row `i` (in the app's current order) with an id unique among them.
    ///
    /// Each is any closure, so one app can keep several tables over its own state.
    pub fn new(
        get: impl Fn(&S) -> &TableState + 'static,
        get_mut: impl Fn(&mut S) -> &mut TableState + 'static,
        len: impl Fn(&S) -> usize + 'static,
        row_id: impl for<'a> Fn(&'a S, usize) -> Cow<'a, str> + 'static,
    ) -> Self {
        Self::new_opt(
            pin_get_opt(move |s| Some(get(s))),
            pin_get_mut_opt(move |s| Some(get_mut(s))),
            len,
            row_id,
        )
    }

    /// Like [`Self::new`], except `get` and `get_mut` may return `None` when the [`TableState`] is
    /// absent (for example, after a dialog closes or a generation slot is replaced).
    ///
    /// Interactive chrome stays enabled (unlike [`Self::new_static`]). When `get` returns `None`,
    /// builds fall back to a default [`TableState`] with zero rows and skip `len`, `row_id`,
    /// `cell`, `row_version`, `virtual_row_heights`, `row_nesting`, and `header_cell`. When `get_mut` returns `None`,
    /// handlers exit without invoking callbacks, key handlers return `false`, and none call
    /// `Tx::live_only`.
    pub fn new_opt(
        get: impl Fn(&S) -> Option<&TableState> + 'static,
        get_mut: impl Fn(&mut S) -> Option<&mut TableState> + 'static,
        len: impl Fn(&S) -> usize + 'static,
        row_id: impl for<'a> Fn(&'a S, usize) -> Cow<'a, str> + 'static,
    ) -> Self {
        let get: GetFn<S> = Rc::new(get);
        let get_mut: GetMutFn<S> = Rc::new(get_mut);
        Self::empty(None, Some(get), Some(get_mut), Rc::new(len), Rc::new(row_id))
    }

    /// Creates a static, non-interactive table (`role="table"`) without requiring a [`TableState`].
    ///
    /// Defaults to [`TableRole::Table`]: omits root focusability, `active-descendant`, keyboard
    /// row-selection navigation, `aria-selected` on rows, and dead resize splitters. Use
    /// [`Self::key`] to set a distinct root key and [`TableColumn::row_header`] to mark
    /// row-header columns.
    pub fn new_static(
        len: impl Fn(&S) -> usize + 'static,
        row_id: impl for<'a> Fn(&'a S, usize) -> Cow<'a, str> + 'static,
    ) -> Self {
        Self::empty(Some(TableRole::Table), None, None, Rc::new(len), Rc::new(row_id))
    }

    /// Overrides the WAI-ARIA container role (`Table`, `Grid`, or `TreeGrid`).
    ///
    /// Defaults to [`TableRole::Table`] for [`Self::new_static`], [`TableRole::TreeGrid`] when
    /// [`Self::row_nesting`] is set on [`Self::new`], and [`TableRole::Grid`] otherwise.
    pub fn role(mut self, role: TableRole) -> Self {
        self.core.role = Some(role);
        self
    }

    /// Overrides the table root's element key (defaults to [`TableState::key`] or `"table"` for
    /// [`Self::new_static`]). Empty strings are ignored.
    #[inline]
    pub fn key(mut self, key: impl Into<String>) -> Self {
        set_table_key(&mut self.core, key.into());
        self
    }
    scroll_bar_setters!(core.scroll_bar);
    builder_setters! {
        [push] column(c: TableColumn) => core.columns;
        /// What row `i` shows in column `col` (the column's id).
        [rc] cell(f: impl Fn(&S, usize, &str) -> Cell + 'static) => handlers.cell;
        /// Customise each mounted row element after the table has added its striping, selection,
        /// hover, cursor outline, and click/double-click handlers.
        ///
        /// Runs only for rows currently mounted by `virtual_rows`, so large tables keep their
        /// virtualisation cost. Use it to attach per-row handlers such as
        /// [`El::on_secondary_press`] (context menus), [`El::on_drag`], or row decorations without
        /// wrapping every cell in [`Cell::el`] (which would drop [`Cell::text`]'s truncation tooltip).
        /// Attaching `on_press` / `on_double_press` replaces the table's own handler on that row.
        ///
        /// When opening a context menu from `on_secondary_press`, select the clicked row only if it is
        /// not already selected so multi-selections stay intact on already-selected rows:
        ///
        /// ```
        /// # extern crate rune_kit_core as rune_kit;
        /// use std::borrow::Cow;
        /// use rune::PointerPress;
        /// use rune_kit::{Cell, Kit, Table, TableColumn, TableState};
        ///
        /// struct App { rows: Vec<String>, table: TableState, menu: Option<(String, PointerPress)> }
        /// let app = App { rows: vec!["alpha".into()], table: TableState::new(), menu: None };
        /// let k = Kit::neutral(true);
        /// let _el = Table::new(|s: &App| &s.table, |s: &mut App| &mut s.table, |s: &App| s.rows.len(), |s: &App, i| Cow::Borrowed(s.rows[i].as_str()))
        ///     .column(TableColumn::new("name", "Name"))
        ///     .cell(|s: &App, i, _| Cell::text(&s.rows[i]))
        ///     .row(|s: &App, i, row| {
        ///         let id = s.rows[i].clone();
        ///         row.on_secondary_press(move |s: &mut App, p, _| {
        ///             if !s.table.is_selected(&id) { s.table.select(id.clone()); }
        ///             s.menu = Some((id.clone(), p));
        ///         })
        ///     })
        ///     .build(&app, &k);
        /// ```
        [rc] row(f: impl Fn(&S, usize, El) -> El + 'static) => handlers.row;
        /// A sortable column's header was clicked: the table already shows the new sort; reorder
        /// the rows to match.
        [rc] on_sort(f: impl Fn(&mut S, &str, SortDir, &mut Tx) + 'static) => handlers.on_sort;
        /// The cursor moved to row `id`, by click or key.
        [rc] on_select(f: impl Fn(&mut S, &str, &mut Tx) + 'static) => handlers.on_select;
        /// A row was double-clicked, or Return pressed on it.
        [rc] on_open(f: impl Fn(&mut S, &str, &mut Tx) + 'static) => handlers.on_open;
        /// A column header received a secondary press (right-click, macOS control-click, or the
        /// Menu / Shift+F10 key): delivers the column id and window point for a context menu
        /// (for example to toggle column visibility via [`TableState::hide_column`] or fit widths).
        ///
        /// ```
        /// # extern crate rune_kit_core as rune_kit;
        /// use std::borrow::Cow;
        /// use rune::PointerPress;
        /// use rune_kit::{Cell, Kit, Table, TableColumn, TableState};
        ///
        /// struct App { rows: Vec<String>, table: TableState, header_menu: Option<(String, PointerPress)> }
        /// let app = App { rows: vec!["alpha".into()], table: TableState::new(), header_menu: None };
        /// let k = Kit::neutral(true);
        /// let _el = Table::new(|s: &App| &s.table, |s: &mut App| &mut s.table, |s: &App| s.rows.len(), |s: &App, i| Cow::Borrowed(s.rows[i].as_str()))
        ///     .column(TableColumn::new("name", "Name"))
        ///     .cell(|s: &App, i, _| Cell::text(&s.rows[i]))
        ///     .on_header_secondary_press(|s: &mut App, col, press, _| {
        ///         s.header_menu = Some((col.to_owned(), press));
        ///     })
        ///     .build(&app, &k);
        /// ```
        [rc] on_header_secondary_press(f: impl Fn(&mut S, &str, PointerPress, &mut Tx) + 'static) => handlers.on_header_secondary_press;
        /// A resizable column header's right edge was double-clicked: delivers the column id so the
        /// app can fit the column to its content via [`TableState::set_column_width`]. When unset,
        /// double-clicking an interior divider resets both adjacent resizable columns to their
        /// declared widths (and a trailing edge resets its own column).
        ///
        /// ```
        /// # extern crate rune_kit_core as rune_kit;
        /// use std::borrow::Cow;
        /// use rune_kit::{Cell, Kit, Table, TableColumn, TableState};
        ///
        /// struct App { rows: Vec<String>, table: TableState }
        /// let app = App { rows: vec!["alpha".into()], table: TableState::new() };
        /// let k = Kit::neutral(true);
        /// let _el = Table::new(|s: &App| &s.table, |s: &mut App| &mut s.table, |s: &App| s.rows.len(), |s: &App, i| Cow::Borrowed(s.rows[i].as_str()))
        ///     .column(TableColumn::new("name", "Name"))
        ///     .cell(|s: &App, i, _| Cell::text(&s.rows[i]))
        ///     .on_column_fit(|s: &mut App, col, _| s.table.set_column_width(col, 180.0))
        ///     .build(&app, &k);
        /// ```
        [rc] on_column_fit(f: impl Fn(&mut S, &str, &mut Tx) + 'static) => handlers.on_column_fit;
        /// Fill every other row.
        [set] zebra(on: bool) => core.zebra;
        /// Keep the bottom of the table in view as rows are appended while scrolled to the end
        /// (`ScrollSpec { stick_bottom: on }`, off by default). Scrolling up detaches and preserves
        /// the scroll position until the user returns to the bottom.
        ///
        /// ```
        /// # extern crate rune_kit_core as rune_kit;
        /// use std::borrow::Cow;
        /// use rune_kit::{Cell, Kit, Table, TableColumn, TableState};
        ///
        /// struct App { logs: Vec<String>, table: TableState }
        /// let app = App { logs: vec!["ready".into()], table: TableState::new() };
        /// let k = Kit::neutral(true);
        /// let _el = Table::new(|s: &App| &s.table, |s: &mut App| &mut s.table, |s: &App| s.logs.len(), |s: &App, i| Cow::Borrowed(s.logs[i].as_str()))
        ///     .column(TableColumn::new("msg", "Message"))
        ///     .cell(|s: &App, i, _| Cell::text(&s.logs[i]))
        ///     .stick_bottom(true)
        ///     .build(&app, &k);
        /// ```
        [set] stick_bottom(on: bool) => core.stick_bottom;
        /// Draw the 1 pt inset focus outline around the cursor row in multi-select mode (on by
        /// default). Pass `false` when rows draw their own selection or cursor mark; keyboard
        /// navigation and accessibility (`active_descendant`) are unchanged.
        ///
        /// ```
        /// # extern crate rune_kit_core as rune_kit;
        /// use std::borrow::Cow;
        /// use rune_kit::{Cell, Kit, Table, TableColumn, TableState};
        ///
        /// struct App { rows: Vec<String>, table: TableState }
        /// let app = App { rows: vec!["a".into()], table: TableState::new().multi_select(true) };
        /// let k = Kit::neutral(true);
        /// let _el = Table::new(|s: &App| &s.table, |s: &mut App| &mut s.table, |s: &App| s.rows.len(), |s: &App, i| Cow::Borrowed(s.rows[i].as_str()))
        ///     .column(TableColumn::new("name", "Name"))
        ///     .cell(|s: &App, i, _| Cell::text(&s.rows[i]))
        ///     .cursor_outline(false)
        ///     .build(&app, &k);
        /// ```
        [set] cursor_outline(on: bool) => core.cursor_outline;
        /// Scroll the header and rows sideways together when the visible columns' minimum or resized
        /// widths exceed the viewport width (off by default, matching `Markdown::scroll_wide`).
        ///
        /// When the columns fit inside the viewport, flex columns still expand to fill the available
        /// width. While scrolling vertically, the header stays sticky at the top with an opaque
        /// `k.c.bg_base` fill.
        ///
        /// ```
        /// # extern crate rune_kit_core as rune_kit;
        /// use std::borrow::Cow;
        /// use rune_kit::{Cell, Kit, Table, TableColumn, TableState};
        ///
        /// struct App { rows: Vec<String>, table: TableState }
        /// let app = App { rows: vec!["r0".into()], table: TableState::new() };
        /// let k = Kit::neutral(true);
        /// let _el = Table::new(|s: &App| &s.table, |s: &mut App| &mut s.table, |s: &App| s.rows.len(), |s: &App, i| Cow::Borrowed(s.rows[i].as_str()))
        ///     .column(TableColumn::new("c0", "Column 0").flex(1.0).min(120.0))
        ///     .column(TableColumn::new("c1", "Column 1").flex(1.0).min(120.0))
        ///     .cell(|s: &App, i, col| Cell::text(format!("{}:{col}", s.rows[i])))
        ///     .scroll_wide(true)
        ///     .build(&app, &k);
        /// ```
        [set] scroll_wide(on: bool) => core.scroll_wide;
        /// Controls how dragging a resizable header divider distributes width changes (defaults to
        /// [`ColumnResizeMode::Pair`], even when [`Self::scroll_wide`] is enabled).
        ///
        /// Set [`ColumnResizeMode::Single`] for horizontally scrolling tables where dragging a
        /// divider should widen or narrow only its own column and shift subsequent columns rather
        /// than trading width with the right neighbour.
        [set] resize_mode(mode: ColumnResizeMode) => core.resize_mode;
        /// Makes resizable column header dividers keyboard Tab stops with a visible focus ring
        /// (default `false`, matching `SplitPane::tab_stop` and `SplitView::grip_tab_stop`;
        /// assistive technology can still inspect and step column widths via range actions).
        ///
        /// While a divider is focused, `Left`/`Right` resize by 16 points (`Shift` + arrow by 64
        /// points), mirroring under RTL; `Home`/`End` jump to the clamped minimum and finite
        /// maximum width; `Enter`/`Space` fit to content or reset (matching double-click); and
        /// `Escape` restores the widths from when the divider gained focus. Committed keyboard
        /// changes invoke [`Self::on_column_resize_end`] once on key release or blur.
        [set] keyboard_resize(on: bool) => core.keyboard_resize;
        /// Optional extra pointer hit-area outset (in points) added to each column resize divider
        /// via [`El::hit_slop`](rune::El::hit_slop) without changing layout or visuals (default `0.0`).
        [set] resize_handle_hit_slop(points: f32) => core.resize_handle_hit_slop;
        /// Fades the table's internal scroll viewport edges where content is hidden under them,
        /// forwarding `fade` to [`El::scroll_fade`](rune::El::scroll_fade) before any scroll bars
        /// wrap it (off by default).
        ///
        /// Under [`Self::scroll_wide`]`(true)`, non-end-only fades automatically apply
        /// [`ScrollFade::below_sticky`](rune::ScrollFade::below_sticky) so the top fade starts
        /// beneath the sticky header row while [`ScrollFade::end_only`](rune::ScrollFade::end_only)
        /// keeps the top and leading edges hard. Under `scroll_wide(false)`, `fade` is forwarded
        /// unchanged so top-edge [`ScrollFade::blur`](rune::ScrollFade::blur) remains available.
        ///
        /// ```
        /// # extern crate rune_kit_core as rune_kit;
        /// use std::borrow::Cow;
        /// use rune::ScrollFade;
        /// use rune_kit::{Cell, Kit, Table, TableColumn, TableState};
        ///
        /// struct App { rows: Vec<String>, table: TableState }
        /// let app = App { rows: vec!["r0".into()], table: TableState::new() };
        /// let k = Kit::neutral(true);
        /// let _el = Table::new(|s: &App| &s.table, |s: &mut App| &mut s.table, |s: &App| s.rows.len(), |s: &App, i| Cow::Borrowed(s.rows[i].as_str()))
        ///     .column(TableColumn::new("name", "Name"))
        ///     .cell(|s: &App, i, _| Cell::text(&s.rows[i]))
        ///     .scroll_fade(ScrollFade::strength(24.0))
        ///     .build(&app, &k);
        /// ```
        [some] scroll_fade(fade: rune::ScrollFade) => core.scroll_fade;
        /// Makes [`Cell::text`] cells selectable inside one [`El::selection_group`] (off by default):
        /// dragging selects part of a cell or across cells and `Cmd/Ctrl+C` copies it, while plain
        /// clicks still select rows.
        [set] selectable_cells(on: bool) => core.selectable_cells;
        /// Window non-frozen columns horizontally inside [`Self::scroll_wide`]`(true)` so wide tables
        /// build only frozen columns plus the columns near the horizontal viewport (default `false`).
        ///
        /// Leading and trailing fixed-width spacers keep total scrollable width and every column's
        /// x-position exact. Columns actively being resized, reordered, or holding keyboard focus
        /// (including caret browsing) stay mounted while scrolled out of view. Reports ARIA grid
        /// counts and 1-based row/column indices on the table, rows, headers, and cells.
        ///
        /// ```
        /// # extern crate rune_kit_core as rune_kit;
        /// use std::borrow::Cow;
        /// use rune_kit::{Cell, Kit, Table, TableColumn, TableState};
        ///
        /// struct App { rows: Vec<String>, table: TableState }
        /// let app = App { rows: vec!["r0".into()], table: TableState::new() };
        /// let k = Kit::neutral(true);
        /// let mut t = Table::new(|s: &App| &s.table, |s: &mut App| &mut s.table, |s: &App| s.rows.len(), |s: &App, i| Cow::Borrowed(s.rows[i].as_str()))
        ///     .scroll_wide(true)
        ///     .virtual_columns(true);
        /// for c in 0..20 {
        ///     t = t.column(TableColumn::new(format!("c{c}"), format!("Col {c}")).width(100.0));
        /// }
        /// let _el = t.cell(|s: &App, i, col| Cell::text(format!("{}:{col}", s.rows[i]))).build(&app, &k);
        /// ```
        [set] virtual_columns(on: bool) => core.virtual_columns;
        /// Keep the first `count` visible columns pinned to the left edge with [`El::sticky_left`]
        /// while scrolling sideways inside [`Self::scroll_wide`]`(true)` (default `0`).
        ///
        /// Frozen header cells compose with the sticky top header so the top-left corner stays fixed
        /// in both directions, and frozen cells paint an opaque fill over scrolled columns. Clamped
        /// to the number of visible columns; has no effect when `scroll_wide` is `false`.
        ///
        /// ```
        /// # extern crate rune_kit_core as rune_kit;
        /// use std::borrow::Cow;
        /// use rune_kit::{Cell, Kit, Table, TableColumn, TableState};
        ///
        /// struct App { rows: Vec<String>, table: TableState }
        /// let app = App { rows: vec!["r0".into()], table: TableState::new() };
        /// let k = Kit::neutral(true);
        /// let _el = Table::new(|s: &App| &s.table, |s: &mut App| &mut s.table, |s: &App| s.rows.len(), |s: &App, i| Cow::Borrowed(s.rows[i].as_str()))
        ///     .scroll_wide(true)
        ///     .frozen_columns(1)
        ///     .column(TableColumn::new("id", "ID").width(80.0))
        ///     .column(TableColumn::new("val", "Value").width(200.0))
        ///     .cell(|s: &App, i, col| Cell::text(format!("{}:{col}", s.rows[i])))
        ///     .build(&app, &k);
        /// ```
        [set] frozen_columns(count: usize) => core.frozen_columns;
        /// Keep the last `count` visible columns pinned to the trailing edge with
        /// [`El::sticky_right`] while scrolling sideways inside [`Self::scroll_wide`]`(true)`
        /// (default `0`).
        ///
        /// Frozen trailing header cells compose with the sticky top header so the top-trailing
        /// corner stays fixed in both directions, paint an opaque fill over scrolled columns, and
        /// mirror to the physical left edge under [`Direction::Rtl`](rune::Direction::Rtl).
        /// Clamped to the remaining visible columns after [`Self::frozen_columns`]; has no effect
        /// when `scroll_wide` is `false`.
        ///
        /// ```
        /// # extern crate rune_kit_core as rune_kit;
        /// use std::borrow::Cow;
        /// use rune_kit::{Cell, Kit, Table, TableColumn, TableState};
        ///
        /// struct App { rows: Vec<String>, table: TableState }
        /// let app = App { rows: vec!["r0".into()], table: TableState::new() };
        /// let k = Kit::neutral(true);
        /// let _el = Table::new(|s: &App| &s.table, |s: &mut App| &mut s.table, |s: &App| s.rows.len(), |s: &App, i| Cow::Borrowed(s.rows[i].as_str()))
        ///     .scroll_wide(true)
        ///     .frozen_trailing_columns(1)
        ///     .column(TableColumn::new("val", "Value").width(200.0))
        ///     .column(TableColumn::new("actions", "Actions").width(80.0))
        ///     .cell(|s: &App, i, col| Cell::text(format!("{}:{col}", s.rows[i])))
        ///     .build(&app, &k);
        /// ```
        [set] frozen_trailing_columns(count: usize) => core.frozen_trailing_columns;
        [some] style(s: TableStyle) => core.style;
        /// The table's accessibility label.
        [some_into] name(n: impl Into<String>) => core.name;
        /// Dragging a header sideways moves its column: the table has already moved it in
        /// [`TableState::column_order`] when `f` hears the column's place before the move and after
        /// it, both among the visible columns. A press that doesn't move still sorts.
        ///
        /// ```
        /// # extern crate rune_kit_core as rune_kit;
        /// use std::borrow::Cow;
        /// use rune_kit::{Cell, Kit, Table, TableColumn, TableState};
        ///
        /// struct App { rows: Vec<String>, table: TableState, saved_order: Vec<String> }
        /// let app = App { rows: vec!["alpha".into()], table: TableState::new(), saved_order: Vec::new() };
        /// let k = Kit::neutral(true);
        /// let _el = Table::new(|s: &App| &s.table, |s: &mut App| &mut s.table, |s: &App| s.rows.len(), |s: &App, i| Cow::Borrowed(s.rows[i].as_str()))
        ///     .column(TableColumn::new("name", "Name"))
        ///     .column(TableColumn::new("kind", "Kind"))
        ///     .cell(|s: &App, i, _| Cell::text(&s.rows[i]))
        ///     .on_reorder(|s: &mut App, _from, _to, _| s.saved_order = s.table.column_order().to_vec())
        ///     .build(&app, &k);
        /// ```
        [rc] on_reorder(f: impl Fn(&mut S, usize, usize, &mut Tx) + 'static) => handlers.on_reorder;
    }
    /// Forwards [`El::virtual_overscan`] to the table's internal `virtual_rows` list, setting
    /// how many viewports of rows stay mounted on each side (`overscan`, default `2.0`) and how
    /// close the viewport may come to the mounted edge before a commit moves the window (`edge`,
    /// default `1.75`).
    ///
    /// Smaller values mount fewer offscreen rows and reduce per-frame scroll work at the cost of
    /// more frequent window-move commits while scrolling; larger values commit less often while
    /// keeping more offscreen nodes mounted. Clamping, non-finite handling, and disabling the
    /// default 32-row `stick_bottom` pinned floor follow [`El::virtual_overscan`].
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use std::borrow::Cow;
    /// use rune_kit::{Cell, Kit, Table, TableColumn, TableState};
    ///
    /// struct App { rows: Vec<String>, table: TableState }
    /// let app = App { rows: vec!["r0".into()], table: TableState::new() };
    /// let k = Kit::neutral(true);
    /// let _el = Table::new(|s: &App| &s.table, |s: &mut App| &mut s.table, |s: &App| s.rows.len(), |s: &App, i| Cow::Borrowed(s.rows[i].as_str()))
    ///     .column(TableColumn::new("name", "Name"))
    ///     .cell(|s: &App, i, _| Cell::text(&s.rows[i]))
    ///     .virtual_overscan(0.5, 0.25)
    ///     .build(&app, &k);
    /// ```
    pub fn virtual_overscan(mut self, overscan: f32, edge: f32) -> Self {
        if overscan.is_finite() && edge.is_finite() {
            self.core.virtual_overscan = Some((overscan, edge));
        }
        self
    }

    /// The columns the table shows, in order, without hidden ones
    /// ([`TableState::visible_columns`] over the declared columns). Rows an app draws itself
    /// under [`Self::header`] size each cell with [`TableColumn::size_el`] and
    /// [`TableState::column_width`], so they line up with the header's columns.
    pub fn visible_columns(&self, s: &S) -> Vec<TableColumn> {
        match self.handlers.get.as_ref().and_then(|g| g(s)) {
            Some(state) => state.visible_columns(&self.core.columns),
            None => {
                let mut cols = self.core.columns.clone();
                for c in &mut cols {
                    c.layout_flex = None;
                }
                cols
            }
        }
    }

    /// Only the header row, with its sorting, resizing, reordering and header hooks, to put over
    /// rows the app draws itself (its own selection, presses and drags). Lay the rows' cells out
    /// from [`Self::visible_columns`] in a full-width row so they line up with the header; a
    /// flex column's resolved width is [`TableState::laid_out_width`].
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use std::borrow::Cow;
    /// use rune::{col, row, text};
    /// use rune_kit::{Kit, Table, TableColumn, TableState};
    ///
    /// struct App { rows: Vec<String>, table: TableState }
    /// let app = App { rows: vec!["alpha".into()], table: TableState::new() };
    /// let k = Kit::neutral(true);
    /// let table = || {
    ///     Table::new(|s: &App| &s.table, |s: &mut App| &mut s.table, |s: &App| s.rows.len(), |s: &App, i| Cow::Borrowed(s.rows[i].as_str()))
    ///         .column(TableColumn::new("name", "Name").flex(1.0))
    ///         .column(TableColumn::new("size", "Size").width(80.0))
    /// };
    /// let columns = table().visible_columns(&app);
    /// let mut list = col().child(table().header(&app, &k));
    /// for name in &app.rows {
    ///     let mut r = row().w_full();
    ///     for c in &columns {
    ///         r = r.child(c.size_el(row().child(text(name.clone())), app.table.column_width(c.id())));
    ///     }
    ///     list = list.child(r);
    /// }
    /// ```
    #[inline]
    pub fn header(self, s: &S, k: &Kit) -> El {
        self.finish(s, k, false)
    }

    /// The table, filling the height its parent gives it.
    #[inline]
    pub fn build(self, s: &S, k: &Kit) -> El {
        self.finish(s, k, true)
    }

    fn finish(self, s: &S, k: &Kit, with_rows: bool) -> El {
        let resolved = self.handlers.get.as_ref().and_then(|g| g(s));
        let missing = self.handlers.get.is_some() && resolved.is_none();
        let count = with_rows.then(|| if missing { 0 } else { (self.handlers.len)(s) });
        let header_cell = self.handlers.header_cell.as_ref().filter(|_| !missing);
        let lookup = |col_id: &str| header_cell.and_then(|f| f(s, col_id, k));
        finish_table(self.core, resolved, count, k, &self.handlers, self.handlers.row_nesting.is_some(), &lookup)
    }
}
