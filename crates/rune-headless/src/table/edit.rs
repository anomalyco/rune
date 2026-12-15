//! Headless editable-grid state machine ([`GridEditState`]): single active-cell [`TextEdit`]
//! buffer (`O(1)` memory across virtualized grids), explicit [`rune::machine`] editing lifecycle
//! (`Navigating` vs `Editing { cell, initial, invalid }`), validation hooks, virtual-cell
//! `Tab`/`Shift+Tab` and `Enter`/`Shift+Enter` traversal, and atomic commit/clipboard planning.

use rune::machine::Effects;
use rune::{Direction, Key, KeyEvent, TextEdit, Tx};

use super::state::TableState;
use super::tsv::{format_tsv_range, plan_tsv_paste_in_range};
use super::{CellCoord, CellSelection, table_cell_key, table_row_key};

/// Explicit editing lifecycle phase for [`GridEditState`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum GridEditPhase {
    /// Navigating cells while the grid container holds keyboard focus (`aria-activedescendant`
    /// points at the active cell).
    #[default]
    Navigating,
    /// Inline-editing one active cell in the shared [`TextEdit`] buffer.
    Editing {
        /// Zero-based coordinate of the cell being edited.
        cell: CellCoord,
        /// Initial value captured when editing began (restored on cancel).
        initial: String,
        /// Optional validation error preventing commit (`None` when the draft is valid).
        invalid: Option<String>,
    },
}

/// Optional cell traversal performed immediately after committing an active cell edit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GridMove {
    /// Stay on the committed cell.
    Stay,
    /// Advance to the next cell (`Tab`), wrapping to column 0 of the next row at row end.
    NextCell,
    /// Move to the previous cell (`Shift+Tab`), wrapping to the last column of the previous row.
    PrevCell,
    /// Move one row down in the same column (`Enter`).
    NextRow,
    /// Move one row up in the same column (`Shift+Enter`).
    PrevRow,
}

/// Reason an atomic cell edit batch was committed to the app model.
///
/// Apps own their undo/redo history and record each batch tagged with this kind as one atomic
/// transaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GridCommitKind {
    /// Single-cell inline edit committed via `Enter`, `Tab`, or blur.
    Edit,
    /// 2D TSV clipboard paste (single cell, rectangular block, or fill-paste).
    Paste,
    /// Clearing one or more selected cells via `Delete`, `Backspace`, or cut.
    Clear,
}

/// One cell mutation within an atomic [`GridCommitKind`] commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GridCellEdit {
    /// Zero-based `(row, col)` coordinate of the mutated cell.
    pub coord: CellCoord,
    /// Value before the mutation.
    pub previous: String,
    /// Value after the mutation.
    pub value: String,
}

/// Result of a valid [`GridEditState::commit_edit`] transition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GridCommitOutcome {
    /// `Some(edit)` when the value changed from `initial`, or `None` for an unchanged commit.
    pub edit: Option<GridCellEdit>,
    /// Destination active cell after applying the requested [`GridMove`].
    pub moved_to: CellCoord,
}

/// Input events fed into [`step_grid_edit`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GridEditEvent {
    /// Begin editing `cell` with its current `initial` value.
    ///
    /// When `replace_with` is `Some(text)` (printable-character activation), the editor buffer
    /// starts with `text` and the caret at the end; otherwise it starts with `initial` selected.
    Begin {
        cell: CellCoord,
        initial: String,
        replace_with: Option<String>,
    },
    /// Update the live validation error for the active draft (`None` marks it valid).
    SetValidation(Option<String>),
    /// Attempt to commit `value` and advance by `after`. Ignored while `invalid` is `Some(_)`.
    Commit {
        value: String,
        after: GridMove,
    },
    /// Cancel the active edit and discard draft changes.
    Cancel,
}

/// Side effects emitted by [`step_grid_edit`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GridEditEffect {
    /// Seed the single shared [`TextEdit`] buffer and focus the inline cell editor.
    FocusEditor {
        cell: CellCoord,
        text: String,
        select_all: bool,
    },
    /// Commit `(cell, previous, value)` to the app model and apply `after` traversal.
    Commit {
        cell: CellCoord,
        previous: String,
        value: String,
        after: GridMove,
    },
    /// Return keyboard focus to the grid container on `cell`.
    FocusGrid {
        cell: CellCoord,
    },
}

