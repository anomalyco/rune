//! Rendering and interactive wiring for [`EditableGrid`], layered over [`rune_headless::table`].

use std::rc::Rc;

use rune::{Cursor, Direction, El, Key, KeyEvent, StateRef, Tx, col, row};
use rune_headless::table::{
    Table as HeadlessTable, TableRole, aria_cell_selected, format_tsv_range,
};

use super::view::{
    CellTextFn, CommitBatchFn, CommitCellFn, EditableFn, EditableGrid, GetFn, GetMutFn, LenFn,
    RowIdFn, SelectFn, ValidateFn, dispatch_commit_batch, dispatch_commit_single,
};
use super::{
    CellCoord, EditableGridStyle, GridColumn, GridCommitKind, GridCommitOutcome, GridEditKeyAction,
    GridEditState, GridMove, step_cell_coord,
};
use crate::containers::table::render::{HeaderSortTokens, justify_cell, render_cell_content, render_header_title};
use crate::containers::table::Cell;
use crate::{Kit, TextInput};

struct EditorHooks<S> {
    vis_cols: Rc<[GridColumn]>,
    get: GetFn<S>,
    get_mut: GetMutFn<S>,
    len: LenFn<S>,
    row_id: RowIdFn<S>,
    validate: Option<ValidateFn<S>>,
    on_commit_cell: Option<CommitCellFn<S>>,
    on_commit_batch: Option<CommitBatchFn<S>>,
    on_select: Option<SelectFn<S>>,
}

impl<S> Clone for EditorHooks<S> {
    fn clone(&self) -> Self {
        Self {
            vis_cols: Rc::clone(&self.vis_cols),
            get: Rc::clone(&self.get),
            get_mut: Rc::clone(&self.get_mut),
            len: Rc::clone(&self.len),
            row_id: Rc::clone(&self.row_id),
            validate: self.validate.clone(),
            on_commit_cell: self.on_commit_cell.clone(),
            on_commit_batch: self.on_commit_batch.clone(),
            on_select: self.on_select.clone(),
        }
    }
}

fn cell_display_el(col: &GridColumn, cell: Cell, style: &EditableGridStyle) -> El {
    render_cell_content(
        col.alignment(),
        cell,
        style.font,
        style.mono,
        style.text,
        style.muted,
        false,
        rune::Color::TRANSPARENT,
    )
}

fn is_cell_editable<S>(
    s: &S,
    vis_cols: &[GridColumn],
    coord: CellCoord,
    editable_fn: &Option<EditableFn<S>>,
) -> bool {
    let Some(col) = vis_cols.get(coord.col) else {
        return false;
    };
    col.is_editable() && editable_fn.as_ref().is_none_or(|f| f(s, coord, col.id()))
}

fn read_cell_text<S>(
    s: &S,
    vis_cols: &[GridColumn],
    coord: CellCoord,
    cell_text: &Option<CellTextFn<S>>,
) -> String {
    vis_cols
        .get(coord.col)
        .and_then(|col| cell_text.as_ref().map(|f| f(s, coord.row, col.id())))
        .unwrap_or_default()
}

/// Pre-reads validation and the destination row id under a shared borrow so user callbacks observe
/// intact [`GridEditState`] (and panics cannot leave it wiped) before applying the commit in place.
fn commit_active_edit<S>(
    s: &mut S,
    after: GridMove,
    focus_grid: bool,
    hooks: &EditorHooks<S>,
    tx: Option<&mut Tx>,
) -> Option<GridCommitOutcome> {
    let (rows, cols, validated, dest_row_id) = {
        let s_ref: &S = s;
        let st = (hooks.get)(s_ref);
        let cell = st.editing_cell()?;
        let rows = (hooks.len)(s_ref);
        let cols = hooks.vis_cols.len();
        let validated = hooks.validate.as_ref().map(|v| {
            let cid = hooks.vis_cols.get(cell.col).map_or("", GridColumn::id);
            v(s_ref, cell, cid, &st.editor().text)
        });
        let will_commit = match &validated {
            Some(err) => err.is_none(),
            None => st.validation_error().is_none(),
        };
        let moved_to = step_cell_coord(cell, after, rows, cols).unwrap_or(cell);
        let dest_row_id = (will_commit && tx.is_some() && moved_to.row < rows)
            .then(|| (hooks.row_id)(s_ref, moved_to.row).into_owned());
        (rows, cols, validated, dest_row_id)
    };
    let st = (hooks.get_mut)(s);
    if let Some(err) = validated
        && !st.validate_draft(|_, _| err)
    {
        return None;
    }
    let dest_row_id = std::cell::Cell::new(dest_row_id);
    st.commit_edit(rows, cols, after, focus_grid, None, |_| dest_row_id.take().unwrap_or_default(), tx)
}

