//! Type-erased, zero-chrome virtualized [`Table`] builder wrapping [`TableState`],
//! [`rune::El::virtual_rows_erased`], and WAI-ARIA `table` / `grid` / `treegrid` helpers.

use std::borrow::Cow;
use std::rc::Rc;

use rune::{
    DragHandler, El, GrowthSpec, KeyHandler, ScrollSpec, StateAccess, StateRef, Tx, TxHandler, col,
    el, row,
};

use crate::{Lens, StrHandler, pin_lens};

use super::state::{TableColumnSpec, TableState};
use super::{
    SortDir, TableRole, TableRowNesting, aria_column_header, aria_resize_handle, aria_row,
    aria_table,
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
        }

        // Keyboard cell navigation when interactive and state_mut is bound.
        if self.role != TableRole::Table
            && let Some(state_mut) = self.state_mut.clone()
        {
            let rows = self.row_count;
            let cols = vis_col_count;
            let page = self.page_rows;
            root = root.on_key_handler(KeyHandler::from_erased(move |s, ev, tx| {
                state_mut(s)
                    .handle_cell_key(ev, tx.key_direction(), rows, cols, page)
                    .is_some()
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
        let key_k = table_key.clone();
        let key_b = table_key.clone();

        let body = col()
            .key([table_key.as_str(), "-rows"].concat())
            .w_full()
            .growth(self.growth)
            .virtual_rows_erased(
                row_count,
                self.estimated_row_height,
                move |s, idx| match &row_id_k {
                    Some(f) => Cow::Owned([key_k.as_str(), "-row-", &*f(s, idx)].concat()),
                    None => Cow::Owned(format!("{key_k}-row-{idx}")),
                },
                move |s, idx| {
                    let id_cow: Cow<'_, str> = match &row_id_b {
                        Some(f) => f(s, idx),
                        None => Cow::Owned(idx.to_string()),
                    };
                    let (selected, focused) = match &state_ref {
                        Some(get) => {
                            let st = get(s);
                            (st.is_row_selected(&id_cow), st.focused_row() == Some(idx))
                        }
                        None => (false, false),
                    };
                    let nesting = row_nesting.as_ref().and_then(|f| f(s, idx));
                    let row_index = idx + row_offset;
                    let mut row_el = match &render_row {
                        Some(r) => r(
                            s,
                            TableRowRenderState {
                                index: idx,
                                row_index,
                                id: &id_cow,
                                selected,
                                focused,
                                nesting,
                            },
                        ),
                        None => row(),
                    };
                    if row_el.key_ref().is_none() {
                        row_el = row_el.key([key_b.as_str(), "-row-", &*id_cow].concat());
                    }
                    if state_mut.is_some() || on_row_select.is_some() {
                        let id_owned = id_cow.into_owned();
                        let state_mut = state_mut.clone();
                        let on_row_select = on_row_select.clone();
                        let focus_key = key_b.clone();
                        row_el = row_el.on_press(TxHandler::from_erased(
                            move |mut sa, tx| {
                                if let Some(lens) = &state_mut {
                                    let st = lens(sa.reborrow());
                                    if multi && tx.mods().cmd {
                                        let id_c = id_owned.clone();
                                        st.click_row(row_count, idx, true, tx.mods(), |_| {
                                            id_c.clone()
                                        });
                                    } else {
                                        st.select_row(id_owned.clone());
                                        st.set_focused_row(Some(idx));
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
                .key([table_key.as_str(), "-viewport"].concat())
                .w_full()
                .grow(1.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(body),
        )
    }
}