/// Pure [`rune::machine`] transition for [`GridEditPhase`].
pub fn step_grid_edit(phase: &mut GridEditPhase, event: GridEditEvent) -> Effects<GridEditEffect> {
    match event {
        GridEditEvent::Begin { cell, initial, replace_with } => {
            *phase = GridEditPhase::Editing {
                cell,
                initial: initial.clone(),
                invalid: None,
            };
            let (text, select_all) = match replace_with {
                Some(typed) => (typed, false),
                None => (initial, true),
            };
            Effects::one(GridEditEffect::FocusEditor { cell, text, select_all })
        }
        GridEditEvent::SetValidation(err) => {
            if let GridEditPhase::Editing { invalid, .. } = phase {
                *invalid = err;
            }
            Effects::none()
        }
        GridEditEvent::Commit { value, after } => {
            if let GridEditPhase::Editing { invalid: Some(_), .. } = phase {
                return Effects::none();
            }
            let prev = std::mem::replace(phase, GridEditPhase::Navigating);
            match prev {
                GridEditPhase::Editing { cell, initial, invalid: None } => Effects::two(
                    GridEditEffect::Commit { cell, previous: initial, value, after },
                    GridEditEffect::FocusGrid { cell },
                ),
                GridEditPhase::Navigating | GridEditPhase::Editing { invalid: Some(_), .. } => {
                    Effects::none()
                }
            }
        }
        GridEditEvent::Cancel => match std::mem::replace(phase, GridEditPhase::Navigating) {
            GridEditPhase::Editing { cell, .. } => {
                Effects::one(GridEditEffect::FocusGrid { cell })
            }
            GridEditPhase::Navigating => Effects::none(),
        },
    }
}

/// Computes the next cell coordinate from `coord` for `mv` within a `rows × cols` grid.
///
/// Returns `None` when the grid is empty or when `mv` would step past the first/last cell
/// (`NextCell` at `(rows - 1, cols - 1)`, `PrevCell` at `(0, 0)`, `NextRow` on the last row, or
/// `PrevRow` on row 0).
pub fn step_cell_coord(
    coord: CellCoord,
    mv: GridMove,
    rows: usize,
    cols: usize,
) -> Option<CellCoord> {
    if rows == 0 || cols == 0 {
        return None;
    }
    let cur = CellCoord::new(coord.row.min(rows - 1), coord.col.min(cols - 1));
    match mv {
        GridMove::Stay => Some(cur),
        GridMove::NextCell => {
            if cur.col + 1 < cols {
                Some(CellCoord::new(cur.row, cur.col + 1))
            } else if cur.row + 1 < rows {
                Some(CellCoord::new(cur.row + 1, 0))
            } else {
                None
            }
        }
        GridMove::PrevCell => {
            if cur.col > 0 {
                Some(CellCoord::new(cur.row, cur.col - 1))
            } else if cur.row > 0 {
                Some(CellCoord::new(cur.row - 1, cols - 1))
            } else {
                None
            }
        }
        GridMove::NextRow => {
            (cur.row + 1 < rows).then(|| CellCoord::new(cur.row + 1, cur.col))
        }
        GridMove::PrevRow => (cur.row > 0).then(|| CellCoord::new(cur.row - 1, cur.col)),
    }
}

/// High-level action produced by [`GridEditState::handle_navigation_key`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GridEditKeyAction {
    /// Key was not claimed by the grid (let outer handlers or default focus traversal run).
    Ignored,
    /// Active cell moved to the given coordinate (and reveal scroll requests were queued).
    Moved(CellCoord),
    /// Inline editing began on the given cell (buffer seeded and editor focused).
    StartedEdit(CellCoord),
    /// Copy the inclusive cell range `(top_left, bottom_right)` to the clipboard as 2D TSV.
    CopyRange(CellCoord, CellCoord),
    /// Copy the inclusive cell range `(top_left, bottom_right)` as 2D TSV and clear editable cells.
    CutRange(CellCoord, CellCoord),
    /// Paste clipboard TSV into `origin` / optional inclusive `range`.
    PasteAt {
        origin: CellCoord,
        range: Option<(CellCoord, CellCoord)>,
    },
    /// Clear editable cells in the inclusive range `(top_left, bottom_right)`.
    ClearRange(CellCoord, CellCoord),
}