fn handle_editor_preview_key<S>(
    s: &mut S,
    coord: CellCoord,
    ev: &KeyEvent,
    hooks: &EditorHooks<S>,
    tx: &mut Tx,
) -> bool {
    let st = (hooks.get)(s);
    let plain_mods = !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.alt && !ev.mods.logo;
    if st.editor().is_composing() || !plain_mods || st.editing_cell() != Some(coord) {
        return false;
    }
    let after = match ev.key {
        Key::Escape if !ev.mods.shift => {
            (hooks.get_mut)(s).cancel_edit(true, Some(tx));
            return true;
        }
        Key::Enter if ev.mods.shift => GridMove::PrevRow,
        Key::Enter => GridMove::NextRow,
        Key::Tab if ev.mods.shift => GridMove::PrevCell,
        Key::Tab => GridMove::NextCell,
        _ => return false,
    };
    if let Some(out) = commit_active_edit(s, after, true, hooks, Some(tx)) {
        if let Some(edit) = out.edit {
            dispatch_commit_single(s, edit, &hooks.on_commit_cell, &hooks.on_commit_batch, tx);
        }
        let (rows, cols) = ((hooks.len)(s), hooks.vis_cols.len());
        clamp_selection((hooks.get_mut)(s), rows, cols);
        if out.moved_to != coord
            && out.moved_to.row < rows
            && out.moved_to.col < cols
            && let Some(sel) = &hooks.on_select
        {
            sel(s, out.moved_to, tx);
        }
    }
    true
}

fn commit_on_editor_leave<S>(s: &mut S, coord: CellCoord, hooks: &EditorHooks<S>, tx: &mut Tx) {
    if (hooks.get)(s).editing_cell() != Some(coord) {
        tx.live_only();
        return;
    }
    if let Some(out) = commit_active_edit(s, GridMove::Stay, false, hooks, Some(tx))
        && let Some(edit) = out.edit
    {
        dispatch_commit_single(s, edit, &hooks.on_commit_cell, &hooks.on_commit_batch, tx);
    }
}

fn clamp_selection(st: &mut GridEditState, rows: usize, cols: usize) {
    let tbl = st.table_mut();
    if rows == 0 || cols == 0 {
        tbl.clear_cell_selection();
        tbl.set_focused_row(None);
        return;
    }
    let clamp = |c: CellCoord| CellCoord::new(c.row.min(rows - 1), c.col.min(cols - 1));
    let cells = tbl.cells_mut();
    cells.active = cells.active.map(clamp);
    cells.anchor = cells.anchor.map(clamp);
    if tbl.focused_row().is_some_and(|r| r >= rows) {
        tbl.set_focused_row(Some(rows - 1));
    }
}

fn restore_invalid_editor_focus(st: &mut GridEditState, editing_coord: CellCoord, tx: &mut Tx) {
    st.table_mut().cells_mut().select(editing_coord);
    st.table_mut().set_focused_row(Some(editing_coord.row));
    st.focus_editor(tx);
}

/// Validates and commits any active edit on a different cell before switching to `target`.
/// Returns `true` when switching may proceed (no prior edit or prior edit committed cleanly), or
/// `false` when validation rejected the commit (keeping focus on the invalid editor).
fn commit_before_cell_switch<S>(
    s: &mut S,
    target: CellCoord,
    preserve_clicked_selection: bool,
    hooks: &EditorHooks<S>,
    tx: &mut Tx,
) -> bool {
    let (editing_coord, clicked_selection) = {
        let st = (hooks.get)(s);
        let Some(editing_coord) = st.editing_cell() else {
            return true;
        };
        if editing_coord == target {
            return true;
        }
        (editing_coord, *st.cells())
    };
    if let Some(out) = commit_active_edit(s, GridMove::Stay, false, hooks, None) {
        if preserve_clicked_selection {
            let (rows, cols) = ((hooks.len)(s), hooks.vis_cols.len());
            let st = (hooks.get_mut)(s);
            if target.row < rows && target.col < cols {
                *st.table_mut().cells_mut() = clicked_selection;
                st.table_mut().set_focused_row(Some(target.row));
            }
            clamp_selection(st, rows, cols);
        }
        if let Some(edit) = out.edit {
            dispatch_commit_single(s, edit, &hooks.on_commit_cell, &hooks.on_commit_batch, tx);
            let (rows, cols) = ((hooks.len)(s), hooks.vis_cols.len());
            clamp_selection((hooks.get_mut)(s), rows, cols);
        }
        true
    } else {
        restore_invalid_editor_focus((hooks.get_mut)(s), editing_coord, tx);
        false
    }
}

