mod builder;

use std::borrow::Cow;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use rune::{
    Anim, BoolHandler, Color, Drag, DragHandler, El, GrowthSpec, KeyEvent, KeyHandler, LayoutHandler, PointerEvent, PointerHandler,
    PointerPress, ScrollSpec, StateAccess, StateRef, Tx, TxHandler, col,
};
use rune_core::SmallVec;

use super::fit::{FitDoubleClick, FitMeasureFn, FitTarget, FitWithFn, ResizeEndFn};
use super::render::{HeaderCellFn, RowFocus, RowHeightFn, build_row_el, header_row, resolve_row_height};
use super::state::KeyOutcome;
use super::tree::{self, NestingFn, RowTreeBind, ToggleFn, TreeKeyCtx, TreeVisuals};
use super::window::{self, BandParams, ColumnPlan};
use super::{
    Cell, ColumnResizeMode, SortDir, TableColumn, TableRole, TableRowNesting, TableState, TableStyle,
    ViewportScrollBar, Width,
};
use crate::Kit;

pub(super) type CellFn<S> = Rc<dyn Fn(&S, usize, &str) -> Cell>;
type RowFn<S> = Rc<dyn Fn(&S, usize, El) -> El>;
pub(super) type GetFn<S> = Rc<dyn for<'a> Fn(&'a S) -> Option<&'a TableState>>;
pub(super) type GetMutFn<S> = Rc<dyn for<'a> Fn(&'a mut S) -> Option<&'a mut TableState>>;
pub(super) type LenFn<S> = Rc<dyn Fn(&S) -> usize>;
pub(super) type RowIdFn<S> = Rc<dyn for<'a> Fn(&'a S, usize) -> Cow<'a, str>>;
type ReorderFn<S> = Rc<dyn Fn(&mut S, usize, usize, &mut Tx)>;
type SortFn<S> = Rc<dyn Fn(&mut S, &str, SortDir, &mut Tx)>;
pub(super) type RowActFn<S> = Rc<dyn Fn(&mut S, &str, &mut Tx)>;
type HeaderMenuFn<S> = Rc<dyn Fn(&mut S, &str, PointerPress, &mut Tx)>;

pub(super) struct RowSpec {
    pub(super) cols: Rc<[TableColumn]>,
    pub(super) sizes: Rc<[Width]>,
    pub(super) plan: Rc<ColumnPlan>,
    pub(super) style: TableStyle,
    pub(super) bg: Color,
    pub(super) zebra: bool,
    pub(super) cursor_outline: bool,
    pub(super) selectable_cells: bool,
    pub(super) selection: Color,
    pub(super) focus: Color,
    pub(super) hover_motion: Option<(Anim, Anim)>,
    pub(super) tree: Option<TreeVisuals>,
    pub(super) auto_row_height: bool,
    pub(super) interactive_grid: bool,
    pub(super) built_gen: u64,
}

pub(super) trait TableBind {
    fn can_mutate_state(&self) -> bool;
    fn bind_header_row_layout(&self, header: El) -> El;
    fn bind_header_layout(&self, cell: El, columns: Rc<[TableColumn]>, idx: usize, live_only: bool) -> El;
    fn bind_header_sort(&self, cell: El, columns: Rc<[TableColumn]>, idx: usize) -> El;
    fn bind_header_secondary_press(&self, cell: El, columns: Rc<[TableColumn]>, idx: usize) -> El;
    fn bind_header_reorder(
        &self,
        cell: El,
        col_id: &str,
        columns: Rc<[TableColumn]>,
        declared_id: u64,
        held: bool,
    ) -> El;
    fn needs_fit_measure(&self) -> bool;
    fn bind_resize(
        &self,
        handle: El,
        columns: Rc<[TableColumn]>,
        left_idx: usize,
        right_idx: Option<usize>,
        fit: FitTarget,
        keyboard_resize: bool,
    ) -> El;
    fn bind_virtual_rows(&self, rows: El, count: usize, spec: RowSpec) -> El;
    fn bind_viewport_layout(&self, viewport: El, header_inset: f32, row_height: f32) -> El;
    fn bind_content_layout(&self, content: El, band: BandParams) -> El;
    fn bind_root_key(&self, root: El, table_key: String, wide_scroll: Option<(String, f32)>) -> El;
}

pub(super) struct TableHandlers<S> {
    pub(super) get: Option<GetFn<S>>,
    pub(super) get_mut: Option<GetMutFn<S>>,
    pub(super) len: LenFn<S>,
    pub(super) row_id: RowIdFn<S>,
    pub(super) cell: Option<CellFn<S>>,
    pub(super) fit_measure: Option<FitMeasureFn<S>>,
    pub(super) header_cell: Option<HeaderCellFn<S>>,
    row: Option<RowFn<S>>,
    pub(super) rows_version: Option<u64>,
    pub(super) row_heights: Option<RowHeightFn<S>>,
    pub(super) row_heights_version: Option<u64>,
    pub(super) row_nesting: Option<NestingFn<S>>,
    on_sort: Option<SortFn<S>>,
    on_select: Option<RowActFn<S>>,
    on_open: Option<RowActFn<S>>,
    pub(super) on_toggle: Option<ToggleFn<S>>,
    on_header_secondary_press: Option<HeaderMenuFn<S>>,
    pub(super) on_column_fit: Option<RowActFn<S>>,
    pub(super) on_column_fit_with: Option<FitWithFn<S>>,
    pub(super) on_column_resize_end: Option<ResizeEndFn<S>>,
    pub(super) fit_on_double_click: bool,
    on_reorder: Option<ReorderFn<S>>,
}