/// Result of [`GridEditState::handle_editor_key_preview`] while an inline cell editor is focused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GridEditorKeyOutcome {
    /// Key should fall through to the inline [`TextEdit`] control.
    PassToEditor,
    /// Key was consumed (cancel or validation-blocked commit).
    Consumed,
    /// Edit committed cleanly and returned to [`GridEditPhase::Navigating`].
    Committed(GridCommitOutcome),
}

/// Caller-owned headless editable-grid state combining [`TableState`], an explicit
/// [`GridEditPhase`] state machine, and a single shared [`TextEdit`] buffer (`O(1)` memory across
/// arbitrarily large virtualized grids).
#[derive(Clone, Debug, PartialEq)]
pub struct GridEditState {
    key: String,
    table: TableState,
    phase: GridEditPhase,
    editor: TextEdit,
}

impl Default for GridEditState {
    fn default() -> Self {
        Self::new()
    }
}

impl GridEditState {
    /// Creates a new [`GridEditState`] keyed `"editable-grid"` in [`GridEditPhase::Navigating`].
    pub fn new() -> Self {
        Self {
            key: String::from("editable-grid"),
            table: TableState::new(),
            phase: GridEditPhase::Navigating,
            editor: TextEdit::default(),
        }
    }

    /// Sets the stable element key used to scope `aria-activedescendant`, `Tx::focus_in`, and
    /// `Tx::scroll_into_view_in`. Give each grid on the same screen a distinct key.
    pub fn key(mut self, key: impl Into<String>) -> Self {
        let key = key.into();
        if !key.is_empty() {
            self.key = key;
        }
        self
    }

    /// Stable root key of this grid.
    pub fn grid_key(&self) -> &str {
        &self.key
    }

    /// Canonical element key for the single active inline cell editor (`"{key}-editor"`).
    pub fn editor_key(&self) -> String {
        [self.key.as_str(), "-editor"].concat()
    }

    /// Canonical element key for cell `coord` (`"{key}-cell-{row}-{col}"`).
    pub fn cell_key(&self, coord: CellCoord) -> String {
        table_cell_key(&self.key, coord)
    }

    /// Canonical element key for row `row_id` (`"{key}-row-{row_id}"`).
    pub fn row_key(&self, row_id: &str) -> String {
        table_row_key(&self.key, row_id)
    }

    /// Immutable access to the underlying headless [`TableState`].
    pub fn table(&self) -> &TableState {
        &self.table
    }

    /// Mutable access to the underlying headless [`TableState`].
    pub fn table_mut(&mut self) -> &mut TableState {
        &mut self.table
    }

    /// Current editing lifecycle phase.
    pub fn phase(&self) -> &GridEditPhase {
        &self.phase
    }

    /// Returns `true` while an inline cell edit is active.
    pub fn is_editing(&self) -> bool {
        matches!(self.phase, GridEditPhase::Editing { .. })
    }

    /// Coordinate of the cell currently being edited, if any.
    pub fn editing_cell(&self) -> Option<CellCoord> {
        match self.phase {
            GridEditPhase::Editing { cell, .. } => Some(cell),
            GridEditPhase::Navigating => None,
        }
    }

    /// Validation error currently blocking commit of the active draft, if any.
    pub fn validation_error(&self) -> Option<&str> {
        match &self.phase {
            GridEditPhase::Editing { invalid, .. } => invalid.as_deref(),
            GridEditPhase::Navigating => None,
        }
    }

    /// Immutable access to the single shared active-cell [`TextEdit`] buffer.
    pub fn editor(&self) -> &TextEdit {
        &self.editor
    }

    /// Mutable access to the single shared active-cell [`TextEdit`] buffer.
    pub fn editor_mut(&mut self) -> &mut TextEdit {
        &mut self.editor
    }