/// Validates and commits any active edit against pre-sort row indices before sorting.
/// Returns `true` when sorting may proceed (no active edit or valid draft committed cleanly), or
/// `false` when validation rejected the commit (re-selecting and re-focusing the invalid editor).
fn commit_before_sort<S>(s: &mut S, hooks: &EditorHooks<S>, tx: &mut Tx) -> bool {
    let Some(editing_coord) = (hooks.get)(s).editing_cell() else {
        return true;
    };
    if let Some(out) = commit_active_edit(s, GridMove::Stay, false, hooks, None) {
        if let Some(edit) = out.edit {
            dispatch_commit_single(s, edit, &hooks.on_commit_cell, &hooks.on_commit_batch, tx);
        }
        true
    } else {
        restore_invalid_editor_focus((hooks.get_mut)(s), editing_coord, tx);
        false
    }
}

struct NavInputs {
    can_edit: bool,
    initial: Option<String>,
    row_id: Option<String>,
}

/// Pre-reads the inputs [`GridEditState::handle_navigation_key`] will query under a shared borrow
/// so user callbacks observe intact [`GridEditState`] without a `std::mem::take` window.
fn prefetch_nav_inputs<S>(
    s: &S,
    st: &GridEditState,
    ev: &KeyEvent,
    dir: Direction,
    rows: usize,
    cols: usize,
    page_rows: usize,
    hooks: &EditorHooks<S>,
    cell_text: &Option<CellTextFn<S>>,
    editable_fn: &Option<EditableFn<S>>,
) -> NavInputs {
    let mut out = NavInputs { can_edit: false, initial: None, row_id: None };
    let mut preview = *st.cells();
    if let Some(next) = preview.handle_key(ev, dir, rows, cols, page_rows) {
        out.row_id = Some((hooks.row_id)(s, next.row).into_owned());
        return out;
    }
    let no_cmd = !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.alt && !ev.mods.logo;
    if !no_cmd {
        return out;
    }
    let cur = st
        .active_cell()
        .map(|c| CellCoord::new(c.row.min(rows - 1), c.col.min(cols - 1)))
        .unwrap_or(CellCoord::new(0, 0));
    if ev.key == Key::Tab {
        let next = if st.active_cell().is_none() {
            Some(CellCoord::new(0, 0))
        } else {
            let mv = if ev.mods.shift { GridMove::PrevCell } else { GridMove::NextCell };
            step_cell_coord(cur, mv, rows, cols)
        };
        out.row_id = next.map(|d| (hooks.row_id)(s, d.row).into_owned());
    } else if ev.key == Key::Enter && ev.mods.shift {
        out.row_id = step_cell_coord(cur, GridMove::PrevRow, rows, cols)
            .map(|d| (hooks.row_id)(s, d.row).into_owned());
    } else if !ev.mods.shift && matches!(ev.key, Key::Enter | Key::Function(2)) {
        out.can_edit = is_cell_editable(s, &hooks.vis_cols, cur, editable_fn);
        if out.can_edit {
            out.initial = Some(read_cell_text(s, &hooks.vis_cols, cur, cell_text));
            out.row_id = Some((hooks.row_id)(s, cur.row).into_owned());
        } else if ev.key == Key::Enter {
            out.row_id = step_cell_coord(cur, GridMove::NextRow, rows, cols)
                .map(|d| (hooks.row_id)(s, d.row).into_owned());
        }
    } else if let Key::Text(typed) = &ev.key
        && !typed.is_empty()
        && !typed.chars().all(char::is_control)
    {
        out.can_edit = is_cell_editable(s, &hooks.vis_cols, cur, editable_fn);
        if out.can_edit {
            out.initial = Some(read_cell_text(s, &hooks.vis_cols, cur, cell_text));
            out.row_id = Some((hooks.row_id)(s, cur.row).into_owned());
        }
    }
    out
}

