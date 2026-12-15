//! Type-erased, zero-chrome virtualized [`Table`] builder wrapping [`TableState`],
//! [`rune::El::virtual_rows_erased`], and WAI-ARIA `table` / `grid` / `treegrid` helpers.

use std::borrow::Cow;
use std::cell::RefCell;
use std::ops::RangeInclusive;
use std::rc::Rc;

use rune::{
    BoolHandler, DragHandler, El, GrowthSpec, KeyHandler, PointerHandler, ScrollSpec, StateAccess,
    StateRef, Tx, TxHandler, col, el, row,
};

use crate::{Lens, StrHandler, pin_lens};

use super::state::{TableColumnSpec, TableState};
use super::{
    CellCoord, CellSelection, SortDir, TableRole, TableRowNesting, aria_cell_selected,
    aria_column_header, aria_resize_handle, aria_row, aria_table,
};

/// Type-erased read-only projection from [`StateRef`] to `&TableState`.
pub type TableStateRef = Rc<dyn for<'a> Fn(StateRef<'a>) -> &'a TableState>;
/// Type-erased row ID provider `(state_ref, row_index) -> Cow<'_, str>`.
pub type TableRowIdFn = Rc<dyn for<'a> Fn(StateRef<'a>, usize) -> Cow<'a, str>>;
/// Type-erased sort change callback `(state, column_id, next_sort, tx)`.
pub type TableSortHandler = Rc<dyn Fn(StateAccess<'_>, &str, Option<SortDir>, &mut Tx)>;
/// Type-erased header cell renderer.
pub type TableHeaderRender = Rc<dyn Fn(TableHeaderRenderState<'_>) -> El>;
/// Type-erased virtualized body row renderer.
pub type TableRowRender = Rc<dyn Fn(StateRef<'_>, TableRowRenderState<'_>) -> El>;
/// Type-erased optional treegrid row nesting provider.
pub type TableRowNestingFn = Rc<dyn Fn(StateRef<'_>, usize) -> Option<TableRowNesting>>;
/// Type-erased cell selection callback `(state, coord, tx)`.
pub type TableCellSelectHandler = Rc<dyn Fn(StateAccess<'_>, CellCoord, &mut Tx)>;

/// Canonical virtual-row element key (`"{table_key}-row-{row_id}"`) used by [`Table`].
pub fn table_row_key(table_key: &str, row_id: &str) -> String {
    [table_key, "-row-", row_id].concat()
}

/// Canonical grid-cell element key (`"{table_key}-cell-{row}-{col}"`) used by [`Table`] for
/// `aria-activedescendant` and horizontal reveal.
pub fn table_cell_key(table_key: &str, coord: CellCoord) -> String {
    format!("{table_key}-cell-{}-{}", coord.row, coord.col)
}

struct CellBindCtx {
    table_key: String,
    focus_key: String,
    role: TableRole,
    state_mut: Option<Lens<TableState>>,
    on_cell_select: Option<TableCellSelectHandler>,
}

struct ActiveRowCtx {
    cells: CellSelection,
    bind: Rc<CellBindCtx>,
}

thread_local! {
    static ACTIVE_ROW_CTX: RefCell<Vec<ActiveRowCtx>> = const { RefCell::new(Vec::new()) };
}

struct RowCtxGuard;

impl RowCtxGuard {
    fn push(cells: CellSelection, bind: Rc<CellBindCtx>) -> Self {
        ACTIVE_ROW_CTX.with(|stack| stack.borrow_mut().push(ActiveRowCtx { cells, bind }));
        Self
    }
}

impl Drop for RowCtxGuard {
    fn drop(&mut self) {
        ACTIVE_ROW_CTX.with(|stack| {
            stack.borrow_mut().pop();
        });
    }
}

/// Snapshot passed to [`Table::render_header`] for each visible column.
#[derive(Clone, Copy, Debug)]
pub struct TableHeaderRenderState<'a> {
    /// Column specification.
    pub column: &'a TableColumnSpec,
    /// 0-based visible column position.
    pub visible_index: usize,
    /// 1-based ARIA `aria-colindex`.
    pub col_index: usize,
    /// Active sort direction on this column, if any.
    pub sort: Option<SortDir>,
    /// Effective width override or default width in points, if known.
    pub width: Option<f32>,
}

/// Snapshot passed to [`Table::render_row`] / [`Table::render_row_erased`] for each visible row.
#[derive(Clone, Copy, Debug)]
pub struct TableRowRenderState<'a> {
    /// 0-based body row index.
    pub index: usize,
    /// 1-based ARIA `aria-rowindex` (offset by `+ 2` when a header row is present, `+ 1` otherwise).
    pub row_index: usize,
    /// Stable row identifier.
    pub id: &'a str,
    /// Whether the row is selected in [`TableState`].
    pub selected: bool,
    /// Whether the row is currently focused.
    pub focused: bool,
    /// Optional treegrid nesting metadata.
    pub nesting: Option<TableRowNesting>,
}

impl TableRowRenderState<'_> {
    /// Snapshot of the table's current 2D [`CellSelection`] during [`Table::render_row`]
    /// (empty [`CellSelection::default`] when constructed outside [`Table::build`]).
    pub fn cells(&self) -> CellSelection {
        ACTIVE_ROW_CTX.with(|stack| {
            stack.borrow().last().map_or_else(CellSelection::default, |ctx| ctx.cells)
        })
    }

    /// 0-based active column index when this row contains the active grid cell.
    pub fn active_col(&self) -> Option<usize> {
        self.cells().active_col_for_row(self.index)
    }

    /// Inclusive `(start_col, end_col)` 0-based column bounds selected on this row by the active
    /// [`CellSelection`] rectangle, if this row intersects that range.
    pub fn selected_cols(&self) -> Option<(usize, usize)> {
        self.cells().selected_cols_for_row(self.index)
    }

    /// Inclusive 0-based column range selected on this row by the active [`CellSelection`]
    /// rectangle, if this row intersects that range.
    pub fn selected_col_range(&self) -> Option<RangeInclusive<usize>> {
        self.selected_cols().map(|(lo, hi)| lo..=hi)
    }

    /// Returns `true` when `(self.index, col)` is the active grid cell.
    pub fn is_cell_active(&self, col: usize) -> bool {
        self.active_col() == Some(col)
    }

    /// Returns `true` when `(self.index, col)` lies inside the active [`CellSelection`]
    /// rectangle.
    pub fn is_cell_selected(&self, col: usize) -> bool {
        self.selected_cols().is_some_and(|(lo, hi)| (lo..=hi).contains(&col))
    }

    /// Canonical element key (`"{table_key}-cell-{row}-{col}"`) for cell `(self.index, col)`,
    /// matching [`Table`]'s `aria-activedescendant` and horizontal reveal target.
    pub fn cell_key(&self, col: usize) -> String {
        let coord = CellCoord::new(self.index, col);
        ACTIVE_ROW_CTX.with(|stack| {
            let stack = stack.borrow();
            let table_key = stack.last().map_or("", |c| c.bind.table_key.as_str());
            table_cell_key(table_key, coord)
        })
    }

    /// Decorates `el` as an interactive grid cell (or static table cell) at 0-based visible
    /// column `col`: assigns the canonical [`table_cell_key`] on interactive grids — overriding
    /// any prior key on `el` so `aria-activedescendant` and horizontal reveal always target this
    /// cell (place custom keys on a child element inside the cell if needed; static
    /// [`TableRole::Table`] preserves a pre-set key) — applies `role="gridcell"` / `"cell"`,
    /// 1-based `aria-colindex`, and `aria-selected`, and wires pointer press, `Shift`-click
    /// range extension, and drag-over rectangular selection against [`TableState`].
    pub fn cell(&self, el: El, col: usize) -> El {
        self.cell_with_span(el, col, None)
    }

    /// Like [`Self::cell`], also emitting `aria-colspan` when `col_span` is `Some`.
    pub fn cell_with_span(&self, el: El, col: usize, col_span: Option<usize>) -> El {
        let coord = CellCoord::new(self.index, col);
        let bind =
            ACTIVE_ROW_CTX.with(|stack| stack.borrow().last().map(|ctx| Rc::clone(&ctx.bind)));
        let interactive = bind.as_deref().is_none_or(|c| c.role != TableRole::Table);
        let selected = interactive.then(|| self.is_cell_selected(col));
        let mut cell = el;
        if let Some(ctx) = bind.as_deref()
            && (interactive || cell.key_ref().is_none())
        {
            cell = cell.key(table_cell_key(&ctx.table_key, coord));
        }
        cell = aria_cell_selected(cell, interactive, Some(col + 1), col_span, selected);
        let Some(ctx) = bind.as_deref().filter(|c| c.role != TableRole::Table) else {
            return cell;
        };
        if ctx.state_mut.is_none() && ctx.on_cell_select.is_none() {
            return cell;
        }
        let state_mut_press = ctx.state_mut.clone();
        let on_cell_select = ctx.on_cell_select.clone();
        let focus_key = ctx.focus_key.clone();
        cell = cell
            .press_on_down()
            .focusable(false)
            .chain_on_press(TxHandler::from_erased(move |mut sa, tx| {
                if let Some(lens) = &state_mut_press {
                    lens(sa.reborrow()).press_cell(coord, tx.mods());
                }
                tx.focus(focus_key.clone(), false);
                if let Some(cb) = &on_cell_select {
                    cb(sa, coord, tx);
                }
            }));
        if let Some(state_mut_drag) = ctx.state_mut.clone() {
            let state_mut_end = state_mut_drag.clone();
            let on_cell_drag = ctx.on_cell_select.clone();
            cell = cell
                .chain_on_pressing_change_handler(BoolHandler::from_erased(
                    move |sa, pressing, tx| {
                        if !pressing {
                            let st = state_mut_end(sa);
                            if st.is_cell_dragging() {
                                st.end_cell_drag();
                            }
                        }
                        tx.live_only();
                    },
                ))
                .chain_on_pointer_move_local_handler(PointerHandler::from_erased(
                    move |mut sa, ev, tx| {
                        if !ev.pressing || ev.touch() {
                            tx.live_only();
                            return;
                        }
                        let changed = state_mut_drag(sa.reborrow()).drag_over_cell(coord);
                        if changed {
                            if let Some(cb) = &on_cell_drag {
                                cb(sa, coord, tx);
                            }
                        } else {
                            tx.live_only();
                        }
                    },
                ));
        }
        cell
    }
}

/// Zero-chrome, type-erased virtualized headless table/grid/treegrid builder.
pub struct Table {
    key: String,
    label: Option<String>,
    role: TableRole,
    columns: Vec<TableColumnSpec>,
    row_count: usize,
    estimated_row_height: f32,
    growth: GrowthSpec,
    page_rows: usize,
    multi_select: bool,
    cycle_sort: bool,
    show_header: bool,
    version: u64,
    container: Option<El>,
    header_row: Option<El>,
    state_ref: Option<TableStateRef>,
    state_mut: Option<Lens<TableState>>,
    row_id: Option<TableRowIdFn>,
    row_nesting: Option<TableRowNestingFn>,
    render_header: Option<TableHeaderRender>,
    render_row: Option<TableRowRender>,
    on_sort: Option<TableSortHandler>,
    on_row_select: Option<StrHandler>,
    on_cell_select: Option<TableCellSelectHandler>,
}

impl Table {
    /// Creates a headless interactive `grid` builder keyed `key`.
    #[inline]
    pub fn new(key: impl Into<String>) -> Self {
        Self::new_inner(key.into())
    }

    fn new_inner(key: String) -> Self {
        Self {
            key,
            label: None,
            role: TableRole::Grid,
            columns: Vec::new(),
            row_count: 0,
            estimated_row_height: 28.0,
            growth: GrowthSpec::default(),
            page_rows: 10,
            multi_select: false,
            cycle_sort: false,
            show_header: true,
            version: 0,
            container: None,
            header_row: None,
            state_ref: None,
            state_mut: None,
            row_id: None,
            row_nesting: None,
            render_header: None,
            render_row: None,
            on_sort: None,
            on_row_select: None,
            on_cell_select: None,
        }
    }

    /// Sets the accessible label (`aria-label`) on the container.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Sets the ARIA container role (`Table`, `Grid`, or `TreeGrid`).
    pub fn role(mut self, role: TableRole) -> Self {
        self.role = role;
        self
    }

    /// Appends one column specification.
    pub fn column(mut self, col: TableColumnSpec) -> Self {
        self.columns.push(col);
        self
    }

    /// Appends multiple column specifications.
    pub fn columns(mut self, cols: impl IntoIterator<Item = TableColumnSpec>) -> Self {
        self.columns.extend(cols);
        self
    }

    /// Sets the total body row count fed to [`El::virtual_rows_erased`] and `aria-rowcount`.
    pub fn row_count(mut self, count: usize) -> Self {
        self.row_count = count;
        self
    }

    /// Sets the estimated row height in points for virtualization.
    pub fn estimated_row_height(mut self, height: f32) -> Self {
        self.estimated_row_height = if height.is_finite() { height.max(1.0) } else { 28.0 };
        self
    }

    /// Sets the [`GrowthSpec`] attached to the virtualized `{key}-rows` column
    /// (`GrowthSpec::default()` by default).
    pub fn growth(mut self, spec: GrowthSpec) -> Self {
        self.growth = spec;
        self
    }

    #[cfg(test)]
    pub(super) fn growth_spec(&self) -> GrowthSpec {
        self.growth
    }

    /// Sets the `PageUp` / `PageDown` row step for keyboard cell navigation (`10` by default).
    pub fn page_rows(mut self, rows: usize) -> Self {
        self.page_rows = rows.max(1);
        self
    }

    /// Enables multi-row `Cmd`-toggle and `Shift`-range selection.
    pub fn multi_select(mut self, multi: bool) -> Self {
        self.multi_select = multi;
        self
    }

    /// Cycles header clicks through `None -> Asc -> Desc -> None` instead of `Asc <-> Desc`.
    pub fn cycle_sort(mut self, cycle: bool) -> Self {
        self.cycle_sort = cycle;
        self
    }

    /// Shows or hides the header row (`true` by default).
    pub fn show_header(mut self, show: bool) -> Self {
        self.show_header = show;
        self
    }

    /// Sets the row-content version forwarded to [`El::virtual_rows_version`].
    pub fn version(mut self, version: u64) -> Self {
        self.version = version;
        self
    }

    /// Supplies a custom root container element (sized/styled by the caller).
    pub fn container(mut self, container: El) -> Self {
        self.container = Some(container);
        self
    }

    /// Supplies a custom header row container element.
    pub fn header_row(mut self, header: El) -> Self {
        self.header_row = Some(header);
        self
    }

    /// Binds typed read/write projections to the app-owned [`TableState`].
    pub fn state<S: 'static>(
        self,
        get: impl Fn(&S) -> &TableState + 'static,
        get_mut: impl Fn(&mut S) -> &mut TableState + 'static,
    ) -> Self {
        let r: TableStateRef = Rc::new(move |s: StateRef<'_>| get(s.downcast::<S>()));
        let w: Lens<TableState> =
            Rc::new(pin_lens(move |s: StateAccess<'_>| get_mut(s.downcast::<S>())));
        self.state_lens(r, w)
    }

    /// Type-erased counterpart to [`Self::state`].
    pub fn state_lens(mut self, get: TableStateRef, get_mut: Lens<TableState>) -> Self {
        self.state_ref = Some(get);
        self.state_mut = Some(get_mut);
        self
    }

    /// Provides a stable row ID for each row index `0..row_count`.
    pub fn row_id<S: 'static>(
        self,
        f: impl for<'a> Fn(&'a S, usize) -> Cow<'a, str> + 'static,
    ) -> Self {
        self.row_id_erased(Rc::new(move |s, i| f(s.downcast::<S>(), i)))
    }

    /// Type-erased counterpart to [`Self::row_id`].
    pub fn row_id_erased(mut self, f: TableRowIdFn) -> Self {
        self.row_id = Some(f);
        self
    }

    /// Provides optional treegrid row nesting metadata per row.
    pub fn row_nesting_erased(mut self, f: TableRowNestingFn) -> Self {
        self.row_nesting = Some(f);
        self
    }

    /// Supplies a header cell visual renderer receiving [`TableHeaderRenderState`].
    pub fn render_header(
        mut self,
        f: impl Fn(TableHeaderRenderState<'_>) -> El + 'static,
    ) -> Self {
        self.render_header = Some(Rc::new(f));
        self
    }

    /// Supplies a typed body row visual renderer receiving `(&S, TableRowRenderState<'_>)`.
    pub fn render_row<S: 'static>(
        self,
        f: impl Fn(&S, TableRowRenderState<'_>) -> El + 'static,
    ) -> Self {
        self.render_row_erased(Rc::new(move |s, r| f(s.downcast::<S>(), r)))
    }

    /// Type-erased counterpart to [`Self::render_row`].
    pub fn render_row_erased(mut self, render: TableRowRender) -> Self {
        self.render_row = Some(render);
        self
    }

    /// Registers a typed sort callback invoked after a sortable column header is pressed.
    pub fn on_sort<S: 'static>(
        self,
        f: impl Fn(&mut S, &str, Option<SortDir>, &mut Tx) + 'static,
    ) -> Self {
        self.on_sort_handler(Rc::new(move |s, col_id, dir, tx| {
            f(s.downcast::<S>(), col_id, dir, tx)
        }))
    }

    /// Type-erased counterpart to [`Self::on_sort`].
    pub fn on_sort_handler(mut self, handler: TableSortHandler) -> Self {
        self.on_sort = Some(handler);
        self
    }

    /// Registers a typed callback invoked when a body row is clicked.
    pub fn on_row_select<S: 'static>(self, f: impl Fn(&mut S, &str, &mut Tx) + 'static) -> Self {
        self.on_row_select_handler(Rc::new(move |s, id, tx| f(s.downcast::<S>(), id, tx)))
    }

    /// Type-erased counterpart to [`Self::on_row_select`].
    pub fn on_row_select_handler(mut self, handler: StrHandler) -> Self {
        self.on_row_select = Some(handler);
        self
    }

    /// Registers a typed callback invoked when a grid cell is pressed or drag-extended.
    pub fn on_cell_select<S: 'static>(
        self,
        f: impl Fn(&mut S, CellCoord, &mut Tx) + 'static,
    ) -> Self {
        self.on_cell_select_handler(Rc::new(move |s, coord, tx| {
            f(s.downcast::<S>(), coord, tx)
        }))
    }

    /// Type-erased counterpart to [`Self::on_cell_select`].
    pub fn on_cell_select_handler(mut self, handler: TableCellSelectHandler) -> Self {
        self.on_cell_select = Some(handler);
        self
    }

    /// Builds the zero-chrome virtualized `table`/`grid`/`treegrid` element using `snapshot`.
    pub fn build(self, snapshot: &TableState) -> El {
        let declared_ids: Vec<&str> = self.columns.iter().map(|c| c.id.as_str()).collect();
        let vis_indices = snapshot.visible_column_indices(&declared_ids);
        let vis_col_count = vis_indices.len();
        let total_rows = self.row_count + usize::from(self.show_header);

        let mut root = self.container.unwrap_or_else(col);
        if root.key_ref().is_none() && !self.key.is_empty() {
            root = root.key(self.key.clone());
        }
        let viewport_key = [self.key.as_str(), "-viewport"].concat();
        let focus_key = root
            .key_ref()
            .filter(|k| !k.is_empty())
            .map_or_else(|| self.key.clone(), str::to_owned);
        let reveal_scope = if focus_key.is_empty() {
            viewport_key.clone()
        } else {
            focus_key.clone()
        };
        root = aria_table(
            root,
            self.role,
            self.label.as_deref(),
            Some(total_rows),
            Some(vis_col_count),
        );
        if self.role != TableRole::Table {
            root = root.focusable(true);
            if self.multi_select {
                root = root.multiselectable(true);
            }
            if let Some(active) = snapshot.cells().active {
                root = root.active_descendant(table_cell_key(&self.key, active));
            }
        }

        // Keyboard cell navigation when interactive and state_mut is bound.
        if self.role != TableRole::Table
            && let Some(state_mut) = self.state_mut.clone()
        {
            let rows = self.row_count;
            let cols = vis_col_count;
            let page = self.page_rows;
            let row_id = self.row_id.clone();
            let table_key = self.key.clone();
            let scope = reveal_scope;
            root = root.on_key_handler(KeyHandler::from_erased(move |mut s, ev, tx| {
                let Some(next) = state_mut(s.reborrow()).handle_cell_key(
                    ev,
                    tx.key_direction(),
                    rows,
                    cols,
                    page,
                ) else {
                    return false;
                };
                let row_key = match &row_id {
                    Some(f) => table_row_key(&table_key, &f(s.as_state_ref(), next.row)),
                    None => format!("{table_key}-row-{}", next.row),
                };
                tx.scroll_into_view_in(scope.clone(), row_key);
                tx.scroll_into_view_in(scope.clone(), table_cell_key(&table_key, next));
                true
            }));
        }

        // Header row.
        if self.show_header {
            let mut hrow = self.header_row.unwrap_or_else(row);
            if hrow.key_ref().is_none() {
                hrow = hrow.key([self.key.as_str(), "-header"].concat());
            }
            hrow = aria_row(hrow, None, Some(1), None);

            let mut header_cells = Vec::with_capacity(vis_col_count);
            for (vis_idx, &col_i) in vis_indices.iter().enumerate() {
                let spec = &self.columns[col_i];
                let col_index = vis_idx + 1;
                let sort = snapshot.sort_for(&spec.id);
                let width = snapshot.effective_column_width(spec);

                let mut cell = match &self.render_header {
                    Some(r) => r(TableHeaderRenderState {
                        column: spec,
                        visible_index: vis_idx,
                        col_index,
                        sort,
                        width,
                    }),
                    None => row(),
                };
                if cell.key_ref().is_none() {
                    cell = cell.key([self.key.as_str(), "-col-", spec.id.as_str()].concat());
                }
                if spec.sortable
                    && (self.state_mut.is_some() || self.on_sort.is_some())
                {
                    let id = spec.id.clone();
                    let cycle = self.cycle_sort;
                    let state_mut = self.state_mut.clone();
                    let on_sort = self.on_sort.clone();
                    cell = cell.on_press(TxHandler::from_erased(move |mut s, tx| {
                        let next = state_mut.as_ref().map_or(Some(SortDir::Ascending), |lens| {
                            let st = lens(s.reborrow());
                            if cycle { st.cycle_sort(&id) } else { Some(st.toggle_sort(&id)) }
                        });
                        if let Some(cb) = &on_sort {
                            cb(s, &id, next, tx);
                        }
                    }));
                }
                if spec.resizable
                    && let Some(state_mut) = self.state_mut.clone()
                {
                    let spec_owned = spec.clone();
                    let handle = aria_resize_handle(
                        el().key([self.key.as_str(), "-resize-", spec.id.as_str()].concat())
                            .on_drag_handler(DragHandler::from_erased(move |s, drag, _| {
                                let _updated =
                                    state_mut(s).step_resize(&spec_owned, None, drag);
                            })),
                        &spec.label,
                    );
                    cell = cell.child(handle);
                }
                cell = aria_column_header(cell, spec.label.clone(), sort, Some(col_index));
                header_cells.push(cell);
            }
            root = root.child(hrow.children(header_cells));
        }

        // Virtualized body rows via `El::virtual_rows_erased`.
        let table_key = self.key;
        let row_offset = usize::from(self.show_header) + 1;
        let row_id_k = self.row_id.clone();
        let row_id_b = self.row_id;
        let state_ref = self.state_ref;
        let state_mut = self.state_mut;
        let render_row = self.render_row;
        let row_nesting = self.row_nesting;
        let on_row_select = self.on_row_select;
        let row_count = self.row_count;
        let multi = self.multi_select;
        let interactive_grid = self.role != TableRole::Table;
        let key_k = table_key.clone();
        let key_b = table_key.clone();
        let cell_ctx = Rc::new(CellBindCtx {
            table_key: table_key.clone(),
            focus_key: focus_key.clone(),
            role: self.role,
            state_mut: state_mut.clone(),
            on_cell_select: self.on_cell_select,
        });

        let body = col()
            .key([table_key.as_str(), "-rows"].concat())
            .w_full()
            .growth(self.growth)
            .virtual_rows_erased(
                row_count,
                self.estimated_row_height,
                move |s, idx| match &row_id_k {
                    Some(f) => Cow::Owned(table_row_key(&key_k, &f(s, idx))),
                    None => Cow::Owned(format!("{key_k}-row-{idx}")),
                },
                move |s, idx| {
                    let id_cow: Cow<'_, str> = match &row_id_b {
                        Some(f) => f(s, idx),
                        None => Cow::Owned(idx.to_string()),
                    };
                    let (selected, focused, cells) = match &state_ref {
                        Some(get) => {
                            let st = get(s);
                            (
                                st.is_row_selected(&id_cow),
                                st.focused_row() == Some(idx),
                                *st.cells(),
                            )
                        }
                        None => (false, false, CellSelection::default()),
                    };
                    let nesting = row_nesting.as_ref().and_then(|f| f(s, idx));
                    let row_index = idx + row_offset;
                    let mut row_el = match &render_row {
                        Some(r) => {
                            let _guard = RowCtxGuard::push(cells, Rc::clone(&cell_ctx));
                            r(
                                s,
                                TableRowRenderState {
                                    index: idx,
                                    row_index,
                                    id: &id_cow,
                                    selected,
                                    focused,
                                    nesting,
                                },
                            )
                        }
                        None => row(),
                    };
                    if row_el.key_ref().is_none() {
                        row_el = row_el.key(table_row_key(&key_b, &id_cow));
                    }
                    if state_mut.is_some() || on_row_select.is_some() {
                        let id_owned = id_cow.into_owned();
                        let state_mut = state_mut.clone();
                        let row_id = row_id_b.clone();
                        let on_row_select = on_row_select.clone();
                        let focus_key = focus_key.clone();
                        row_el = row_el.on_press(TxHandler::from_erased(
                            move |mut sa, tx| {
                                if let Some(lens) = &state_mut {
                                    let mods = tx.mods();
                                    if multi && mods.shift {
                                        let anchor_id = lens(sa.reborrow())
                                            .row_anchor()
                                            .map(str::to_owned);
                                        let (anchor_idx, lo, range_ids) = {
                                            let s_ref = sa.as_state_ref();
                                            let id_at = |i: usize| match &row_id {
                                                Some(f) => f(s_ref, i),
                                                None => Cow::Owned(i.to_string()),
                                            };
                                            let anchor_idx = anchor_id.as_deref().and_then(|a| {
                                                (0..row_count).find(|&i| &*id_at(i) == a)
                                            });
                                            let a_idx = anchor_idx.unwrap_or(idx);
                                            let (lo, hi) = (a_idx.min(idx), a_idx.max(idx));
                                            let ids: Vec<String> =
                                                (lo..=hi).map(|i| id_at(i).into_owned()).collect();
                                            (anchor_idx, lo, ids)
                                        };
                                        lens(sa.reborrow()).click_row_with_anchor(
                                            row_count,
                                            idx,
                                            anchor_idx,
                                            true,
                                            mods,
                                            |i| range_ids[i - lo].clone(),
                                        );
                                    } else if multi && mods.cmd {
                                        lens(sa.reborrow()).click_row_with_anchor(
                                            row_count,
                                            idx,
                                            None,
                                            true,
                                            mods,
                                            |_| id_owned.clone(),
                                        );
                                    } else {
                                        let st = lens(sa.reborrow());
                                        st.select_row(id_owned.clone());
                                        st.set_focused_row(Some(idx));
                                    }
                                    if interactive_grid && vis_col_count > 0 {
                                        let st = lens(sa.reborrow());
                                        let col = st
                                            .cells()
                                            .active
                                            .map_or(0, |c| c.col.min(vis_col_count - 1));
                                        st.press_cell(CellCoord::new(idx, col), mods);
                                        st.end_cell_drag();
                                    }
                                }
                                tx.focus(focus_key.clone(), false);
                                if let Some(cb) = &on_row_select {
                                    cb(sa, &id_owned, tx);
                                }
                            },
                        ));
                    }
                    aria_row(row_el, Some(selected), Some(row_index), nesting)
                },
            )
            .virtual_rows_version(self.version);

        root.child(
            col()
                .key(viewport_key)
                .w_full()
                .grow(1.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(body),
        )
    }
}