impl<S: 'static> TableHandlers<S> {
    #[cfg_attr(debug_assertions, track_caller)]
    fn bind_layout(&self, el: El, kind: TableLayoutBind) -> El {
        let Some(get_mut) = self.get_mut.clone() else { return el };
        el.on_layout_handler(LayoutHandler::from_erased(move |s: StateAccess<'_>, r, tx| {
            if let Some(st) = get_mut(s.downcast::<S>()) {
                apply_table_layout(st, r, &kind, tx);
            }
        }))
    }
}

impl<S: 'static> TableBind for TableHandlers<S> {
    fn can_mutate_state(&self) -> bool { self.get_mut.is_some() }

    fn bind_header_row_layout(&self, header: El) -> El {
        self.bind_layout(header, TableLayoutBind::HeaderRow)
    }

    fn bind_header_layout(&self, cell: El, columns: Rc<[TableColumn]>, idx: usize, live_only: bool) -> El {
        self.bind_layout(cell, TableLayoutBind::Header { columns, idx, live_only })
    }

    fn bind_header_sort(&self, cell: El, columns: Rc<[TableColumn]>, idx: usize) -> El {
        let Some(get_mut) = self.get_mut.clone() else { return cell };
        let on_sort = self.on_sort.clone();
        cell.on_press(TxHandler::from_erased(move |s: StateAccess<'_>, tx: &mut Tx| {
            let s = s.downcast::<S>();
            let id = &columns[idx].id;
            let Some(st) = get_mut(s) else { return };
            let dir = st.sort_click(id);
            if let Some(f) = &on_sort { f(s, id, dir, tx); }
        }))
    }

    fn bind_header_secondary_press(&self, cell: El, columns: Rc<[TableColumn]>, idx: usize) -> El {
        let Some(f) = self.on_header_secondary_press.clone() else {
            return cell;
        };
        let get_mut = self.get_mut.clone();
        cell.on_secondary_press(move |s: &mut S, press, tx| {
            if get_mut.as_ref().is_some_and(|gm| gm(s).is_none()) {
                return;
            }
            f(s, &columns[idx].id, press, tx);
        })
    }

    fn bind_header_reorder(
        &self,
        cell: El,
        col_id: &str,
        columns: Rc<[TableColumn]>,
        declared_id: u64,
        held: bool,
    ) -> El {
        let (Some(on_reorder), Some(get_mut)) = (self.on_reorder.clone(), self.get_mut.clone()) else {
            return cell;
        };
        let ops: Rc<dyn ReorderOps> = Rc::new(TypedReorder { get_mut, on_reorder });
        bind_header_reorder_inner(cell, col_id.to_owned(), columns, declared_id, held, ops)
    }

    fn needs_fit_measure(&self) -> bool {
        self.get_mut.is_some() && (self.fit_on_double_click || self.on_column_fit_with.is_some())
    }

    fn bind_resize(
        &self,
        handle: El,
        columns: Rc<[TableColumn]>,
        left_idx: usize,
        right_idx: Option<usize>,
        fit: FitTarget,
        keyboard_resize: bool,
    ) -> El {
        let Some(get_mut) = self.get_mut.clone() else { return handle };
        let cols = Rc::clone(&columns);
        let mode = if self.needs_fit_measure() && let Some(fit_dc) = FitDoubleClick::from_handlers(self) {
            ResizeFit::Measure(fit_dc, fit)
        } else if let Some(on_fit) = self.on_column_fit.clone() {
            ResizeFit::Callback(get_mut.clone(), on_fit)
        } else {
            ResizeFit::Reset(get_mut.clone(), right_idx)
        };
        let run_fit: Rc<dyn Fn(&mut S, &mut Tx)> = Rc::new(move |s: &mut S, tx: &mut Tx| match &mode {
            ResizeFit::Measure(dc, target) => dc.clone().run(s, cols[left_idx].clone(), target.clone(), tx),
            ResizeFit::Callback(gm, on_fit) => if gm(s).is_some() { on_fit(s, &cols[left_idx].id, tx); },
            ResizeFit::Reset(gm, ri) => reset_divider_at(&cols, left_idx, *ri, gm(s)),
        });
        super::resize::bind_resize_handle(
            handle, columns, left_idx, right_idx, keyboard_resize, get_mut, self.on_column_resize_end.clone(), run_fit,
        )
    }

    fn bind_virtual_rows(&self, rows: El, count: usize, spec: RowSpec) -> El {
        let has_heights = self.row_heights.is_some();
        let ops: Rc<dyn TableRowOps> = Rc::new(TypedTableRows {
            get: self.get.clone(), get_mut: self.get_mut.clone(), len: self.len.clone(), row_id: self.row_id.clone(),
            cell: self.cell.clone(), row: self.row.clone(), on_select: self.on_select.clone(),
            on_open: self.on_open.clone(), row_nesting: self.row_nesting.clone(), on_toggle: self.on_toggle.clone(),
            row_heights: self.row_heights.clone(),
        });
        bind_virtual_rows_inner(rows, count, spec, has_heights, (self.rows_version, self.row_heights_version), ops)
    }

    fn bind_viewport_layout(&self, viewport: El, header_inset: f32, row_height: f32) -> El {
        // Inside a scrolling page this reports every frame of the scroll; only a new height
        // changes what the view reads.
        self.bind_layout(viewport, TableLayoutBind::Viewport { header_inset, row_height })
    }

    fn bind_content_layout(&self, content: El, band: BandParams) -> El {
        self.bind_layout(content, TableLayoutBind::Content { band })
    }

    fn bind_root_key(&self, root: El, table_key: String, wide_scroll: Option<(String, f32)>) -> El {
        let (Some(get), Some(get_mut)) = (self.get.clone(), self.get_mut.clone()) else {
            return root;
        };
        let (len, row_id, on_select, on_open) =
            (self.len.clone(), self.row_id.clone(), self.on_select.clone(), self.on_open.clone());
        let tree_ctx = self.row_nesting.clone().map(|nesting| TreeKeyCtx {
            get: get.clone(), get_mut: get_mut.clone(), len: len.clone(), row_id: row_id.clone(),
            table_key: table_key.clone(), nesting, on_select: on_select.clone(), on_toggle: self.on_toggle.clone(),
        });
        let ops: Rc<dyn RootKeyOps> = Rc::new(TypedRootKey { get, get_mut, len, row_id, on_select, on_open, tree_ctx });
        bind_root_key_inner(root, table_key, wide_scroll, ops)
    }
}