    /// Currently active cell coordinate, if set.
    pub fn active_cell(&self) -> Option<CellCoord> {
        self.table.active_cell()
    }

    /// Canonical `aria-activedescendant` key targeting the active cell, if any.
    pub fn active_descendant_key(&self) -> Option<String> {
        self.table.active_cell().map(|c| self.cell_key(c))
    }

    /// Immutable access to the 2D [`CellSelection`].
    pub fn cells(&self) -> &CellSelection {
        self.table.cells()
    }

    /// Inclusive selection rectangle `(top_left, bottom_right)`, falling back to the single active
    /// cell when `anchor` is unset.
    pub fn selection_range(&self) -> Option<(CellCoord, CellCoord)> {
        self.table
            .cells()
            .range()
            .or_else(|| self.table.active_cell().map(|c| (c, c)))
    }

    /// Selects a single cell `coord`, cancelling any active edit on a different cell.
    pub fn select_cell(&mut self, coord: CellCoord) {
        if self.editing_cell().is_some_and(|c| c != coord) {
            self.cancel_edit(false, None);
        }
        self.table.cells_mut().select(coord);
        self.table.set_focused_row(Some(coord.row));
    }

    /// Queues scoped virtual-row and cell reveal requests via [`Tx::scroll_into_view_in`].
    pub fn reveal_cell(&self, coord: CellCoord, row_id: &str, tx: &mut Tx) {
        self.table.reveal_cell_in(
            &self.key,
            self.row_key(row_id),
            self.cell_key(coord),
            tx,
        );
    }

    /// Focuses the single inline cell editor inside this grid via [`Tx::focus_in`].
    pub fn focus_editor(&self, tx: &mut Tx) {
        tx.focus_in(self.key.clone(), self.editor_key(), false);
    }

    /// Focuses the grid container itself (with keyboard focus ring).
    pub fn focus_grid(&self, tx: &mut Tx) {
        tx.focus(self.key.clone(), true);
    }

    /// Begins inline editing on `cell` with `initial` value (or replacing with `replace_with` for
    /// printable-character activation). Seeds the single shared [`TextEdit`] buffer and, when `tx`
    /// is provided, reveals the row/cell and focuses the inline editor via [`Tx::focus_in`].
    pub fn begin_edit(
        &mut self,
        cell: CellCoord,
        initial: impl Into<String>,
        replace_with: Option<String>,
        row_id: Option<&str>,
        mut tx: Option<&mut Tx>,
    ) -> bool {
        let effects = step_grid_edit(
            &mut self.phase,
            GridEditEvent::Begin { cell, initial: initial.into(), replace_with },
        );
        let mut started = false;
        for effect in effects {
            if let GridEditEffect::FocusEditor { cell, text, select_all } = effect {
                started = true;
                self.table.cells_mut().select(cell);
                self.table.set_focused_row(Some(cell.row));
                let len = text.len();
                let mut edit = TextEdit::new(text);
                if select_all {
                    edit.set_selection(0, len);
                } else {
                    edit.set_caret(len);
                }
                edit.focused = true;
                self.editor = edit;
                if let Some(tx) = tx.as_deref_mut() {
                    if let Some(id) = row_id {
                        self.reveal_cell(cell, id, tx);
                    }
                    self.focus_editor(tx);
                }
            }
        }
        started
    }

    /// Runs `validator` against the active draft text and updates the phase's `invalid` error.
    /// Returns `true` when valid (or not editing).
    pub fn validate_draft(
        &mut self,
        validator: impl FnOnce(CellCoord, &str) -> Option<String>,
    ) -> bool {
        let Some(cell) = self.editing_cell() else {
            return true;
        };
        let err = validator(cell, &self.editor.text);
        let ok = err.is_none();
        debug_assert!(step_grid_edit(&mut self.phase, GridEditEvent::SetValidation(err)).is_empty());
        ok
    }

