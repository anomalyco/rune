//! Type-erased state access and callback bridge for [`EditableGrid`](super::super::EditableGrid),
//! keeping [`super`] non-generic over application state `S`.

use std::borrow::Cow;
use std::rc::Rc;

use rune::{El, StateAccess, StateRef, TextEdit, Tx};
use rune_headless::Lens;
use rune_headless::table::{TableColumnSpec, TableRowIdFn, TableState, TableStateRef};

use super::super::view::{
    CellEditorFn, CellRenderFn, CellTextFn, CommitBatchFn, CommitCellFn, EditableFn, EditableGrid, GetFn, GetMutFn,
    LenFn, RowIdFn, SelectFn, SortFn, ValidateFn, dispatch_commit_batch, dispatch_commit_single,
};
use super::super::{CellCoord, EditableGridStyle, GridCellEdit, GridColumn, GridCommitKind, GridEditState};
use crate::containers::table::{Cell, SortDir};
use crate::{Kit, TextInput};

/// Stack-borrowed mutable grid handle shared between type-erased [`StateAccess`] handlers and
/// typed [`TextInput`] inline callbacks without `dyn Any` downcasts.
pub(super) trait MutGrid {
    fn vis_cols(&self) -> &[GridColumn];
    fn len(&self) -> usize;
    fn get(&self) -> &GridEditState;
    fn get_mut(&mut self) -> &mut GridEditState;
    fn row_id_owned(&self, row: usize) -> String;
    fn has_validate(&self) -> bool;
    fn validate(&self, coord: CellCoord, col_id: &str, draft: &str) -> Option<String>;
    fn commit_single(&mut self, edit: GridCellEdit, tx: &mut Tx);
}

const _: Option<&dyn MutGrid> = None;

pub(super) struct ErasedMut<'a> {
    ops: &'a dyn GridOps,
    state: StateAccess<'a>,
}

impl<'a> ErasedMut<'a> {
    #[inline]
    pub(super) fn new(ops: &'a dyn GridOps, state: StateAccess<'a>) -> Self {
        Self { ops, state }
    }
}

impl MutGrid for ErasedMut<'_> {
    fn vis_cols(&self) -> &[GridColumn] {
        self.ops.vis_cols()
    }

    fn len(&self) -> usize {
        self.ops.len(self.state.as_state_ref())
    }

    fn get(&self) -> &GridEditState {
        self.ops.get(self.state.as_state_ref())
    }

    fn get_mut(&mut self) -> &mut GridEditState {
        self.ops.get_mut(self.state.reborrow())
    }

    fn row_id_owned(&self, row: usize) -> String {
        self.ops.row_id_owned(self.state.as_state_ref(), row)
    }

    fn has_validate(&self) -> bool {
        self.ops.has_validate()
    }

    fn validate(&self, coord: CellCoord, col_id: &str, draft: &str) -> Option<String> {
        self.ops.validate(self.state.as_state_ref(), coord, col_id, draft)
    }

    fn commit_single(&mut self, edit: GridCellEdit, tx: &mut Tx) {
        self.ops.commit_single(self.state.reborrow(), edit, tx);
    }
}

struct DirectMut<'a, S> {
    grid: &'a TypedGrid<S>,
    state: &'a mut S,
}

impl<S> MutGrid for DirectMut<'_, S> {
    fn vis_cols(&self) -> &[GridColumn] {
        &self.grid.vis_cols
    }

    fn len(&self) -> usize {
        (self.grid.len)(self.state)
    }

    fn get(&self) -> &GridEditState {
        (self.grid.get)(self.state)
    }

    fn get_mut(&mut self) -> &mut GridEditState {
        (self.grid.get_mut)(self.state)
    }

    fn row_id_owned(&self, row: usize) -> String {
        (self.grid.row_id)(self.state, row).into_owned()
    }

    fn has_validate(&self) -> bool {
        self.grid.validate.is_some()
    }

    fn validate(&self, coord: CellCoord, col_id: &str, draft: &str) -> Option<String> {
        let f = self.grid.validate.as_ref()?;
        f(self.state, coord, col_id, draft)
    }

    fn commit_single(&mut self, edit: GridCellEdit, tx: &mut Tx) {
        dispatch_commit_single(self.state, edit, &self.grid.on_commit_cell, &self.grid.on_commit_batch, tx);
    }
}

