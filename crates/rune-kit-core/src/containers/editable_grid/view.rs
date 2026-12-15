//! Builder API for [`EditableGrid`].

use std::borrow::Cow;
use std::rc::Rc;

use rune::{El, TextEdit, Tx};

use super::render::build_editable_grid;
use super::{
    CellCoord, EditableGridStyle, GridCellEdit, GridColumn, GridCommitKind, GridEditState,
};
use crate::containers::table::{Cell, SortDir};
use crate::Kit;

pub(super) type GetFn<S> = Rc<dyn Fn(&S) -> &GridEditState>;
pub(super) type GetMutFn<S> = Rc<dyn Fn(&mut S) -> &mut GridEditState>;
pub(super) type LenFn<S> = Rc<dyn Fn(&S) -> usize>;
pub(super) type RowIdFn<S> = Rc<dyn for<'a> Fn(&'a S, usize) -> Cow<'a, str>>;
pub(super) type CellTextFn<S> = Rc<dyn Fn(&S, usize, &str) -> String>;
pub(super) type CellRenderFn<S> = Rc<dyn Fn(&S, usize, &str) -> Cell>;
pub(super) type CellEditorFn<S> = Rc<dyn Fn(&S, CellCoord, &str, &TextEdit, &Kit) -> Option<El>>;
pub(super) type EditableFn<S> = Rc<dyn Fn(&S, CellCoord, &str) -> bool>;
pub(super) type ValidateFn<S> = Rc<dyn Fn(&S, CellCoord, &str, &str) -> Option<String>>;
pub(super) type CommitCellFn<S> = Rc<dyn Fn(&mut S, GridCellEdit, GridCommitKind, &mut Tx)>;
pub(super) type CommitBatchFn<S> = Rc<dyn Fn(&mut S, Vec<GridCellEdit>, GridCommitKind, &mut Tx)>;
pub(super) type SortFn<S> = Rc<dyn Fn(&mut S, &str, Option<SortDir>, &mut Tx)>;
pub(super) type SelectFn<S> = Rc<dyn Fn(&mut S, CellCoord, &mut Tx)>;

/// A reusable virtualized editable grid with 2D cell selection, inline editing (`O(1)` shared
/// [`TextEdit`] buffer), 2D TSV clipboard copy/paste, and app-owned atomic undo callbacks.
pub struct EditableGrid<S> {
    pub(super) get: GetFn<S>,
    pub(super) get_mut: GetMutFn<S>,
    pub(super) len: LenFn<S>,
    pub(super) row_id: RowIdFn<S>,
    pub(super) name: Option<String>,
    pub(super) columns: Vec<GridColumn>,
    pub(super) cell_text: Option<CellTextFn<S>>,
    pub(super) cell_render: Option<CellRenderFn<S>>,
    pub(super) cell_editor: Option<CellEditorFn<S>>,
    pub(super) editable: Option<EditableFn<S>>,
    pub(super) validate: Option<ValidateFn<S>>,
    pub(super) on_commit_cell: Option<CommitCellFn<S>>,
    pub(super) on_commit_batch: Option<CommitBatchFn<S>>,
    pub(super) on_sort: Option<SortFn<S>>,
    pub(super) on_select: Option<SelectFn<S>>,
    pub(super) zebra: bool,
    pub(super) show_header: bool,
    pub(super) page_rows: usize,
    pub(super) version: u64,
    pub(super) style: Option<EditableGridStyle>,
}