    /// Validates (when `validator` is `Some`) and commits the active inline edit, moving the
    /// active cell by `after` within `rows × cols`.
    ///
    /// Returns `None` if not editing or if validation fails (staying in
    /// [`GridEditPhase::Editing`] with the error preserved). On success, clears the shared
    /// [`TextEdit`] buffer, updates the active cell, reveals the destination cell via
    /// [`Tx::scroll_into_view_in`], and optionally restores focus to the grid container.
    #[allow(clippy::too_many_arguments)]
    pub fn commit_edit(
        &mut self,
        rows: usize,
        cols: usize,
        after: GridMove,
        focus_grid: bool,
        validator: Option<&dyn Fn(CellCoord, &str) -> Option<String>>,
        row_id: impl Fn(usize) -> String,
        mut tx: Option<&mut Tx>,
    ) -> Option<GridCommitOutcome> {
        let cell = self.editing_cell()?;
        if let Some(v) = validator {
            let err = v(cell, &self.editor.text);
            debug_assert!(step_grid_edit(&mut self.phase, GridEditEvent::SetValidation(err)).is_empty());
        }
        let value = self.editor.text.clone();
        let effects = step_grid_edit(&mut self.phase, GridEditEvent::Commit { value, after });
        if effects.is_empty() {
            return None;
        }
        let mut outcome: Option<GridCommitOutcome> = None;
        for effect in effects {
            match effect {
                GridEditEffect::Commit { cell, previous, value, after } => {
                    self.editor.focused = false;
                    self.editor.clear();
                    let moved_to = step_cell_coord(cell, after, rows, cols).unwrap_or(cell);
                    self.table.cells_mut().select(moved_to);
                    self.table.set_focused_row(Some(moved_to.row));
                    if let Some(tx) = tx.as_deref_mut()
                        && moved_to.row < rows
                    {
                        let id = row_id(moved_to.row);
                        self.reveal_cell(moved_to, &id, tx);
                    }
                    let edit = (previous != value)
                        .then_some(GridCellEdit { coord: cell, previous, value });
                    outcome = Some(GridCommitOutcome { edit, moved_to });
                }
                GridEditEffect::FocusGrid { .. } => {
                    if focus_grid
                        && let Some(tx) = tx.as_deref_mut()
                    {
                        self.focus_grid(tx);
                    }
                }
                GridEditEffect::FocusEditor { .. } => {}
            }
        }
        outcome
    }

    /// Cancels the active inline edit, discards the draft in the shared [`TextEdit`] buffer, and
    /// optionally returns focus to the grid container. Returns the cancelled cell coordinate.
    pub fn cancel_edit(&mut self, focus_grid: bool, mut tx: Option<&mut Tx>) -> Option<CellCoord> {
        let effects = step_grid_edit(&mut self.phase, GridEditEvent::Cancel);
        let mut cancelled = None;
        for effect in effects {
            if let GridEditEffect::FocusGrid { cell } = effect {
                cancelled = Some(cell);
                self.editor.focused = false;
                self.editor.clear();
                if focus_grid
                    && let Some(tx) = tx.as_deref_mut()
                {
                    self.focus_grid(tx);
                }
            }
        }
        cancelled
    }

    /// Handles `on_key_preview` events on the inline cell editor while in
    /// [`GridEditPhase::Editing`]:
    ///
    /// - `Escape` cancels the edit and restores focus to the grid.
    /// - `Enter` / `Shift+Enter` validates, commits, and steps down / up one row.
    /// - `Tab` / `Shift+Tab` validates, commits, and steps to the next / previous cell (wrapping
    ///   across rows, including unmounted virtual rows).
    /// - All other keys return [`GridEditorKeyOutcome::PassToEditor`].
    #[allow(clippy::too_many_arguments)]
    pub fn handle_editor_key_preview(
        &mut self,
        ev: &KeyEvent,
        rows: usize,
        cols: usize,
        validator: Option<&dyn Fn(CellCoord, &str) -> Option<String>>,
        row_id: impl Fn(usize) -> String,
        tx: &mut Tx,
    ) -> GridEditorKeyOutcome {
        if !self.is_editing() {
            return GridEditorKeyOutcome::PassToEditor;
        }
        let plain_mods = !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.alt && !ev.mods.logo;
        if !plain_mods {
            return GridEditorKeyOutcome::PassToEditor;
        }
        match ev.key {
            Key::Escape if !ev.mods.shift => {
                self.cancel_edit(true, Some(tx));
                GridEditorKeyOutcome::Consumed
            }
            Key::Enter => {
                let after = if ev.mods.shift { GridMove::PrevRow } else { GridMove::NextRow };
                match self.commit_edit(rows, cols, after, true, validator, row_id, Some(tx)) {
                    Some(outcome) => GridEditorKeyOutcome::Committed(outcome),
                    None => GridEditorKeyOutcome::Consumed,
                }
            }
            Key::Tab => {
                let after = if ev.mods.shift { GridMove::PrevCell } else { GridMove::NextCell };
                match self.commit_edit(rows, cols, after, true, validator, row_id, Some(tx)) {
                    Some(outcome) => GridEditorKeyOutcome::Committed(outcome),
                    None => GridEditorKeyOutcome::Consumed,
                }
            }
            _ => GridEditorKeyOutcome::PassToEditor,
        }
    }