pub(super) trait GridOps: 'static {
    fn vis_cols(&self) -> &[GridColumn];
    /// Fallible state-type check reserved for deferred callbacks such as `Tx::read_clipboard`.
    fn matches_state(&self, s: StateRef<'_>) -> bool;
    fn assert_state(&self, s: StateAccess<'_>);
    fn get<'a>(&self, s: StateRef<'a>) -> &'a GridEditState;
    fn get_mut<'a>(&self, s: StateAccess<'a>) -> &'a mut GridEditState;
    fn len(&self, s: StateRef<'_>) -> usize;
    fn row_id_owned(&self, s: StateRef<'_>, row: usize) -> String;
    fn is_editable(&self, s: StateRef<'_>, coord: CellCoord, col_id: &str) -> bool;
    fn cell_text(&self, s: StateRef<'_>, row: usize, col_id: &str) -> String;
    fn cell_display(&self, s: StateRef<'_>, row: usize, col_id: &str) -> Cell;
    fn cell_editor(&self, s: StateRef<'_>, coord: CellCoord, col_id: &str, editor: &TextEdit, kit: &Kit)
    -> Option<El>;
    fn has_validate(&self) -> bool;
    fn validate(&self, s: StateRef<'_>, coord: CellCoord, col_id: &str, draft: &str) -> Option<String>;
    fn commit_single(&self, s: StateAccess<'_>, edit: GridCellEdit, tx: &mut Tx);
    fn commit_batch(&self, s: StateAccess<'_>, edits: Vec<GridCellEdit>, kind: GridCommitKind, tx: &mut Tx);
    fn on_sort(&self, s: StateAccess<'_>, col_id: &str, next: Option<SortDir>, tx: &mut Tx);
    fn on_select(&self, s: StateAccess<'_>, coord: CellCoord, tx: &mut Tx);
    fn wire_inline_input(&self, input: TextInput, coord: CellCoord, col_id: String) -> TextInput;
}

const _: Option<&dyn GridOps> = None;

pub(super) struct GridBuildMeta {
    pub(super) grid_key: String,
    pub(super) row_count: usize,
    pub(super) is_editing: bool,
    pub(super) name: Option<String>,
    pub(super) zebra: bool,
    pub(super) show_header: bool,
    pub(super) page_rows: usize,
    pub(super) version: u64,
    pub(super) style: Option<EditableGridStyle>,
}

pub(super) struct ErasedGrid {
    pub(super) ops: Rc<dyn GridOps>,
    pub(super) state_ref: TableStateRef,
    pub(super) state_mut: Lens<TableState>,
    pub(super) row_id: TableRowIdFn,
}

struct TypedGrid<S> {
    vis_cols: Rc<[GridColumn]>,
    get: GetFn<S>,
    get_mut: GetMutFn<S>,
    len: LenFn<S>,
    row_id: RowIdFn<S>,
    cell_text: Option<CellTextFn<S>>,
    cell_render: Option<CellRenderFn<S>>,
    cell_editor: Option<CellEditorFn<S>>,
    editable: Option<EditableFn<S>>,
    validate: Option<ValidateFn<S>>,
    on_commit_cell: Option<CommitCellFn<S>>,
    on_commit_batch: Option<CommitBatchFn<S>>,
    on_sort: Option<SortFn<S>>,
    on_select: Option<SelectFn<S>>,
}

impl<S> Clone for TypedGrid<S> {
    fn clone(&self) -> Self {
        Self {
            vis_cols: Rc::clone(&self.vis_cols),
            get: Rc::clone(&self.get),
            get_mut: Rc::clone(&self.get_mut),
            len: Rc::clone(&self.len),
            row_id: Rc::clone(&self.row_id),
            cell_text: self.cell_text.clone(),
            cell_render: self.cell_render.clone(),
            cell_editor: self.cell_editor.clone(),
            editable: self.editable.clone(),
            validate: self.validate.clone(),
            on_commit_cell: self.on_commit_cell.clone(),
            on_commit_batch: self.on_commit_batch.clone(),
            on_sort: self.on_sort.clone(),
            on_select: self.on_select.clone(),
        }
    }
}

impl<S: 'static> GridOps for TypedGrid<S> {
    fn vis_cols(&self) -> &[GridColumn] {
        &self.vis_cols
    }

    fn matches_state(&self, s: StateRef<'_>) -> bool {
        s.cast::<S>().is_some()
    }

    fn assert_state(&self, s: StateAccess<'_>) {
        s.downcast::<S>();
    }

    fn get<'a>(&self, s: StateRef<'a>) -> &'a GridEditState {
        (self.get)(s.downcast::<S>())
    }

    fn get_mut<'a>(&self, s: StateAccess<'a>) -> &'a mut GridEditState {
        (self.get_mut)(s.downcast::<S>())
    }

    fn len(&self, s: StateRef<'_>) -> usize {
        (self.len)(s.downcast::<S>())
    }

    fn row_id_owned(&self, s: StateRef<'_>, row: usize) -> String {
        (self.row_id)(s.downcast::<S>(), row).into_owned()
    }

    fn is_editable(&self, s: StateRef<'_>, coord: CellCoord, col_id: &str) -> bool {
        let st = s.downcast::<S>();
        self.editable.as_ref().is_none_or(|f| f(st, coord, col_id))
    }

    fn cell_text(&self, s: StateRef<'_>, row: usize, col_id: &str) -> String {
        let st = s.downcast::<S>();
        self.cell_text.as_ref().map_or_else(String::new, |f| f(st, row, col_id))
    }

    fn cell_display(&self, s: StateRef<'_>, row: usize, col_id: &str) -> Cell {
        let st = s.downcast::<S>();
        match &self.cell_render {
            Some(f) => f(st, row, col_id),
            None => Cell::text(self.cell_text.as_ref().map_or_else(String::new, |f| f(st, row, col_id))),
        }
    }

    fn cell_editor(
        &self,
        s: StateRef<'_>,
        coord: CellCoord,
        col_id: &str,
        editor: &TextEdit,
        kit: &Kit,
    ) -> Option<El> {
        let st = s.downcast::<S>();
        self.cell_editor.as_ref().and_then(|f| f(st, coord, col_id, editor, kit))
    }

    fn has_validate(&self) -> bool {
        self.validate.is_some()
    }

    fn validate(&self, s: StateRef<'_>, coord: CellCoord, col_id: &str, draft: &str) -> Option<String> {
        let st = s.downcast::<S>();
        let f = self.validate.as_ref()?;
        f(st, coord, col_id, draft)
    }

    fn commit_single(&self, s: StateAccess<'_>, edit: GridCellEdit, tx: &mut Tx) {
        dispatch_commit_single(s.downcast::<S>(), edit, &self.on_commit_cell, &self.on_commit_batch, tx);
    }

    fn commit_batch(&self, s: StateAccess<'_>, edits: Vec<GridCellEdit>, kind: GridCommitKind, tx: &mut Tx) {
        dispatch_commit_batch(s.downcast::<S>(), edits, kind, &self.on_commit_cell, &self.on_commit_batch, tx);
    }

    fn on_sort(&self, s: StateAccess<'_>, col_id: &str, next: Option<SortDir>, tx: &mut Tx) {
        let st = s.downcast::<S>();
        if let Some(cb) = &self.on_sort {
            cb(st, col_id, next, tx);
        }
    }

    fn on_select(&self, s: StateAccess<'_>, coord: CellCoord, tx: &mut Tx) {
        let st = s.downcast::<S>();
        if let Some(cb) = &self.on_select {
            cb(st, coord, tx);
        }
    }

    fn wire_inline_input(&self, mut input: TextInput, coord: CellCoord, col_id: String) -> TextInput {
        let get_mut_edit = Rc::clone(&self.get_mut);
        input = input.on_edit(move |s: &mut S| get_mut_edit(s).editor_mut());
        if self.validate.is_some() {
            let grid_chg = self.clone();
            input = input.on_change(move |s: &mut S, _| {
                let mut bound = DirectMut { grid: &grid_chg, state: s };
                super::validate_inline_change(&mut bound, coord, &col_id);
            });
        }
        let grid_blur = self.clone();
        input.on_blur(move |s: &mut S, tx: &mut Tx| {
            let mut bound = DirectMut { grid: &grid_blur, state: s };
            super::commit_on_editor_leave(&mut bound, coord, tx);
        })
    }
}

fn pin_table_ref<F: for<'a> Fn(StateRef<'a>) -> &'a TableState + 'static>(f: F) -> F {
    f
}

fn pin_table_lens<F: for<'a> Fn(StateAccess<'a>) -> &'a mut TableState + 'static>(f: F) -> F {
    f
}

fn pin_row_id<F: for<'a> Fn(StateRef<'a>, usize) -> Cow<'a, str> + 'static>(f: F) -> F {
    f
}

pub(super) fn erase_grid<S: 'static>(
    grid: EditableGrid<S>,
    snapshot: &GridEditState,
    row_count: usize,
) -> (GridBuildMeta, Vec<TableColumnSpec>, ErasedGrid) {
    let (col_specs, vis_cols) = super::collect_columns(&grid.columns, snapshot.table());
    let get_r = Rc::clone(&grid.get);
    let get_m = Rc::clone(&grid.get_mut);
    let row_id_r = Rc::clone(&grid.row_id);
    let state_ref: TableStateRef = Rc::new(pin_table_ref(move |s: StateRef<'_>| get_r(s.downcast::<S>()).table()));
    let state_mut: Lens<TableState> =
        Rc::new(pin_table_lens(move |s: StateAccess<'_>| get_m(s.downcast::<S>()).table_mut()));
    let row_id: TableRowIdFn = Rc::new(pin_row_id(move |s: StateRef<'_>, i| row_id_r(s.downcast::<S>(), i)));
    let ops: Rc<dyn GridOps> = Rc::new(TypedGrid {
        vis_cols,
        get: grid.get,
        get_mut: grid.get_mut,
        len: grid.len,
        row_id: grid.row_id,
        cell_text: grid.cell_text,
        cell_render: grid.cell_render,
        cell_editor: grid.cell_editor,
        editable: grid.editable,
        validate: grid.validate,
        on_commit_cell: grid.on_commit_cell,
        on_commit_batch: grid.on_commit_batch,
        on_sort: grid.on_sort,
        on_select: grid.on_select,
    });
    let meta = GridBuildMeta {
        grid_key: snapshot.grid_key().to_owned(),
        row_count,
        is_editing: snapshot.editing_cell().is_some(),
        name: grid.name,
        zebra: grid.zebra,
        show_header: grid.show_header,
        page_rows: grid.page_rows,
        version: grid.version,
        style: grid.style,
    };
    (meta, col_specs, ErasedGrid { ops, state_ref, state_mut, row_id })
}