impl<S: 'static> EditableGrid<S> {
    /// Creates a new `EditableGrid` backed by app-owned [`GridEditState`] and `len` rows keyed
    /// by `row_id`.
    pub fn new(
        get: impl Fn(&S) -> &GridEditState + 'static,
        get_mut: impl Fn(&mut S) -> &mut GridEditState + 'static,
        len: impl Fn(&S) -> usize + 'static,
        row_id: impl for<'a> Fn(&'a S, usize) -> Cow<'a, str> + 'static,
    ) -> Self {
        Self {
            get: Rc::new(get),
            get_mut: Rc::new(get_mut),
            len: Rc::new(len),
            row_id: Rc::new(row_id),
            name: None,
            columns: Vec::new(),
            cell_text: None,
            cell_render: None,
            cell_editor: None,
            editable: None,
            validate: None,
            on_commit_cell: None,
            on_commit_batch: None,
            on_sort: None,
            on_select: None,
            zebra: false,
            show_header: true,
            page_rows: 10,
            version: 0,
            style: None,
        }
    }

    /// Accessible name (`aria-label`) announced for the `role="grid"` container.
    pub fn name(mut self, label: impl Into<String>) -> Self {
        self.name = crate::nonblank(label);
        self
    }

    /// Appends one [`GridColumn`].
    pub fn column(mut self, col: GridColumn) -> Self {
        self.columns.push(col);
        self
    }

    /// Appends multiple [`GridColumn`]s.
    pub fn columns(mut self, cols: impl IntoIterator<Item = GridColumn>) -> Self {
        self.columns.extend(cols);
        self
    }

    /// Canonical plain-text value for `(row, col_id)` used to seed inline editing, serialize 2D
    /// TSV copies, compute `previous` values for commits, and render cells when [`Self::cell`] is
    /// not provided.
    pub fn cell_text(mut self, f: impl Fn(&S, usize, &str) -> String + 'static) -> Self {
        self.cell_text = Some(Rc::new(f));
        self
    }

    /// Optional styled display renderer for non-editing cells; falls back to [`Self::cell_text`].
    pub fn cell(mut self, f: impl Fn(&S, usize, &str) -> Cell + 'static) -> Self {
        self.cell_render = Some(Rc::new(f));
        self
    }

    /// Optional custom inline editor factory for `(state, coord, col_id, editor, kit)`. Return
    /// `Some(el)` to replace the built-in plain [`TextInput`](crate::TextInput) editor for that
    /// cell, or `None` to use the default inline editor.
    pub fn cell_editor(
        mut self,
        f: impl Fn(&S, CellCoord, &str, &TextEdit, &Kit) -> Option<El> + 'static,
    ) -> Self {
        self.cell_editor = Some(Rc::new(f));
        self
    }

    /// Optional per-cell editability predicate combined with [`GridColumn::is_editable`].
    pub fn editable(mut self, f: impl Fn(&S, CellCoord, &str) -> bool + 'static) -> Self {
        self.editable = Some(Rc::new(f));
        self
    }

    /// Optional validation hook `(state, coord, col_id, draft) -> Option<String>` returning an
    /// error message to block commit and mark the inline editor invalid, or `None` when valid.
    pub fn validate(
        mut self,
        f: impl Fn(&S, CellCoord, &str, &str) -> Option<String> + 'static,
    ) -> Self {
        self.validate = Some(Rc::new(f));
        self
    }

    /// Atomic single-cell commit callback invoked with `(state, edit, kind, tx)` for inline edits
    /// (`GridCommitKind::Edit`), and as a per-cell fallback for `Paste` / `Clear` when
    /// [`Self::on_commit_batch`] is unset.
    pub fn on_commit_cell(
        mut self,
        f: impl Fn(&mut S, GridCellEdit, GridCommitKind, &mut Tx) + 'static,
    ) -> Self {
        self.on_commit_cell = Some(Rc::new(f));
        self
    }

    /// Atomic batch commit callback invoked with `(state, edits, kind, tx)` for `Paste`, `Clear`,
    /// and (when [`Self::on_commit_cell`] is unset) single-cell `Edit` commits so the app can
    /// record one undoable transaction per user action.
    pub fn on_commit_batch(
        mut self,
        f: impl Fn(&mut S, Vec<GridCellEdit>, GridCommitKind, &mut Tx) + 'static,
    ) -> Self {
        self.on_commit_batch = Some(Rc::new(f));
        self
    }

    /// Sort callback invoked when a sortable column header is clicked.
    pub fn on_sort(
        mut self,
        f: impl Fn(&mut S, &str, Option<SortDir>, &mut Tx) + 'static,
    ) -> Self {
        self.on_sort = Some(Rc::new(f));
        self
    }

    /// Active-cell selection callback invoked when the active cell changes via pointer or keys.
    pub fn on_select(mut self, f: impl Fn(&mut S, CellCoord, &mut Tx) + 'static) -> Self {
        self.on_select = Some(Rc::new(f));
        self
    }

    /// Alternating row stripe fill (`false` by default).
    pub fn zebra(mut self, on: bool) -> Self {
        self.zebra = on;
        self
    }

    /// Shows or hides the header row (`true` by default).
    pub fn show_header(mut self, show: bool) -> Self {
        self.show_header = show;
        self
    }

    /// Sets the `PageUp` / `PageDown` row step (`10` by default).
    pub fn page_rows(mut self, rows: usize) -> Self {
        self.page_rows = rows.max(1);
        self
    }

    /// Content version forwarded to [`rune_headless::table::Table::version`].
    pub fn version(mut self, version: u64) -> Self {
        self.version = version;
        self
    }

    /// Overrides the theme-derived [`EditableGridStyle`].
    pub fn style(mut self, style: EditableGridStyle) -> Self {
        self.style = Some(style);
        self
    }

    /// Builds the styled, accessible, virtualized `EditableGrid` element.
    pub fn build(self, state: &S, k: &Kit) -> El {
        build_editable_grid(self, state, k)
    }
}

/// Dispatches a single-cell inline commit without double-firing when both callbacks are attached.
pub(super) fn dispatch_commit_single<S>(
    s: &mut S,
    edit: GridCellEdit,
    on_cell: &Option<CommitCellFn<S>>,
    on_batch: &Option<CommitBatchFn<S>>,
    tx: &mut Tx,
) {
    if let Some(f) = on_cell {
        f(s, edit, GridCommitKind::Edit, tx);
    } else if let Some(f) = on_batch {
        f(s, vec![edit], GridCommitKind::Edit, tx);
    }
}

/// Dispatches a multi-cell (`Paste` / `Clear`) batch atomically via `on_batch` when present,
/// falling back to `on_cell` per cell when only `on_cell` is registered.
pub(super) fn dispatch_commit_batch<S>(
    s: &mut S,
    edits: Vec<GridCellEdit>,
    kind: GridCommitKind,
    on_cell: &Option<CommitCellFn<S>>,
    on_batch: &Option<CommitBatchFn<S>>,
    tx: &mut Tx,
) {
    if edits.is_empty() {
        return;
    }
    if let Some(f) = on_batch {
        f(s, edits, kind, tx);
    } else if let Some(f) = on_cell {
        for edit in edits {
            f(s, edit, kind, tx);
        }
    }
}