fn handle_grid_key<S: 'static>(
    s: &mut S,
    ev: &KeyEvent,
    hooks: &EditorHooks<S>,
    cell_text: &Option<CellTextFn<S>>,
    editable_fn: &Option<EditableFn<S>>,
    page_rows: usize,
    tx: &mut Tx,
) -> bool {
    let dir = tx.key_direction();
    let (rows, cols, nav) = {
        let s_ref: &S = s;
        let st = (hooks.get)(s_ref);
        let rows = (hooks.len)(s_ref);
        let cols = hooks.vis_cols.len();
        if st.is_editing() || rows == 0 || cols == 0 {
            return false;
        }
        let nav = prefetch_nav_inputs(
            s_ref, st, ev, dir, rows, cols, page_rows, hooks, cell_text, editable_fn,
        );
        (rows, cols, nav)
    };
    let initial = std::cell::Cell::new(nav.initial);
    let row_id = std::cell::Cell::new(nav.row_id);
    let action = (hooks.get_mut)(s).handle_navigation_key(
        ev, dir, rows, cols, page_rows,
        |_| nav.can_edit,
        |_| initial.take().unwrap_or_default(),
        |_| row_id.take().unwrap_or_default(),
        tx,
    );
    match action {
        GridEditKeyAction::Ignored => false,
        GridEditKeyAction::Moved(dest) => {
            if let Some(sel) = &hooks.on_select {
                sel(s, dest, tx);
            }
            true
        }
        GridEditKeyAction::StartedEdit(_) => true,
        GridEditKeyAction::CopyRange(lo, hi) => {
            let s_ref: &S = s;
            let tsv = format_tsv_range(lo, hi, |c| read_cell_text(s_ref, &hooks.vis_cols, c, cell_text));
            tx.copy(tsv);
            true
        }
        GridEditKeyAction::CutRange(lo, hi) | GridEditKeyAction::ClearRange(lo, hi) => {
            let copy = matches!(action, GridEditKeyAction::CutRange(..));
            let (tsv, edits) = {
                let s_ref: &S = s;
                let tsv = copy.then(|| {
                    format_tsv_range(lo, hi, |c| read_cell_text(s_ref, &hooks.vis_cols, c, cell_text))
                });
                let edits = GridEditState::plan_clear_edits(
                    lo, hi, rows, cols,
                    |c| is_cell_editable(s_ref, &hooks.vis_cols, c, editable_fn),
                    |c| read_cell_text(s_ref, &hooks.vis_cols, c, cell_text),
                );
                (tsv, edits)
            };
            if let Some(tsv) = tsv {
                tx.copy(tsv);
            }
            dispatch_commit_batch(s, edits, GridCommitKind::Clear, &hooks.on_commit_cell, &hooks.on_commit_batch, tx);
            true
        }
        GridEditKeyAction::PasteAt { origin, range } => {
            let paste_hooks = hooks.clone();
            let text_p = cell_text.clone();
            let edit_p = editable_fn.clone();
            tx.read_clipboard(move |s: &mut S, content, tx| {
                let edits = {
                    let s_ref: &S = s;
                    GridEditState::plan_paste_edits_at(
                        origin, range, (paste_hooks.len)(s_ref), paste_hooks.vis_cols.len(), content.text(),
                        |c| is_cell_editable(s_ref, &paste_hooks.vis_cols, c, &edit_p),
                        |c| read_cell_text(s_ref, &paste_hooks.vis_cols, c, &text_p),
                    )
                };
                dispatch_commit_batch(
                    s, edits, GridCommitKind::Paste, &paste_hooks.on_commit_cell, &paste_hooks.on_commit_batch, tx,
                );
            });
            true
        }
    }
}