    /// Handles navigation, activation, clipboard, and clear keys when the grid container holds
    /// focus in [`GridEditPhase::Navigating`].
    #[allow(clippy::too_many_arguments)]
    pub fn handle_navigation_key(
        &mut self,
        ev: &KeyEvent,
        dir: Direction,
        rows: usize,
        cols: usize,
        page_rows: usize,
        editable: impl Fn(CellCoord) -> bool,
        value_at: impl Fn(CellCoord) -> String,
        row_id: impl Fn(usize) -> String,
        tx: &mut Tx,
    ) -> GridEditKeyAction {
        if self.is_editing() || rows == 0 || cols == 0 {
            return GridEditKeyAction::Ignored;
        }

        // Standard 2D cell navigation (Arrows, Home/End, PageUp/PageDown, Shift range extend).
        if let Some(next) = self.table.handle_cell_key(ev, dir, rows, cols, page_rows) {
            let id = row_id(next.row);
            self.reveal_cell(next, &id, tx);
            return GridEditKeyAction::Moved(next);
        }

        let no_cmd = !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.alt && !ev.mods.logo;
        let cur = self
            .table
            .active_cell()
            .map(|c| CellCoord::new(c.row.min(rows - 1), c.col.min(cols - 1)))
            .unwrap_or(CellCoord::new(0, 0));

        // Tab / Shift+Tab virtual-cell traversal wrapping across rows.
        if ev.key == Key::Tab && no_cmd {
            let next = if self.table.active_cell().is_none() {
                Some(CellCoord::new(0, 0))
            } else {
                self.table.step_cell_tab(ev.mods.shift, rows, cols)
            };
            if let Some(dest) = next {
                if self.table.active_cell() != Some(dest) {
                    self.table.cells_mut().select(dest);
                    self.table.set_focused_row(Some(dest.row));
                }
                let id = row_id(dest.row);
                self.reveal_cell(dest, &id, tx);
                return GridEditKeyAction::Moved(dest);
            }
            return GridEditKeyAction::Ignored;
        }

        // Enter / F2 begin editing on editable cells; Shift+Enter moves one row up.
        if no_cmd && ev.key == Key::Enter && ev.mods.shift {
            if let Some(dest) = step_cell_coord(cur, GridMove::PrevRow, rows, cols) {
                self.table.cells_mut().select(dest);
                self.table.set_focused_row(Some(dest.row));
                let id = row_id(dest.row);
                self.reveal_cell(dest, &id, tx);
                return GridEditKeyAction::Moved(dest);
            }
            return GridEditKeyAction::Ignored;
        }
        if no_cmd
            && !ev.mods.shift
            && matches!(ev.key, Key::Enter | Key::Function(2))
        {
            if editable(cur) {
                let initial = value_at(cur);
                let id = row_id(cur.row);
                if self.begin_edit(cur, initial, None, Some(&id), Some(tx)) {
                    return GridEditKeyAction::StartedEdit(cur);
                }
            } else if ev.key == Key::Enter
                && let Some(dest) = step_cell_coord(cur, GridMove::NextRow, rows, cols)
            {
                self.table.cells_mut().select(dest);
                self.table.set_focused_row(Some(dest.row));
                let id = row_id(dest.row);
                self.reveal_cell(dest, &id, tx);
                return GridEditKeyAction::Moved(dest);
            }
            return GridEditKeyAction::Ignored;
        }

        // Delete / Backspace clear editable cells in the current selection range.
        if no_cmd && matches!(ev.key, Key::Delete | Key::Backspace) {
            let (lo, hi) = self.selection_range().unwrap_or((cur, cur));
            return GridEditKeyAction::ClearRange(lo, hi);
        }

        // Clipboard shortcuts: Copy (Cmd/Ctrl+C), Cut (Cmd/Ctrl+X), Paste (Cmd/Ctrl+V / Shift+Insert).
        if ev.is_command('c') && !ev.mods.shift && !ev.mods.alt {
            let (lo, hi) = self.selection_range().unwrap_or((cur, cur));
            return GridEditKeyAction::CopyRange(lo, hi);
        }
        if ev.is_command('x') && !ev.mods.shift && !ev.mods.alt {
            let (lo, hi) = self.selection_range().unwrap_or((cur, cur));
            return GridEditKeyAction::CutRange(lo, hi);
        }
        if (ev.is_command('v') && !ev.mods.shift && !ev.mods.alt)
            || (ev.key == Key::Insert && ev.mods.shift && no_cmd)
        {
            return GridEditKeyAction::PasteAt {
                origin: cur,
                range: self.selection_range(),
            };
        }

        // Printable-character activation starts editing with the typed text replacing the draft.
        if no_cmd
            && let Key::Text(typed) = &ev.key
            && !typed.is_empty()
            && !typed.chars().all(char::is_control)
            && editable(cur)
        {
            let initial = value_at(cur);
            let id = row_id(cur.row);
            if self.begin_edit(cur, initial, Some(typed.clone()), Some(&id), Some(tx)) {
                return GridEditKeyAction::StartedEdit(cur);
            }
        }

        GridEditKeyAction::Ignored
    }