enum TableLayoutBind {
    HeaderRow,
    Header { columns: Rc<[TableColumn]>, idx: usize, live_only: bool },
    Viewport { header_inset: f32, row_height: f32 },
    Content { band: BandParams },
}

#[inline(never)]
fn apply_table_layout(st: &mut TableState, r: [f32; 4], kind: &TableLayoutBind, tx: &mut Tx) {
    match kind {
        TableLayoutBind::HeaderRow => st.report_header_width(r[2], tx),
        TableLayoutBind::Header { columns, idx, live_only } => st.report_column_width(&columns[*idx].id, r[2], *live_only, tx),
        TableLayoutBind::Viewport { header_inset, row_height } => {
            st.update_viewport(r[0], r[2], (r[3] - *header_inset).max(0.0), *row_height, tx);
        }
        TableLayoutBind::Content { band } => st.update_scroll_x(r[0], *band, tx),
    }
}

enum ResizeFit<S> {
    Measure(FitDoubleClick<S>, FitTarget),
    Callback(GetMutFn<S>, RowActFn<S>),
    Reset(GetMutFn<S>, Option<usize>),
}

trait ReorderOps: 'static {
    fn get_mut<'a>(&self, s: StateAccess<'a>) -> Option<&'a mut TableState>;
    fn on_reorder(&self, s: StateAccess<'_>, from: usize, to: usize, tx: &mut Tx);
}

const _: Option<&dyn ReorderOps> = None;

struct TypedReorder<S> { get_mut: GetMutFn<S>, on_reorder: ReorderFn<S> }

impl<S: 'static> ReorderOps for TypedReorder<S> {
    fn get_mut<'a>(&self, s: StateAccess<'a>) -> Option<&'a mut TableState> { (self.get_mut)(s.downcast::<S>()) }
    fn on_reorder(&self, s: StateAccess<'_>, from: usize, to: usize, tx: &mut Tx) { (self.on_reorder)(s.downcast::<S>(), from, to, tx); }
}

#[inline(never)]
fn bind_header_reorder_inner(
    mut cell: El, col_id: String, columns: Rc<[TableColumn]>, declared_id: u64, held: bool, ops: Rc<dyn ReorderOps>,
) -> El {
    // While a header is held, every header hears where the pointer goes: a move its drag
    // never hears means the release was lost (the header unmounted, or a modal took it).
    if held {
        let move_ops = Rc::clone(&ops);
        cell = cell.on_pointer_move_local_handler(PointerHandler::from_erased(move |s, p: PointerEvent, tx| {
            let Some(st) = move_ops.get_mut(s) else { return };
            if !st.column_pointer([p.window_x, p.window_y]) { tx.live_only(); }
        }));
    }
    cell.on_drag_handler(DragHandler::from_erased(move |mut s, d: &mut Drag, tx| {
        let (moved, visual_changed) = {
            let Some(st) = ops.get_mut(s.reborrow()) else { return };
            st.reorder_drag(&columns, declared_id, &col_id, d)
        };
        if let Some((from, to)) = moved { ops.on_reorder(s, from, to, tx); } else if !visual_changed { tx.live_only(); }
    }))
}