fn build_inline_editor<S: 'static>(
    st: &GridEditState,
    coord: CellCoord,
    col: &GridColumn,
    row_index_1based: usize,
    style: EditableGridStyle,
    kit: &Kit,
    hooks: EditorHooks<S>,
) -> El {
    let validation_err = st.validation_error().map(str::to_owned);
    let editor_key = st.editor_key();
    let col_id_for_change = col.id().to_owned();

    let mut input = TextInput::new(st.editor())
        .plain()
        .width(None)
        .height((style.row_height - 2.0).max(1.0))
        .text_style(style.font)
        .label(format!("{}, row {row_index_1based}", col.accessible_label()))
        .placeholder(col.placeholder_text())
        .invalid(validation_err.is_some());
    if let Some(err) = validation_err {
        input = input.description(err);
    }

    let get_mut_edit = Rc::clone(&hooks.get_mut);
    input = input.on_edit(move |s: &mut S| get_mut_edit(s).editor_mut());

    if let Some(val_fn) = hooks.validate.clone() {
        let get_chg = Rc::clone(&hooks.get);
        let get_mut_chg = Rc::clone(&hooks.get_mut);
        input = input.on_change(move |s: &mut S, _| {
            let err = {
                let s_ref: &S = s;
                let st = get_chg(s_ref);
                if st.editing_cell() != Some(coord) {
                    return;
                }
                val_fn(s_ref, coord, &col_id_for_change, &st.editor().text)
            };
            get_mut_chg(s).validate_draft(|_, _| err);
        });
    }

    let kp_hooks = hooks.clone();
    input = input.on_key_preview(move |s: &mut S, ev: &KeyEvent, tx: &mut Tx| {
        handle_editor_preview_key(s, coord, ev, &kp_hooks, tx)
    });

    input = input.on_blur(move |s: &mut S, tx: &mut Tx| {
        commit_on_editor_leave(s, coord, &hooks, tx);
    });

    input.build(kit).key(editor_key)
}

/// Wraps a caller-supplied custom cell editor so `Tx::focus_in`, `Escape` cancel, `Enter`/`Tab`
/// commit & traversal, and focus-leave commit work identically to the built-in plain `TextInput`.
fn wrap_custom_editor<S: 'static>(
    editor_key: String,
    coord: CellCoord,
    custom_el: El,
    hooks: EditorHooks<S>,
) -> El {
    let kp_hooks = hooks.clone();
    row()
        .key(editor_key)
        .w_full()
        .h_full()
        .center_y()
        .child(custom_el)
        .on_key_preview(move |s: &mut S, ev: &KeyEvent, tx: &mut Tx| {
            handle_editor_preview_key(s, coord, ev, &kp_hooks, tx)
        })
        .on_focus_within_change(move |s: &mut S, within, tx: &mut Tx| {
            if within {
                tx.live_only();
            } else {
                commit_on_editor_leave(s, coord, &hooks, tx);
            }
        })
}