    /// Serializes the active selection range (or active cell) into 2D TSV text using `cell_text`.
    pub fn copy_selection_tsv(&self, cell_text: impl FnMut(CellCoord) -> String) -> Option<String> {
        let (lo, hi) = self.selection_range()?;
        Some(format_tsv_range(lo, hi, cell_text))
    }

    /// Computes atomic [`GridCellEdit`] updates for pasting `tsv` into the current selection
    /// (filtering out non-editable cells and unchanged values).
    pub fn plan_paste_edits(
        &self,
        rows: usize,
        cols: usize,
        tsv: &str,
        editable: impl Fn(CellCoord) -> bool,
        mut current_value: impl FnMut(CellCoord) -> String,
    ) -> Vec<GridCellEdit> {
        let origin = self.active_cell().unwrap_or(CellCoord::new(0, 0));
        plan_tsv_paste_in_range(origin, self.selection_range(), rows, cols, tsv)
            .into_iter()
            .filter(|(coord, _)| editable(*coord))
            .filter_map(|(coord, value)| {
                let previous = current_value(coord);
                (previous != value).then_some(GridCellEdit { coord, previous, value })
            })
            .collect()
    }

    /// Computes atomic [`GridCellEdit`] updates that clear every non-empty editable cell in the
    /// inclusive range `(lo, hi)`.
    pub fn plan_clear_edits(
        lo: CellCoord,
        hi: CellCoord,
        editable: impl Fn(CellCoord) -> bool,
        mut current_value: impl FnMut(CellCoord) -> String,
    ) -> Vec<GridCellEdit> {
        let r_lo = lo.row.min(hi.row);
        let r_hi = lo.row.max(hi.row);
        let c_lo = lo.col.min(hi.col);
        let c_hi = lo.col.max(hi.col);
        let mut out = Vec::new();
        for r in r_lo..=r_hi {
            for c in c_lo..=c_hi {
                let coord = CellCoord::new(r, c);
                if !editable(coord) {
                    continue;
                }
                let previous = current_value(coord);
                if !previous.is_empty() {
                    out.push(GridCellEdit { coord, previous, value: String::new() });
                }
            }
        }
        out
    }
}