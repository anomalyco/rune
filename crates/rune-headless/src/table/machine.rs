//! Pure [`rune::machine`] editing lifecycle transitions and cell-step geometry for
//! [`GridEditState`](super::GridEditState).

use rune::machine::Effects;

use super::CellCoord;

/// Explicit editing lifecycle phase for [`GridEditState`](super::GridEditState).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum GridEditPhase {
    /// Navigating cells while the grid container holds keyboard focus (`aria-activedescendant`
    /// points at the active cell).
    #[default]
    Navigating,
    /// Inline-editing one active cell in the shared [`rune::TextEdit`] buffer.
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

/// Result of a valid [`GridEditState::commit_edit`](super::GridEditState::commit_edit) transition.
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
    /// Seed the single shared [`rune::TextEdit`] buffer and focus the inline cell editor.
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