pub(super) fn build_editable_grid<S: 'static>(grid: EditableGrid<S>, state: &S, k: &Kit) -> El {
    let style = grid.style.unwrap_or_else(|| EditableGridStyle::from_kit(k));
    let snapshot = (grid.get)(state);
    let sort_tokens = HeaderSortTokens::from_kit(k);
    // Only clone `Kit` when an inline editor is actively mounted (needed by `TextInput::build`
    // and caller-supplied `cell_editor` callbacks); idle/scrolling frames pay 0 `Kit` clones.
    let edit_kit: Option<Rc<Kit>> = snapshot.editing_cell().map(|_| Rc::new(k.clone()));
    let fallback_dark = k.dark;
    let grid_key = snapshot.grid_key().to_owned();
    let row_count = (grid.len)(state);

    let declared_ids: Vec<&str> = grid.columns.iter().map(GridColumn::id).collect();
    let vis_indices = snapshot.table().visible_column_indices(&declared_ids);
    let vis_cols: Rc<[GridColumn]> = Rc::from(
        vis_indices.iter().map(|&idx| grid.columns[idx].clone()).collect::<Vec<_>>(),
    );
    let col_specs: Vec<_> = grid.columns.iter().map(|c| c.to_spec().sortable(false)).collect();
    let vis_col_count = vis_cols.len();

    let hooks = EditorHooks {
        vis_cols: Rc::clone(&vis_cols),
        get: Rc::clone(&grid.get),
        get_mut: Rc::clone(&grid.get_mut),
        len: Rc::clone(&grid.len),
        row_id: Rc::clone(&grid.row_id),
        validate: grid.validate.clone(),
        on_commit_cell: grid.on_commit_cell.clone(),
        on_commit_batch: grid.on_commit_batch.clone(),
        on_select: grid.on_select.clone(),
    };

    let mut headless = HeadlessTable::new(grid_key)
        .role(TableRole::Grid)
        .columns(col_specs)
        .row_count(row_count)
        .estimated_row_height(style.row_height)
        .show_header(grid.show_header)
        .page_rows(grid.page_rows)
        .version(grid.version)
        .container(
            col()
                .w_full()
                .min_h(0.0)
                .fill(style.bg)
                .border(1.0, style.rule)
                .radius(k.radius.md)
                .clip_rounded(k.radius.md),
        )
        .header_row(
            row()
                .w_full()
                .h(style.header_height)
                .fill(style.header_bg)
                .border_sides([0.0, 0.0, 1.0, 0.0], style.rule),
        )
        .state(
            {
                let get = Rc::clone(&grid.get);
                move |s: &S| get(s).table()
            },
            {
                let get_mut = Rc::clone(&grid.get_mut);
                move |s: &mut S| get_mut(s).table_mut()
            },
        )
        .row_id_erased({
            let row_id = Rc::clone(&grid.row_id);
            Rc::new(move |s: StateRef<'_>, i| row_id(s.downcast::<S>(), i))
        });

    if let Some(name) = grid.name {
        headless = headless.label(name);
    }

    // Clicking another cell commits any active edit first (or blocks if invalid).
    {
        let sel_hooks = hooks.clone();
        headless = headless.on_cell_select(move |s: &mut S, coord, tx| {
            if !commit_before_cell_switch(s, coord, true, &sel_hooks, tx) {
                return;
            }
            let (rows, cols) = ((sel_hooks.len)(s), sel_hooks.vis_cols.len());
            if coord.row >= rows || coord.col >= cols {
                clamp_selection((sel_hooks.get_mut)(s), rows, cols);
                return;
            }
            if let Some(sel) = &sel_hooks.on_select {
                sel(s, coord, tx);
            }
        });
    }

    // Header cell visuals and guarded sort triggers.
    {
        let vis = Rc::clone(&vis_cols);
        let header_hooks = hooks.clone();
        let on_sort = grid.on_sort;
        headless = headless.render_header(move |h| {
            let col = &vis[h.visible_index];
            let last = h.visible_index + 1 == vis_col_count;
            let inner = render_header_title(
                col.title(),
                style.header_font,
                h.sort,
                style.text,
                style.header_text,
                sort_tokens,
                false,
                false,
            );
            let mut cell = justify_cell(
                col.size_el(row().h_full().px(style.cell_pad).center_y(), h.width),
                col.alignment(),
            )
            .child(inner);
            if !last {
                cell = cell.border_sides([0.0, 1.0, 0.0, 0.0], style.rule);
            }
            if col.is_sortable() {
                let col_idx = h.visible_index;
                let sort_hooks = header_hooks.clone();
                let on_sort = on_sort.clone();
                cell = cell
                    .cursor(Cursor::Pointer)
                    .hover(sort_tokens.hover)
                    .on_press(move |s: &mut S, tx: &mut Tx| {
                        if !commit_before_sort(s, &sort_hooks, tx) {
                            return;
                        }
                        let col_id = sort_hooks.vis_cols[col_idx].id();
                        let next = (sort_hooks.get_mut)(s).table_mut().toggle_sort(col_id);
                        if let Some(cb) = &on_sort {
                            cb(s, col_id, Some(next), tx);
                        }
                    });
            }
            cell
        });
    }

    // Body row and cell visuals (single inline editor mounted only on `editing_cell`).
    {
        let vis = Rc::clone(&vis_cols);
        let get = Rc::clone(&grid.get);
        let row_hooks = hooks.clone();
        let cell_text = grid.cell_text.clone();
        let cell_render = grid.cell_render.clone();
        let cell_editor = grid.cell_editor.clone();
        let editable_fn = grid.editable.clone();
        let zebra = grid.zebra;
        headless = headless.render_row(move |s: &S, r| {
            let st = get(s);
            let editing = st.editing_cell();
            let mut line = row()
                .w_full()
                .h(style.row_height)
                .border_sides([0.0, 0.0, 1.0, 0.0], style.rule);
            if zebra && r.index % 2 == 1 {
                line = line.fill(style.stripe);
            }
            for (vis_idx, col) in vis.iter().enumerate() {
                let coord = CellCoord::new(r.index, vis_idx);
                let last = vis_idx + 1 == vis.len();
                let col_w = st.table().column_width(col.id());

                if editing == Some(coord) {
                    let is_invalid = st.validation_error().is_some();
                    let fallback;
                    let kit_ref: &Kit = match edit_kit.as_deref() {
                        Some(k) => k,
                        None => {
                            fallback = Kit::neutral(fallback_dark);
                            &fallback
                        }
                    };
                    let editor_el = match cell_editor
                        .as_ref()
                        .and_then(|f| f(s, coord, col.id(), st.editor(), kit_ref))
                    {
                        Some(custom) => {
                            wrap_custom_editor(st.editor_key(), coord, custom, row_hooks.clone())
                        }
                        None => build_inline_editor(
                            st,
                            coord,
                            col,
                            r.index + 1,
                            style,
                            kit_ref,
                            row_hooks.clone(),
                        ),
                    };
                    let cell_get_mut = Rc::clone(&row_hooks.get_mut);
                    let mut cell_box = col
                        .size_el(row().h_full().center_y().clip_soft(0.0), col_w)
                        .fill(style.editing_bg)
                        .outline(
                            2.0,
                            -2.0,
                            if is_invalid { style.invalid_ring } else { style.active_ring },
                        )
                        .focusable(false)
                        .preserve_focus_on_press(true)
                        .on_press(move |s: &mut S, tx: &mut Tx| {
                            let st = cell_get_mut(s);
                            if st.editing_cell() == Some(coord) && !st.editor().focused {
                                st.focus_editor(tx);
                            } else {
                                tx.live_only();
                            }
                        })
                        .child(editor_el);
                    if !last {
                        cell_box = cell_box.border_sides([0.0, 1.0, 0.0, 0.0], style.rule);
                    }
                    let cell_el = aria_cell_selected(
                        cell_box.key(r.cell_key(vis_idx)),
                        true,
                        Some(vis_idx + 1),
                        None,
                        Some(true),
                    );
                    line = line.child(cell_el);
                } else {
                    let is_active = r.is_cell_active(vis_idx);
                    let is_selected = r.is_cell_selected(vis_idx);
                    let display = match &cell_render {
                        Some(f) => f(s, r.index, col.id()),
                        None => Cell::text(
                            cell_text
                                .as_ref()
                                .map_or_else(String::new, |f| f(s, r.index, col.id())),
                        ),
                    };
                    let inner = cell_display_el(col, display, &style);
                    let mut cell_box = justify_cell(
                        col.size_el(
                            row().h_full().px(style.cell_pad).center_y().clip_soft(0.0),
                            col_w,
                        ),
                        col.alignment(),
                    )
                    .child(inner);
                    if is_selected {
                        cell_box = cell_box.fill(style.cell_selected);
                    }
                    if is_active {
                        cell_box = cell_box.outline(2.0, -2.0, style.active_ring);
                    }
                    if !last {
                        cell_box = cell_box.border_sides([0.0, 1.0, 0.0, 0.0], style.rule);
                    }
                    let mut cell_el = r.cell(cell_box, vis_idx);
                    if is_cell_editable(s, &vis, coord, &editable_fn) {
                        let dbl_hooks = row_hooks.clone();
                        let text_dbl = cell_text.clone();
                        let edit_dbl = editable_fn.clone();
                        cell_el = cell_el.on_double_press(move |s: &mut S, tx: &mut Tx| {
                            let valid = |s: &S| {
                                coord.row < (dbl_hooks.len)(s)
                                    && is_cell_editable(s, &dbl_hooks.vis_cols, coord, &edit_dbl)
                            };
                            if !valid(s)
                                || !commit_before_cell_switch(s, coord, false, &dbl_hooks, tx)
                                || (dbl_hooks.get)(s).is_editing()
                                || !valid(s)
                            {
                                return;
                            }
                            let initial = read_cell_text(s, &dbl_hooks.vis_cols, coord, &text_dbl);
                            let rid = (dbl_hooks.row_id)(s, coord.row).into_owned();
                            (dbl_hooks.get_mut)(s).begin_edit(coord, initial, None, Some(&rid), Some(tx));
                        });
                    }
                    line = line.child(cell_el);
                }
            }
            line
        });
    }

    let root = headless.build(snapshot.table());

    // Unified grid keyboard handler (navigation, virtual Tab/Enter, edit activation, 2D clipboard, clear).
    let cell_text = grid.cell_text;
    let editable_fn = grid.editable;
    let page_rows = grid.page_rows;
    root.on_key(move |s: &mut S, ev: &KeyEvent, tx: &mut Tx| {
        handle_grid_key(s, ev, &hooks, &cell_text, &editable_fn, page_rows, tx)
    })
}