#[inline(never)]
fn reset_divider_at(cols: &[TableColumn], left_idx: usize, right_idx: Option<usize>, st: Option<&mut TableState>) {
    if let Some(st) = st {
        st.reset_divider_widths(&cols[left_idx].id, right_idx.map(|ri| cols[ri].id.as_str()));
    }
}

enum TableStateSlot<'a> { Present(&'a TableState), Missing, Static }

trait TableRowOps: 'static {
    fn has_get_mut(&self) -> bool;
    fn has_state(&self) -> bool;
    fn has_on_open(&self) -> bool;
    fn state_ref<'a>(&self, s: StateRef<'a>) -> TableStateSlot<'a>;
    fn state_mut<'a>(&self, s: StateAccess<'a>) -> Option<&'a mut TableState>;
    fn is_live_or_static(&self, s: StateAccess<'_>) -> bool;
    fn len(&self, s: StateRef<'_>) -> usize;
    fn row_id<'a>(&self, s: StateRef<'a>, i: usize) -> Cow<'a, str>;
    fn row_key<'a>(&self, s: StateRef<'a>, i: usize) -> Cow<'a, str>;
    fn row_height_override(&self, s: StateRef<'_>, i: usize) -> Option<Option<f32>>;
    fn row_nesting(&self, s: StateRef<'_>, i: usize) -> Option<TableRowNesting>;
    fn bind_chevron_toggle(&self, chev: El, i: usize) -> El;
    fn cell(&self, s: StateRef<'_>, i: usize, col: &str) -> Cell;
    fn on_select(&self, s: StateAccess<'_>, id: &str, tx: &mut Tx);
    fn on_open(&self, s: StateAccess<'_>, id: &str, tx: &mut Tx);
    fn decorate_row(&self, s: StateRef<'_>, i: usize, r: El) -> El;
}

const _: Option<&dyn TableRowOps> = None;

struct TypedTableRows<S> {
    get: Option<GetFn<S>>, get_mut: Option<GetMutFn<S>>, len: LenFn<S>, row_id: RowIdFn<S>,
    cell: Option<CellFn<S>>, row: Option<RowFn<S>>, on_select: Option<RowActFn<S>>, on_open: Option<RowActFn<S>>,
    row_nesting: Option<NestingFn<S>>, on_toggle: Option<ToggleFn<S>>, row_heights: Option<RowHeightFn<S>>,
}

impl<S: 'static> TableRowOps for TypedTableRows<S> {
    fn has_get_mut(&self) -> bool { self.get_mut.is_some() }
    fn has_state(&self) -> bool { self.get.is_some() && self.get_mut.is_some() }
    fn has_on_open(&self) -> bool { self.on_open.is_some() }
    fn state_ref<'a>(&self, s: StateRef<'a>) -> TableStateSlot<'a> {
        let st = s.downcast::<S>();
        match &self.get { Some(g) => g(st).map_or(TableStateSlot::Missing, TableStateSlot::Present), None => TableStateSlot::Static }
    }
    fn state_mut<'a>(&self, s: StateAccess<'a>) -> Option<&'a mut TableState> {
        let st = s.downcast::<S>();
        self.get_mut.as_ref().and_then(|gm| gm(st))
    }
    fn is_live_or_static(&self, s: StateAccess<'_>) -> bool {
        let st = s.downcast::<S>();
        self.get_mut.as_ref().is_none_or(|gm| gm(st).is_some())
    }
    fn len(&self, s: StateRef<'_>) -> usize { (self.len)(s.downcast::<S>()) }
    fn row_id<'a>(&self, s: StateRef<'a>, i: usize) -> Cow<'a, str> { (self.row_id)(s.downcast::<S>(), i) }
    fn row_key<'a>(&self, s: StateRef<'a>, i: usize) -> Cow<'a, str> {
        let st = s.downcast::<S>();
        if self.get.as_ref().is_some_and(|g| g(st).is_none()) { Cow::Borrowed("") } else { (self.row_id)(st, i) }
    }
    fn row_height_override(&self, s: StateRef<'_>, i: usize) -> Option<Option<f32>> { self.row_heights.as_ref().map(|f| f(s.downcast::<S>(), i)) }
    fn row_nesting(&self, s: StateRef<'_>, i: usize) -> Option<TableRowNesting> { self.row_nesting.as_ref().map(|f| f(s.downcast::<S>(), i)) }
    fn bind_chevron_toggle(&self, chev: El, i: usize) -> El {
        match &self.row_nesting {
            Some(nf) => tree::bind_chevron_toggle(chev, i, self.get_mut.clone(), self.len.clone(), self.row_id.clone(), nf.clone(), self.on_toggle.clone()),
            None => chev,
        }
    }
    fn cell(&self, s: StateRef<'_>, i: usize, col: &str) -> Cell { self.cell.as_ref().map_or_else(|| Cell::text(""), |f| f(s.downcast::<S>(), i, col)) }
    fn on_select(&self, s: StateAccess<'_>, id: &str, tx: &mut Tx) { if let Some(f) = &self.on_select { f(s.downcast::<S>(), id, tx); } }
    fn on_open(&self, s: StateAccess<'_>, id: &str, tx: &mut Tx) { if let Some(f) = &self.on_open { f(s.downcast::<S>(), id, tx); } }
    fn decorate_row(&self, s: StateRef<'_>, i: usize, r: El) -> El { match &self.row { Some(f) => f(s.downcast::<S>(), i, r), None => r } }
}

fn pin_row_key<F: for<'a> Fn(StateRef<'a>, usize) -> Cow<'a, str> + 'static>(f: F) -> F { f }

#[inline(never)]
fn handle_row_press(ops: &dyn TableRowOps, mut s: StateAccess<'_>, i: usize, tx: &mut Tx) {
    let mods = tx.mods();
    let plan = {
        let s_ref = s.as_state_ref();
        let TableStateSlot::Present(st) = ops.state_ref(s_ref) else { return };
        let n = ops.len(s_ref);
        if i >= n { return; }
        st.plan_click(i, n, mods, &|j| ops.row_id(s_ref, j))
    };
    let Some(slot) = ops.state_mut(s.reborrow()) else { return };
    let id = slot.apply_click(i, mods, plan);
    ops.on_select(s, &id, tx);
}

#[inline(never)]
fn build_table_row(ops: &Rc<dyn TableRowOps>, s: StateRef<'_>, i: usize, spec: &RowSpec, focus: &RowFocus) -> El {
    let st = match ops.state_ref(s) {
        TableStateSlot::Present(st) => { st.note_built_row(spec.built_gen, i); Some(st) }
        TableStateSlot::Missing => return rune::row().h(spec.style.row_height),
        TableStateSlot::Static => None,
    };
    let id = ops.row_id(s, i);
    let resolved_h = resolve_row_height(ops.row_height_override(s, i), spec.auto_row_height, spec.style.row_height);
    let bind_toggle = |chev: El| ops.bind_chevron_toggle(chev, i);
    let row_tree = ops.row_nesting(s, i).map(|nesting| RowTreeBind { nesting, bind_toggle: &bind_toggle });
    let mut r = build_row_el(st, &id, i, resolved_h, spec, &|col| ops.cell(s, i, col), focus, row_tree);
    if spec.interactive_grid && ops.has_state() {
        let press_ops = Rc::clone(ops);
        r = r.on_press(TxHandler::from_erased(move |s, tx| handle_row_press(press_ops.as_ref(), s, i, tx)));
    }
    if ops.has_on_open() {
        let open_ops = Rc::clone(ops);
        r = r.on_double_press(TxHandler::from_erased(move |mut s, tx| {
            if !open_ops.is_live_or_static(s.reborrow()) { return; }
            let s_ref = s.as_state_ref();
            if i < open_ops.len(s_ref) {
                let id = open_ops.row_id(s_ref, i).into_owned();
                open_ops.on_open(s, &id, tx);
            }
        }));
    }
    ops.decorate_row(s, i, r)
}

fn col_focus_handler(ops: &Rc<dyn TableRowOps>, cols: &Rc<[TableColumn]>, idx: usize, in_base: bool) -> BoolHandler {
    let (ops, cols) = (Rc::clone(ops), Rc::clone(cols));
    BoolHandler::from_erased(move |s, within, tx| {
        if let Some(st) = ops.state_mut(s) { st.set_focused_column(&cols[idx].id, within, in_base, tx); }
    })
}

#[inline(never)]
fn bind_virtual_rows_inner(
    rows: El, count: usize, spec: RowSpec, has_heights: bool, (rows_version, row_heights_version): (Option<u64>, Option<u64>), ops: Rc<dyn TableRowOps>,
) -> El {
    let row_height = spec.style.row_height;
    let focus = if count > 0 && spec.plan.windowing_active && ops.has_get_mut() {
        let items = spec.plan.items.iter().map(|item| match *item {
            window::ColumnItem::Col { index, in_base_window, .. } => Some(col_focus_handler(&ops, &spec.cols, index, in_base_window)),
            window::ColumnItem::Spacer { .. } => None,
        }).collect();
        let spanned = spec.tree.filter(|tv| tv.column_index < spec.cols.len())
            .map(|tv| col_focus_handler(&ops, &spec.cols, tv.column_index, true));
        RowFocus { items, spanned }
    } else {
        RowFocus::default()
    };
    let (key_ops, build_ops) = (Rc::clone(&ops), Rc::clone(&ops));
    let mut rows = rows.virtual_rows_erased(
        count,
        row_height,
        pin_row_key(move |s, i| key_ops.row_key(s, i)),
        move |s, i| build_table_row(&build_ops, s, i, &spec, &focus),
    );
    if let Some(version) = rows_version { rows = rows.virtual_rows_version(version); }
    if has_heights {
        rows = rows.virtual_row_heights_erased(move |s, i| {
            if matches!(ops.state_ref(s), TableStateSlot::Missing) { None } else { ops.row_height_override(s, i).flatten() }
        });
        if let Some(version) = row_heights_version { rows = rows.virtual_row_heights_version(version); }
    }
    rows
}

trait RootKeyOps: 'static {
    fn handle_tree_key(&self, s: StateAccess<'_>, ev: &KeyEvent, tx: &mut Tx) -> bool;
    fn state_ref<'a>(&self, s: StateRef<'a>) -> Option<&'a TableState>;
    fn state_mut<'a>(&self, s: StateAccess<'a>) -> Option<&'a mut TableState>;
    fn len(&self, s: StateRef<'_>) -> usize;
    fn row_id<'a>(&self, s: StateRef<'a>, i: usize) -> Cow<'a, str>;
    fn on_select(&self, s: StateAccess<'_>, id: &str, tx: &mut Tx);
    fn on_open(&self, s: StateAccess<'_>, id: &str, tx: &mut Tx);
}

const _: Option<&dyn RootKeyOps> = None;

struct TypedRootKey<S> {
    get: GetFn<S>, get_mut: GetMutFn<S>, len: LenFn<S>, row_id: RowIdFn<S>,
    on_select: Option<RowActFn<S>>, on_open: Option<RowActFn<S>>, tree_ctx: Option<TreeKeyCtx<S>>,
}

impl<S: 'static> RootKeyOps for TypedRootKey<S> {
    fn handle_tree_key(&self, s: StateAccess<'_>, ev: &KeyEvent, tx: &mut Tx) -> bool {
        self.tree_ctx.as_ref().is_some_and(|ctx| tree::handle_tree_key(s.downcast::<S>(), ev, ctx, tx))
    }
    fn state_ref<'a>(&self, s: StateRef<'a>) -> Option<&'a TableState> { (self.get)(s.downcast::<S>()) }
    fn state_mut<'a>(&self, s: StateAccess<'a>) -> Option<&'a mut TableState> { (self.get_mut)(s.downcast::<S>()) }
    fn len(&self, s: StateRef<'_>) -> usize { (self.len)(s.downcast::<S>()) }
    fn row_id<'a>(&self, s: StateRef<'a>, i: usize) -> Cow<'a, str> { (self.row_id)(s.downcast::<S>(), i) }
    fn on_select(&self, s: StateAccess<'_>, id: &str, tx: &mut Tx) { if let Some(f) = &self.on_select { f(s.downcast::<S>(), id, tx); } }
    fn on_open(&self, s: StateAccess<'_>, id: &str, tx: &mut Tx) { if let Some(f) = &self.on_open { f(s.downcast::<S>(), id, tx); } }
}

#[inline(never)]
fn handle_table_root_key(
    ops: &dyn RootKeyOps, mut s: StateAccess<'_>, table_key: &str, wide_scroll: Option<&(String, f32)>,
    ev: &KeyEvent, tx: &mut Tx,
) -> bool {
    if ops.handle_tree_key(s.reborrow(), ev, tx) { return true; }
    if let Some((vp, total_w)) = wide_scroll {
        let Some(st) = ops.state_mut(s.reborrow()) else { return false };
        if st.handle_horizontal_key(ev, vp, *total_w, tx) { return true; }
    }
    let key_repeat = tx.key_repeat();
    let plan = {
        let s_ref = s.as_state_ref();
        let Some(st) = ops.state_ref(s_ref) else { return false };
        let n = ops.len(s_ref);
        st.plan_key(ev, n, key_repeat, &|j| ops.row_id(s_ref, j))
    };
    let Some(slot) = ops.state_mut(s.reborrow()) else { return false };
    let (out, scroll_id) = slot.apply_key(plan);
    if let Some(id) = scroll_id { tx.scroll_into_view_in(table_key.to_owned(), id); }
    match out {
        KeyOutcome::Ignored => false,
        KeyOutcome::Handled => true,
        KeyOutcome::Moved(id) => { ops.on_select(s, &id, tx); true }
        KeyOutcome::Open(id) => { ops.on_open(s, &id, tx); true }
    }
}

#[inline(never)]
fn bind_root_key_inner(root: El, table_key: String, wide_scroll: Option<(String, f32)>, ops: Rc<dyn RootKeyOps>) -> El {
    root.on_key_handler(KeyHandler::from_erased(move |s, ev, tx| {
        handle_table_root_key(ops.as_ref(), s, &table_key, wide_scroll.as_ref(), ev, tx)
    }))
}

pub(super) struct TableCore {
    columns: Vec<TableColumn>,
    pub(super) header_els: HashMap<String, El>,
    zebra: bool,
    stick_bottom: bool,
    cursor_outline: bool,
    scroll_wide: bool,
    resize_mode: ColumnResizeMode,
    keyboard_resize: bool, resize_handle_hit_slop: f32,
    scroll_bar: ViewportScrollBar,
    pub(super) scroll_fade: Option<rune::ScrollFade>,
    selectable_cells: bool,
    virtual_columns: bool,
    frozen_columns: usize,
    frozen_trailing_columns: usize,
    virtual_overscan: Option<(f32, f32)>,
    pub(super) auto_row_height: bool,
    pub(super) tree_column: Option<String>,
    pub(super) tree_indent: f32,
    style: Option<TableStyle>,
    name: Option<String>,
    pub(super) role: Option<TableRole>,
    pub(super) key: Option<String>,
}

fn next_declared_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    loop {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        if id != 0 {
            return id;
        }
    }
}

/// The columns a table shows, in order, with their widths, and every declared column (which a
/// header drag needs to work out the new order).
pub(super) struct Layout {
    pub(super) declared: Rc<[TableColumn]>,
    pub(super) declared_id: u64,
    pub(super) columns: Rc<[TableColumn]>,
    pub(super) sizes: Rc<[Width]>,
}

impl Layout {
    fn new(mut declared: Vec<TableColumn>, state: &TableState) -> Layout {
        let sizes_of = |cols: &[TableColumn]| -> Rc<[Width]> {
            cols.iter().map(|c| c.resolved_width(state.column_width(&c.id))).collect()
        };
        if state.order.is_empty() && state.hidden.is_empty() {
            super::state::normalize_visible_flex_weights(&mut declared, &state.widths, state.header_width);
            let sizes = sizes_of(&declared);
            let columns: Rc<[TableColumn]> = Rc::from(declared);
            return Layout { declared: Rc::clone(&columns), declared_id: next_declared_id(), columns, sizes };
        }
        let columns = state.visible_columns(&declared);
        let sizes = sizes_of(&columns);
        Layout { declared: Rc::from(declared), declared_id: next_declared_id(), columns: Rc::from(columns), sizes }
    }
}

fn stack_join2<'a>(buf: &'a mut [u8; 128], a: &str, b: &str) -> Option<&'a str> {
    let len = a.len().checked_add(b.len())?;
    if len > buf.len() { return None; }
    buf[..a.len()].copy_from_slice(a.as_bytes());
    buf[a.len()..len].copy_from_slice(b.as_bytes());
    std::str::from_utf8(&buf[..len]).ok()
}

