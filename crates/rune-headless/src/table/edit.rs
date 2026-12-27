//! Headless editable-grid state controller ([`GridEditState`]): single active-cell [`TextEdit`]
//! buffer (`O(1)` memory across virtualized grids), validation hooks, virtual-cell
//! `Tab`/`Shift+Tab` and `Enter`/`Shift+Enter` traversal, and atomic commit/clipboard planning.

use rune::{Direction, Key, KeyEvent, TextEdit, Tx};

use super::machine::{
    GridCellEdit, GridCommitOutcome, GridEditEffect, GridEditEvent, GridEditPhase, GridMove,
    step_cell_coord, step_grid_edit,
};
use super::state::TableState;
use super::tsv::{format_tsv_range, plan_tsv_paste_in_range};
use super::{CellCoord, CellSelection, table_cell_key, table_row_key};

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

    /// Intersects [`Self::selection_range`] with `0..rows × 0..cols`, returning `None` when the
    /// grid is empty or when all selected rows/columns lie outside the current bounds.
    pub fn clamped_selection_range(
        &self,
        rows: usize,
        cols: usize,
    ) -> Option<(CellCoord, CellCoord)> {
        let (a, b) = self.selection_range()?;
        intersect_cell_range(a, b, rows, cols)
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
    #[inline]
    pub fn begin_edit(
        &mut self,
        cell: CellCoord,
        initial: impl Into<String>,
        replace_with: Option<String>,
        row_id: Option<&str>,
        tx: Option<&mut Tx>,
    ) -> bool {
        self.begin_edit_inner(cell, initial.into(), replace_with, row_id, tx)
    }

    #[inline(never)]
    fn begin_edit_inner(&mut self, cell: CellCoord, initial: String, replace_with: Option<String>, row_id: Option<&str>, mut tx: Option<&mut Tx>) -> bool {
        let effects = step_grid_edit(
            &mut self.phase,
            GridEditEvent::Begin { cell, initial, replace_with },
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
    #[inline]
    pub fn validate_draft(
        &mut self,
        validator: impl FnOnce(CellCoord, &str) -> Option<String>,
    ) -> bool {
        let mut validator = Some(validator);
        self.validate_draft_inner(&mut |cell, text: &str| validator.take().and_then(|f| f(cell, text)))
    }

    #[inline(never)]
    fn validate_draft_inner(&mut self, validator: &mut dyn FnMut(CellCoord, &str) -> Option<String>) -> bool {
        let Some(cell) = self.editing_cell() else {
            return true;
        };
        let err = validator(cell, &self.editor.text);
        let ok = err.is_none();
        let effects = step_grid_edit(&mut self.phase, GridEditEvent::SetValidation(err));
        debug_assert!(effects.is_empty());
        ok
    }

    /// Validates (when `validator` is `Some`) and commits the active inline edit, moving the
    /// active cell by `after` within `rows × cols`.
    ///
    /// Returns `None` if not editing or if validation fails (staying in
    /// [`GridEditPhase::Editing`] with the error preserved). On success, clears the shared
    /// [`TextEdit`] buffer, updates the active cell, reveals the destination cell via
    /// [`Tx::scroll_into_view_in`], and optionally restores focus to the grid container.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub fn commit_edit(
        &mut self,
        rows: usize,
        cols: usize,
        after: GridMove,
        focus_grid: bool,
        validator: Option<&dyn Fn(CellCoord, &str) -> Option<String>>,
        row_id: impl Fn(usize) -> String,
        tx: Option<&mut Tx>,
    ) -> Option<GridCommitOutcome> {
        self.commit_edit_inner(GridCommitArgs { rows, cols, after, focus_grid, validator, row_id: &row_id }, tx)
    }

    #[inline(never)]
    fn commit_edit_inner(&mut self, args: GridCommitArgs<'_>, mut tx: Option<&mut Tx>) -> Option<GridCommitOutcome> {
        let GridCommitArgs { rows, cols, after, focus_grid, validator, row_id } = args;
        let cell = self.editing_cell()?;
        if let Some(v) = validator {
            let err = v(cell, &self.editor.text);
            let effects = step_grid_edit(&mut self.phase, GridEditEvent::SetValidation(err));
            debug_assert!(effects.is_empty());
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
    /// - While an IME composition is active (`TextEdit::is_composing`), all keys return
    ///   [`GridEditorKeyOutcome::PassToEditor`].
    /// - All other keys return [`GridEditorKeyOutcome::PassToEditor`].
    #[inline]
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
        self.handle_editor_key_preview_inner(ev, rows, cols, validator, &row_id, tx)
    }

    #[inline(never)]
    fn handle_editor_key_preview_inner(&mut self, ev: &KeyEvent, rows: usize, cols: usize, validator: Option<&dyn Fn(CellCoord, &str) -> Option<String>>, row_id: &dyn Fn(usize) -> String, tx: &mut Tx) -> GridEditorKeyOutcome {
        if !self.is_editing() || self.editor.is_composing() {
            return GridEditorKeyOutcome::PassToEditor;
        }
        let plain_mods = !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.alt && !ev.mods.logo;
        if !plain_mods {
            return GridEditorKeyOutcome::PassToEditor;
        }
        let after = match ev.key {
            Key::Escape if !ev.mods.shift => {
                self.cancel_edit(true, Some(tx));
                return GridEditorKeyOutcome::Consumed;
            }
            Key::Enter if ev.mods.shift => GridMove::PrevRow,
            Key::Enter => GridMove::NextRow,
            Key::Tab if ev.mods.shift => GridMove::PrevCell,
            Key::Tab => GridMove::NextCell,
            _ => return GridEditorKeyOutcome::PassToEditor,
        };
        let args = GridCommitArgs { rows, cols, after, focus_grid: true, validator, row_id };
        match self.commit_edit_inner(args, Some(tx)) {
            Some(outcome) => GridEditorKeyOutcome::Committed(outcome),
            None => GridEditorKeyOutcome::Consumed,
        }
    }

    /// Handles navigation, activation, clipboard, and clear keys when the grid container holds
    /// focus in [`GridEditPhase::Navigating`].
    #[inline]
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
        let args = GridNavArgs { dir, rows, cols, page_rows, editable: &editable, value_at: &value_at, row_id: &row_id };
        self.handle_navigation_key_inner(ev, args, tx)
    }

    #[inline(never)]
    fn handle_navigation_key_inner(&mut self, ev: &KeyEvent, args: GridNavArgs<'_>, tx: &mut Tx) -> GridEditKeyAction {
        let GridNavArgs { dir, rows, cols, page_rows, editable, value_at, row_id } = args;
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
                if self.begin_edit_inner(cur, initial, None, Some(&id), Some(tx)) {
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

        let target_range = if self.selection_range().is_some() {
            self.clamped_selection_range(rows, cols)
        } else {
            Some((cur, cur))
        };

        // Clipboard shortcuts: Copy (Cmd/Ctrl+C / Ctrl+Insert), Cut (Cmd/Ctrl+X / Shift+Delete),
        // Paste (Cmd/Ctrl+V / Shift+Insert). Checked before Delete so Shift+Delete cuts off macOS.
        let ext_mod = { let ms = tx.key_modifier_state(); ms.hyper() || ms.xkb_meta() };
        if (ev.is_command('c') && !ev.mods.shift && !ev.mods.alt)
            || (!ext_mod && ev.edit_command_on(tx.key_platform()) == Some('c'))
        {
            return match target_range {
                Some((lo, hi)) => GridEditKeyAction::CopyRange(lo, hi),
                None => GridEditKeyAction::Ignored,
            };
        }
        if (ev.is_command('x') && !ev.mods.shift && !ev.mods.alt)
            || (!ext_mod && ev.edit_command_on(tx.key_platform()) == Some('x'))
        {
            return match target_range {
                Some((lo, hi)) => GridEditKeyAction::CutRange(lo, hi),
                None => GridEditKeyAction::Ignored,
            };
        }

        if (ev.is_command('v') && !ev.mods.shift && !ev.mods.alt)
            || (ev.key == Key::Insert && ev.mods.shift && no_cmd)
        {
            return match target_range {
                Some((lo, hi)) => GridEditKeyAction::PasteAt {
                    origin: lo,
                    range: Some((lo, hi)),
                },
                None => GridEditKeyAction::Ignored,
            };
        }

        // Delete / Backspace clear editable cells in the intersected selection range.
        if no_cmd && matches!(ev.key, Key::Delete | Key::Backspace) {
            return match target_range {
                Some((lo, hi)) => GridEditKeyAction::ClearRange(lo, hi),
                None => GridEditKeyAction::Ignored,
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
            if self.begin_edit_inner(cur, initial, Some(typed.clone()), Some(&id), Some(tx)) {
                return GridEditKeyAction::StartedEdit(cur);
            }
        }

        GridEditKeyAction::Ignored
    }

    /// Serializes the active selection range intersected with `0..rows × 0..cols` into 2D TSV text
    /// using `cell_text`. Returns `None` when no selection exists or the selected rows/columns lie
    /// completely outside the current grid bounds.
    #[inline]
    pub fn copy_selection_tsv(
        &self,
        rows: usize,
        cols: usize,
        mut cell_text: impl FnMut(CellCoord) -> String,
    ) -> Option<String> {
        self.copy_selection_tsv_inner(rows, cols, &mut cell_text)
    }

    #[inline(never)]
    fn copy_selection_tsv_inner(&self, rows: usize, cols: usize, cell_text: &mut dyn FnMut(CellCoord) -> String) -> Option<String> {
        let (lo, hi) = self.clamped_selection_range(rows, cols)?;
        Some(format_tsv_range(lo, hi, cell_text))
    }

    /// Computes atomic [`GridCellEdit`] updates for pasting `tsv` into the current selection
    /// intersected with `0..rows × 0..cols` (filtering out non-editable cells and unchanged values).
    #[inline]
    pub fn plan_paste_edits(
        &self,
        rows: usize,
        cols: usize,
        tsv: &str,
        editable: impl Fn(CellCoord) -> bool,
        mut current_value: impl FnMut(CellCoord) -> String,
    ) -> Vec<GridCellEdit> {
        self.plan_paste_edits_inner(rows, cols, tsv, &editable, &mut current_value)
    }

    #[inline(never)]
    fn plan_paste_edits_inner(&self, rows: usize, cols: usize, tsv: &str, editable: &dyn Fn(CellCoord) -> bool, current_value: &mut dyn FnMut(CellCoord) -> String) -> Vec<GridCellEdit> {
        let origin = self.active_cell().unwrap_or(CellCoord::new(0, 0));
        Self::plan_paste_edits_at_inner(origin, self.selection_range(), rows, cols, tsv, editable, current_value)
    }

    /// Computes atomic [`GridCellEdit`] updates for pasting `tsv` at explicit captured `origin`
    /// and optional inclusive `range` coordinates intersected with `0..rows × 0..cols`, discarding
    /// the paste as a no-op when the target rows/columns have been deleted.
    #[inline]
    pub fn plan_paste_edits_at(
        origin: CellCoord,
        range: Option<(CellCoord, CellCoord)>,
        rows: usize,
        cols: usize,
        tsv: &str,
        editable: impl Fn(CellCoord) -> bool,
        mut current_value: impl FnMut(CellCoord) -> String,
    ) -> Vec<GridCellEdit> {
        Self::plan_paste_edits_at_inner(origin, range, rows, cols, tsv, &editable, &mut current_value)
    }

    #[inline(never)]
    fn plan_paste_edits_at_inner(origin: CellCoord, range: Option<(CellCoord, CellCoord)>, rows: usize, cols: usize, tsv: &str, editable: &dyn Fn(CellCoord) -> bool, current_value: &mut dyn FnMut(CellCoord) -> String) -> Vec<GridCellEdit> {
        if rows == 0 || cols == 0 {
            return Vec::new();
        }
        let (anchor, intersected_range) = match range {
            Some((a, b)) => {
                let Some((lo, hi)) = intersect_cell_range(a, b, rows, cols) else {
                    return Vec::new();
                };
                (lo, Some((lo, hi)))
            }
            None => {
                if origin.row >= rows || origin.col >= cols {
                    return Vec::new();
                }
                (origin, None)
            }
        };
        plan_tsv_paste_in_range(anchor, intersected_range, rows, cols, tsv)
            .into_iter()
            .filter(|(coord, _)| editable(*coord))
            .filter_map(|(coord, value)| {
                let previous = current_value(coord);
                (previous != value).then_some(GridCellEdit { coord, previous, value })
            })
            .collect()
    }

    /// Computes atomic [`GridCellEdit`] updates that clear every non-empty editable cell in the
    /// intersection of `(lo, hi)` with `0..rows × 0..cols` (returning empty when disjoint).
    #[inline]
    pub fn plan_clear_edits(
        lo: CellCoord,
        hi: CellCoord,
        rows: usize,
        cols: usize,
        editable: impl Fn(CellCoord) -> bool,
        mut current_value: impl FnMut(CellCoord) -> String,
    ) -> Vec<GridCellEdit> {
        Self::plan_clear_edits_inner(lo, hi, rows, cols, &editable, &mut current_value)
    }

    #[inline(never)]
    fn plan_clear_edits_inner(lo: CellCoord, hi: CellCoord, rows: usize, cols: usize, editable: &dyn Fn(CellCoord) -> bool, current_value: &mut dyn FnMut(CellCoord) -> String) -> Vec<GridCellEdit> {
        let Some((lo, hi)) = intersect_cell_range(lo, hi, rows, cols) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for r in lo.row..=hi.row {
            for c in lo.col..=hi.col {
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

struct GridCommitArgs<'a> {
    rows: usize,
    cols: usize,
    after: GridMove,
    focus_grid: bool,
    validator: Option<&'a dyn Fn(CellCoord, &str) -> Option<String>>,
    row_id: &'a dyn Fn(usize) -> String,
}

struct GridNavArgs<'a> {
    dir: Direction,
    rows: usize,
    cols: usize,
    page_rows: usize,
    editable: &'a dyn Fn(CellCoord) -> bool,
    value_at: &'a dyn Fn(CellCoord) -> String,
    row_id: &'a dyn Fn(usize) -> String,
}

/// Intersects inclusive cell rectangle `a..=b` with `0..rows × 0..cols`, returning `None` when
/// the grid is empty or the rectangle lies completely outside the current bounds.
fn intersect_cell_range(
    a: CellCoord,
    b: CellCoord,
    rows: usize,
    cols: usize,
) -> Option<(CellCoord, CellCoord)> {
    if rows == 0 || cols == 0 {
        return None;
    }
    let r_lo = a.row.min(b.row);
    let c_lo = a.col.min(b.col);
    if r_lo >= rows || c_lo >= cols {
        return None;
    }
    let r_hi = a.row.max(b.row).min(rows - 1);
    let c_hi = a.col.max(b.col).min(cols - 1);
    Some((CellCoord::new(r_lo, c_lo), CellCoord::new(r_hi, c_hi)))
}