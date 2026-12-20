//! Type-erased state access and callback bridge for [`EditableGrid`](super::super::EditableGrid),
//! keeping [`super`] non-generic over application state `S`.

use std::any::Any;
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

#[derive(Clone, Copy)]
pub(super) enum StateView<'a> {
    Erased(StateRef<'a>),
    Direct(&'a dyn Any),
}

impl<'a> StateView<'a> {
    #[inline]
    fn cast<S: 'static>(self) -> Option<&'a S> {
        match self {
            Self::Erased(s) => s.cast::<S>(),
            Self::Direct(s) => s.downcast_ref::<S>(),
        }
    }
}

pub(super) enum StateMut<'a> {
    Erased(StateAccess<'a>),
    Direct(&'a mut dyn Any),
}

impl<'a> StateMut<'a> {
    #[inline]
    fn cast<S: 'static>(self) -> Option<&'a mut S> {
        match self {
            Self::Erased(s) => s.cast::<S>(),
            Self::Direct(s) => s.downcast_mut::<S>(),
        }
    }

    #[inline]
    pub(super) fn reborrow(&mut self) -> StateMut<'_> {
        match self {
            Self::Erased(s) => StateMut::Erased(s.reborrow()),
            Self::Direct(s) => StateMut::Direct(&mut **s),
        }
    }

    #[inline]
    pub(super) fn as_view(&self) -> StateView<'_> {
        match self {
            Self::Erased(s) => StateView::Erased(s.as_state_ref()),
            Self::Direct(s) => StateView::Direct(&**s),
        }
    }
}

pub(super) trait GridOps: 'static {
    fn vis_cols(&self) -> &[GridColumn];
    fn get<'a>(&self, s: StateView<'a>) -> Option<&'a GridEditState>;
    fn get_mut<'a>(&self, s: StateMut<'a>) -> Option<&'a mut GridEditState>;
    fn len(&self, s: StateView<'_>) -> usize;
    fn row_id_owned(&self, s: StateView<'_>, row: usize) -> String;
    fn is_editable(&self, s: StateView<'_>, coord: CellCoord, col_id: &str) -> bool;
    fn cell_text(&self, s: StateView<'_>, row: usize, col_id: &str) -> String;
    fn cell_display(&self, s: StateView<'_>, row: usize, col_id: &str) -> Cell;
    fn cell_editor(&self, s: StateView<'_>, coord: CellCoord, col_id: &str, editor: &TextEdit, kit: &Kit)
    -> Option<El>;
    fn has_validate(&self) -> bool;
    fn validate(&self, s: StateView<'_>, coord: CellCoord, col_id: &str, draft: &str) -> Option<String>;
    fn commit_single(&self, s: StateMut<'_>, edit: GridCellEdit, tx: &mut Tx);
    fn commit_batch(&self, s: StateMut<'_>, edits: Vec<GridCellEdit>, kind: GridCommitKind, tx: &mut Tx);
    fn on_sort(&self, s: StateMut<'_>, col_id: &str, next: Option<SortDir>, tx: &mut Tx);
    fn on_select(&self, s: StateMut<'_>, coord: CellCoord, tx: &mut Tx);
    fn wire_inline_input(&self, ops: &Rc<dyn GridOps>, input: TextInput, coord: CellCoord, col_id: String)
    -> TextInput;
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

impl<S: 'static> GridOps for TypedGrid<S> {
    fn vis_cols(&self) -> &[GridColumn] {
        &self.vis_cols
    }

    fn get<'a>(&self, s: StateView<'a>) -> Option<&'a GridEditState> {
        Some((self.get)(s.cast::<S>()?))
    }

    fn get_mut<'a>(&self, s: StateMut<'a>) -> Option<&'a mut GridEditState> {
        Some((self.get_mut)(s.cast::<S>()?))
    }

    fn len(&self, s: StateView<'_>) -> usize {
        s.cast::<S>().map_or(0, |st| (self.len)(st))
    }

    fn row_id_owned(&self, s: StateView<'_>, row: usize) -> String {
        s.cast::<S>().map_or_else(String::new, |st| (self.row_id)(st, row).into_owned())
    }

    fn is_editable(&self, s: StateView<'_>, coord: CellCoord, col_id: &str) -> bool {
        s.cast::<S>().is_some_and(|st| self.editable.as_ref().is_none_or(|f| f(st, coord, col_id)))
    }

    fn cell_text(&self, s: StateView<'_>, row: usize, col_id: &str) -> String {
        s.cast::<S>()
            .map_or_else(String::new, |st| self.cell_text.as_ref().map_or_else(String::new, |f| f(st, row, col_id)))
    }

    fn cell_display(&self, s: StateView<'_>, row: usize, col_id: &str) -> Cell {
        let Some(st) = s.cast::<S>() else {
            return Cell::text(String::new());
        };
        match &self.cell_render {
            Some(f) => f(st, row, col_id),
            None => Cell::text(self.cell_text.as_ref().map_or_else(String::new, |f| f(st, row, col_id))),
        }
    }

    fn cell_editor(
        &self,
        s: StateView<'_>,
        coord: CellCoord,
        col_id: &str,
        editor: &TextEdit,
        kit: &Kit,
    ) -> Option<El> {
        let st = s.cast::<S>()?;
        self.cell_editor.as_ref().and_then(|f| f(st, coord, col_id, editor, kit))
    }

    fn has_validate(&self) -> bool {
        self.validate.is_some()
    }

    fn validate(&self, s: StateView<'_>, coord: CellCoord, col_id: &str, draft: &str) -> Option<String> {
        let st = s.cast::<S>()?;
        let f = self.validate.as_ref()?;
        f(st, coord, col_id, draft)
    }

    fn commit_single(&self, s: StateMut<'_>, edit: GridCellEdit, tx: &mut Tx) {
        if let Some(st) = s.cast::<S>() {
            dispatch_commit_single(st, edit, &self.on_commit_cell, &self.on_commit_batch, tx);
        }
    }

    fn commit_batch(&self, s: StateMut<'_>, edits: Vec<GridCellEdit>, kind: GridCommitKind, tx: &mut Tx) {
        if let Some(st) = s.cast::<S>() {
            dispatch_commit_batch(st, edits, kind, &self.on_commit_cell, &self.on_commit_batch, tx);
        }
    }

    fn on_sort(&self, s: StateMut<'_>, col_id: &str, next: Option<SortDir>, tx: &mut Tx) {
        if let Some(st) = s.cast::<S>()
            && let Some(cb) = &self.on_sort
        {
            cb(st, col_id, next, tx);
        }
    }

    fn on_select(&self, s: StateMut<'_>, coord: CellCoord, tx: &mut Tx) {
        if let Some(st) = s.cast::<S>()
            && let Some(cb) = &self.on_select
        {
            cb(st, coord, tx);
        }
    }

    fn wire_inline_input(
        &self,
        ops: &Rc<dyn GridOps>,
        mut input: TextInput,
        coord: CellCoord,
        col_id: String,
    ) -> TextInput {
        let get_mut_edit = Rc::clone(&self.get_mut);
        input = input.on_edit(move |s: &mut S| get_mut_edit(s).editor_mut());
        if self.validate.is_some() {
            let ops_chg = Rc::clone(ops);
            input = input.on_change(move |s: &mut S, _| {
                super::validate_inline_change(ops_chg.as_ref(), StateMut::Direct(s), coord, &col_id);
            });
        }
        let ops_blur = Rc::clone(ops);
        input.on_blur(move |s: &mut S, tx: &mut Tx| {
            super::commit_on_editor_leave(ops_blur.as_ref(), StateMut::Direct(s), coord, tx);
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