#[cold]
#[inline(never)]
fn join2_heap(a: &str, b: &str) -> String { format!("{a}{b}") }

#[inline(never)]
fn resolve_viewport_path<'a>(buf: &'a mut [u8; 128], key: Option<&str>, state: &'a TableState, has_bar: bool) -> Cow<'a, str> {
    let Some(k) = key else {
        return Cow::Borrowed(if has_bar { state.viewport_bar_key.as_ref() } else { state.viewport_key.as_ref() });
    };
    let suffix = if has_bar { "/viewport-scroll-area/viewport" } else { "/viewport" };
    match stack_join2(buf, k, suffix) {
        Some(path) => Cow::Borrowed(path),
        None => Cow::Owned(join2_heap(k, suffix)),
    }
}

#[inline(never)]
fn join2_rc(a: &str, b: &str) -> Rc<str> {
    let mut buf = [0u8; 128];
    match stack_join2(&mut buf, a, b) {
        Some(path) => Rc::from(path),
        None => Rc::from(join2_heap(a, b)),
    }
}

impl TableCore {
    pub(super) fn columns(&self) -> &[TableColumn] {
        &self.columns
    }

    pub(super) fn resolved_style(&self, k: &Kit) -> TableStyle {
        self.style.unwrap_or_else(|| TableStyle::from_kit(k))
    }

    pub(super) fn resolved_overscan(&self) -> f32 {
        self.virtual_overscan.map_or(super::fit::DEFAULT_OVERSCAN, |(o, _)| o)
    }

    fn header(
        self,
        state: &TableState,
        k: &Kit,
        bind: &dyn TableBind,
        has_nesting: bool,
        custom_header: &mut dyn FnMut(&str) -> Option<El>,
    ) -> El {
        let style = self.style.unwrap_or_else(|| TableStyle::from_kit(k));
        let overscan = self.resolved_overscan();
        let layout = Layout::new(self.columns, state);
        let plan = ColumnPlan::all(&layout.columns);
        let tree = has_nesting.then(|| {
            tree::resolve_tree_visuals(k, &layout.columns, self.tree_column.as_deref(), self.tree_indent)
        });
        header_row(k, state, &layout, &plan, &style, self.resize_mode, self.keyboard_resize, self.resize_handle_hit_slop, bind, tree.as_ref(), None, overscan, custom_header)
    }

    fn build(self, state: &TableState, count: usize, k: &Kit, bind: &dyn TableBind, has_nesting: bool, custom_header: &mut dyn FnMut(&str) -> Option<El>) -> El {
        let TableCore {
            columns, header_els: _, zebra, stick_bottom, cursor_outline, scroll_wide, resize_mode,
            keyboard_resize, resize_handle_hit_slop, scroll_bar,
            scroll_fade, selectable_cells, virtual_columns, frozen_columns, frozen_trailing_columns,
            virtual_overscan, auto_row_height, tree_column, tree_indent, style, name, role, key,
        } = self;
        let style = style.unwrap_or_else(|| TableStyle::from_kit(k));
        let bar_style = scroll_bar.resolve(k);
        let root_key = key.as_deref().unwrap_or(&state.key);
        let mut viewport_buf = [0u8; 128];
        let viewport_path = resolve_viewport_path(&mut viewport_buf, key.as_deref(), state, bar_style.is_some());
        let layout = Layout::new(columns, state);
        let view_w = if scroll_wide {
            rune::memo::layout_with(&viewport_path, |r| r[2]).unwrap_or(0.0)
        } else {
            0.0
        };
        // Stateless tables have no mutable TableState to track horizontal scroll updates, so
        // keep all visible columns mounted rather than risking blank unmounted columns on scroll.
        let virtual_columns = virtual_columns && bind.can_mutate_state();
        let pinned = if scroll_wide && virtual_columns {
            window::pinned_indices(state, &layout.columns, resize_mode)
        } else {
            SmallVec::new()
        };
        let plan = Rc::new(ColumnPlan::compute(
            &layout.columns,
            &layout.sizes,
            scroll_wide,
            virtual_columns,
            (frozen_columns, frozen_trailing_columns),
            view_w,
            state.columns.anchor_x(),
            &pinned,
        ));
        let col_count = layout.columns.len();
        let tree = has_nesting.then(|| {
            tree::resolve_tree_visuals(k, &layout.columns, tree_column.as_deref(), tree_indent)
        });
        let rows_path: Option<Rc<str>> = bind.needs_fit_measure().then(|| join2_rc(&viewport_path, if scroll_wide { "/content/rows" } else { "/rows" }));
        let overscan = virtual_overscan.map_or(super::fit::DEFAULT_OVERSCAN, |(o, _)| o);
        let header = header_row(k, state, &layout, &plan, &style, resize_mode, keyboard_resize, resize_handle_hit_slop, bind, tree.as_ref(), rows_path.as_ref(), overscan, custom_header);
        let Layout { columns, sizes, .. } = layout;
        let rows_base = col().key("rows").w_full().growth(GrowthSpec::default()).selection_group(selectable_cells);
        let built_gen = state.next_built_gen();
        let role = role.unwrap_or(if has_nesting { TableRole::TreeGrid } else { TableRole::Grid });
        let interactive_grid = role != TableRole::Table;
        let mut rows = bind.bind_virtual_rows(
            rows_base,
            count,
            RowSpec {
                cols: columns, sizes, plan: Rc::clone(&plan), style, bg: k.c.bg_base,
                zebra, cursor_outline, selectable_cells, selection: k.selection(),
                focus: k.c.border_focus, hover_motion: k.motion.hover, tree, auto_row_height,
                interactive_grid, built_gen,
            },
        );
        if let Some((overscan, edge)) = virtual_overscan {
            rows = rows.virtual_overscan(overscan, edge);
        }
        let mut root = rune_headless::table::aria_table(
            col().key(root_key),
            role,
            None,
            Some(count + 1),
            Some(col_count),
        )
        .w_full()
        .clip_soft(0.0);
        if interactive_grid {
            root = root.focusable(true);
        }
        if let Some(n) = name {
            root = root.label(n);
        }
        // Focus stays on the table; the row under the cursor is what a screen reader follows.
        if interactive_grid
            && let Some(id) = &state.cursor
        {
            root = root.active_descendant(id.clone());
        }
        if scroll_wide {
            let header = header.fill(k.c.bg_base).sticky_top(0.0);
            let content_w = plan.total_width.max(view_w);
            let mut content = if content_w > 0.0 {
                col().key("content").w(content_w)
            } else {
                col().key("content").w_full()
            }
            .child(header)
            .child(rows);
            if let Some(band) = plan.band {
                content = bind.bind_content_layout(content, band);
            }
            let live_x = state.columns.live_x_handle();
            let mut viewport = bind
                .bind_viewport_layout(
                    col()
                        .key("viewport")
                        .w_full()
                        .grow(1.0)
                        .min_h(0.0)
                        .scroll(ScrollSpec { stick_bottom })
                        .scroll_xy()
                        .on_scroll_offset(move |pos| {
                            live_x.set((pos.offset[0], pos.max[0], pos.direction == rune::Direction::Rtl));
                        }),
                    style.header_height,
                    style.row_height,
                )
                .child(content);
            if let Some(fade) = scroll_fade {
                let wide_fade = if fade == fade.end_only() { fade } else { fade.below_sticky() };
                viewport = viewport.scroll_fade(wide_fade);
            }
            if let Some(bar) = bar_style {
                let v = if bar.top_offset() == 0.0 { bar.track_offset(style.header_height, bar.end_offset()) } else { bar };
                viewport = crate::ScrollBar::scroll_bars_xy_styled(viewport, v, bar.horizontal());
            }
            let root = if interactive_grid {
                bind.bind_root_key(root, root_key.to_owned(), Some((viewport_path.into_owned(), plan.total_width)))
            } else {
                root
            };
            root.child(viewport)
        } else {
            let mut viewport = bind
                .bind_viewport_layout(
                    col().key("viewport").w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec { stick_bottom }),
                    0.0,
                    style.row_height,
                )
                .child(rows);
            if let Some(fade) = scroll_fade {
                viewport = viewport.scroll_fade(fade);
            }
            if let Some(bar) = bar_style {
                viewport = crate::ScrollBar::scroll_bar_styled(viewport, bar);
            }
            let root = if interactive_grid { bind.bind_root_key(root, root_key.to_owned(), None) } else { root };
            root.child(header).child(viewport)
        }
    }
}

/// A virtualised table over the app's rows in its state `S`.
pub struct Table<S> {
    pub(super) core: TableCore,
    pub(super) handlers: TableHandlers<S>,
}
