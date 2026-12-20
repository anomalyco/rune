//! Rendering and interactive wiring for [`EditableGrid`], layered over [`rune_headless::table`].

use std::rc::Rc;

use rune::{BoolHandler, Cursor, Direction, El, Key, KeyEvent, KeyHandler, StateAccess, StateRef, Tx, TxHandler, col, row};
use rune_headless::table::{
    Table as HeadlessTable, TableColumnSpec, TableRole, TableState, aria_cell_selected, format_tsv_range,
};

mod ops;
use ops::{ErasedGrid, GridBuildMeta, GridOps, StateMut, StateView};

use super::view::EditableGrid;
use super::{
    CellCoord, EditableGridStyle, GridColumn, GridCommitKind, GridCommitOutcome, GridEditKeyAction, GridEditState,
    GridMove, step_cell_coord,
};
use crate::containers::table::Cell;
use crate::containers::table::render::{HeaderSortTokens, justify_cell, render_cell_content, render_header_title};
use crate::{Kit, TextInput};

#[derive(Clone, Copy)]
struct NavDims {
    dir: Direction,
    rows: usize,
    cols: usize,
    page_rows: usize,
}

#[derive(Clone, Copy)]
struct InlineEditorTheme<'a> {
    style: EditableGridStyle,
    kit: &'a Kit,
}

#[inline(never)]
fn collect_columns(columns: &[GridColumn], table: &TableState) -> (Vec<TableColumnSpec>, Rc<[GridColumn]>) {
    let declared_ids: Vec<&str> = columns.iter().map(GridColumn::id).collect();
    let vis_indices = table.visible_column_indices(&declared_ids);
    let vis_cols: Rc<[GridColumn]> = Rc::from(vis_indices.iter().map(|&idx| columns[idx].clone()).collect::<Vec<_>>());
    let col_specs: Vec<TableColumnSpec> = columns.iter().map(|c| c.to_spec().sortable(false)).collect();
    (col_specs, vis_cols)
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

fn is_cell_editable(ops: &dyn GridOps, s: StateView<'_>, coord: CellCoord) -> bool {
    let Some(col) = ops.vis_cols().get(coord.col) else {
        return false;
    };
    col.is_editable() && ops.is_editable(s, coord, col.id())
}

fn read_cell_text(ops: &dyn GridOps, s: StateView<'_>, coord: CellCoord) -> String {
    ops.vis_cols().get(coord.col).map_or_else(String::new, |col| ops.cell_text(s, coord.row, col.id()))
}

/// Pre-reads validation and the destination row id under a shared borrow so user callbacks observe
/// intact [`GridEditState`] (and panics cannot leave it wiped) before applying the commit in place.
#[inline(never)]
fn commit_active_edit(
    ops: &dyn GridOps,
    s: StateMut<'_>,
    after: GridMove,
    focus_grid: bool,
    tx: Option<&mut Tx>,
) -> Option<GridCommitOutcome> {
    let (rows, cols, validated, dest_row_id) = {
        let s_ref = s.as_view();
        let st = ops.get(s_ref)?;
        let cell = st.editing_cell()?;
        let rows = ops.len(s_ref);
        let vis_cols = ops.vis_cols();
        let cols = vis_cols.len();
        let validated = ops.has_validate().then(|| {
            let cid = vis_cols.get(cell.col).map_or("", GridColumn::id);
            ops.validate(s_ref, cell, cid, &st.editor().text)
        });
        let will_commit = match &validated {
            Some(err) => err.is_none(),
            None => st.validation_error().is_none(),
        };
        let moved_to = step_cell_coord(cell, after, rows, cols).unwrap_or(cell);
        let dest_row_id = (will_commit && tx.is_some() && moved_to.row < rows).then(|| ops.row_id_owned(s_ref, moved_to.row));
        (rows, cols, validated, dest_row_id)
    };
    let st = ops.get_mut(s)?;
    if let Some(err) = validated
        && !st.validate_draft(|_, _| err)
    {
        return None;
    }
    let dest_row_id = std::cell::Cell::new(dest_row_id);
    st.commit_edit(rows, cols, after, focus_grid, None, |_| dest_row_id.take().unwrap_or_default(), tx)
}

#[inline(never)]
fn handle_editor_preview_key(
    ops: &dyn GridOps,
    mut s: StateMut<'_>,
    coord: CellCoord,
    ev: &KeyEvent,
    tx: &mut Tx,
) -> bool {
    let Some(st) = ops.get(s.as_view()) else {
        return false;
    };
    let plain_mods = !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.alt && !ev.mods.logo;
    if st.editor().is_composing() || !plain_mods || st.editing_cell() != Some(coord) {
        return false;
    }
    let after = match ev.key {
        Key::Escape if !ev.mods.shift => {
            if let Some(st) = ops.get_mut(s) {
                st.cancel_edit(true, Some(tx));
            }
            return true;
        }
        Key::Enter if ev.mods.shift => GridMove::PrevRow,
        Key::Enter => GridMove::NextRow,
        Key::Tab if ev.mods.shift => GridMove::PrevCell,
        Key::Tab => GridMove::NextCell,
        _ => return false,
    };
    if let Some(out) = commit_active_edit(ops, s.reborrow(), after, true, Some(tx)) {
        if let Some(edit) = out.edit {
            ops.commit_single(s.reborrow(), edit, tx);
        }
        let (rows, cols) = (ops.len(s.as_view()), ops.vis_cols().len());
        if let Some(st) = ops.get_mut(s.reborrow()) {
            clamp_selection(st, rows, cols);
        }
        if out.moved_to != coord && out.moved_to.row < rows && out.moved_to.col < cols {
            ops.on_select(s, out.moved_to, tx);
        }
    }
    true
}

#[inline(never)]
fn validate_inline_change(ops: &dyn GridOps, s: StateMut<'_>, coord: CellCoord, col_id: &str) {
    let err = {
        let s_ref = s.as_view();
        let Some(st) = ops.get(s_ref) else {
            return;
        };
        if st.editing_cell() != Some(coord) {
            return;
        }
        ops.validate(s_ref, coord, col_id, &st.editor().text)
    };
    if let Some(st) = ops.get_mut(s) {
        st.validate_draft(|_, _| err);
    }
}

#[inline(never)]
fn commit_on_editor_leave(ops: &dyn GridOps, mut s: StateMut<'_>, coord: CellCoord, tx: &mut Tx) {
    if ops.get(s.as_view()).is_none_or(|st| st.editing_cell() != Some(coord)) {
        tx.live_only();
        return;
    }
    if let Some(out) = commit_active_edit(ops, s.reborrow(), GridMove::Stay, false, Some(tx))
        && let Some(edit) = out.edit
    {
        ops.commit_single(s, edit, tx);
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
#[inline(never)]
fn commit_before_cell_switch(
    ops: &dyn GridOps,
    mut s: StateMut<'_>,
    target: CellCoord,
    preserve_clicked_selection: bool,
    tx: &mut Tx,
) -> bool {
    let (editing_coord, clicked_selection) = {
        let Some(st) = ops.get(s.as_view()) else {
            return true;
        };
        let Some(editing_coord) = st.editing_cell() else {
            return true;
        };
        if editing_coord == target {
            return true;
        }
        (editing_coord, *st.cells())
    };
    if let Some(out) = commit_active_edit(ops, s.reborrow(), GridMove::Stay, false, None) {
        if preserve_clicked_selection {
            let (rows, cols) = (ops.len(s.as_view()), ops.vis_cols().len());
            if let Some(st) = ops.get_mut(s.reborrow()) {
                if target.row < rows && target.col < cols {
                    *st.table_mut().cells_mut() = clicked_selection;
                    st.table_mut().set_focused_row(Some(target.row));
                }
                clamp_selection(st, rows, cols);
            }
        }
        if let Some(edit) = out.edit {
            ops.commit_single(s.reborrow(), edit, tx);
            let (rows, cols) = (ops.len(s.as_view()), ops.vis_cols().len());
            if let Some(st) = ops.get_mut(s) {
                clamp_selection(st, rows, cols);
            }
        }
        true
    } else {
        if let Some(st) = ops.get_mut(s) {
            restore_invalid_editor_focus(st, editing_coord, tx);
        }
        false
    }
}

/// Validates and commits any active edit against pre-sort row indices before sorting.
/// Returns `true` when sorting may proceed (no active edit or valid draft committed cleanly), or
/// `false` when validation rejected the commit (re-selecting and re-focusing the invalid editor).
#[inline(never)]
fn commit_before_sort(ops: &dyn GridOps, mut s: StateMut<'_>, tx: &mut Tx) -> bool {
    let Some(editing_coord) = ops.get(s.as_view()).and_then(GridEditState::editing_cell) else {
        return true;
    };
    if let Some(out) = commit_active_edit(ops, s.reborrow(), GridMove::Stay, false, None) {
        if let Some(edit) = out.edit {
            ops.commit_single(s, edit, tx);
        }
        true
    } else {
        if let Some(st) = ops.get_mut(s) {
            restore_invalid_editor_focus(st, editing_coord, tx);
        }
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
fn prefetch_nav_inputs(
    ops: &dyn GridOps,
    s: StateView<'_>,
    st: &GridEditState,
    ev: &KeyEvent,
    dims: NavDims,
) -> NavInputs {
    let NavDims { dir, rows, cols, page_rows } = dims;
    let mut out = NavInputs { can_edit: false, initial: None, row_id: None };
    let mut preview = *st.cells();
    if let Some(next) = preview.handle_key(ev, dir, rows, cols, page_rows) {
        out.row_id = Some(ops.row_id_owned(s, next.row));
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
        out.row_id = next.map(|d| ops.row_id_owned(s, d.row));
    } else if ev.key == Key::Enter && ev.mods.shift {
        out.row_id = step_cell_coord(cur, GridMove::PrevRow, rows, cols).map(|d| ops.row_id_owned(s, d.row));
    } else if !ev.mods.shift && matches!(ev.key, Key::Enter | Key::Function(2)) {
        out.can_edit = is_cell_editable(ops, s, cur);
        if out.can_edit {
            out.initial = Some(read_cell_text(ops, s, cur));
            out.row_id = Some(ops.row_id_owned(s, cur.row));
        } else if ev.key == Key::Enter {
            out.row_id = step_cell_coord(cur, GridMove::NextRow, rows, cols).map(|d| ops.row_id_owned(s, d.row));
        }
    } else if let Key::Text(typed) = &ev.key
        && !typed.is_empty()
        && !typed.chars().all(char::is_control)
    {
        out.can_edit = is_cell_editable(ops, s, cur);
        if out.can_edit {
            out.initial = Some(read_cell_text(ops, s, cur));
            out.row_id = Some(ops.row_id_owned(s, cur.row));
        }
    }
    out
}

#[inline(never)]
fn handle_grid_key(
    ops: &Rc<dyn GridOps>,
    mut s: StateMut<'_>,
    ev: &KeyEvent,
    page_rows: usize,
    tx: &mut Tx,
) -> bool {
    let dir = tx.key_direction();
    let (rows, cols, nav) = {
        let s_ref = s.as_view();
        let Some(st) = ops.get(s_ref) else {
            return false;
        };
        let rows = ops.len(s_ref);
        let cols = ops.vis_cols().len();
        if st.is_editing() || rows == 0 || cols == 0 {
            return false;
        }
        let nav = prefetch_nav_inputs(ops.as_ref(), s_ref, st, ev, NavDims { dir, rows, cols, page_rows });
        (rows, cols, nav)
    };
    let initial = std::cell::Cell::new(nav.initial);
    let row_id = std::cell::Cell::new(nav.row_id);
    let Some(st) = ops.get_mut(s.reborrow()) else {
        return false;
    };
    let action = st.handle_navigation_key(
        ev,
        dir,
        rows,
        cols,
        page_rows,
        |_| nav.can_edit,
        |_| initial.take().unwrap_or_default(),
        |_| row_id.take().unwrap_or_default(),
        tx,
    );
    match action {
        GridEditKeyAction::Ignored => false,
        GridEditKeyAction::Moved(dest) => {
            ops.on_select(s, dest, tx);
            true
        }
        GridEditKeyAction::StartedEdit(_) => true,
        GridEditKeyAction::CopyRange(lo, hi) => {
            let s_ref = s.as_view();
            let tsv = format_tsv_range(lo, hi, |c| read_cell_text(ops.as_ref(), s_ref, c));
            tx.copy(tsv);
            true
        }
        GridEditKeyAction::CutRange(lo, hi) | GridEditKeyAction::ClearRange(lo, hi) => {
            let copy = matches!(action, GridEditKeyAction::CutRange(..));
            let (tsv, edits) = {
                let s_ref = s.as_view();
                let tsv = copy.then(|| format_tsv_range(lo, hi, |c| read_cell_text(ops.as_ref(), s_ref, c)));
                let edits = GridEditState::plan_clear_edits(
                    lo,
                    hi,
                    rows,
                    cols,
                    |c| is_cell_editable(ops.as_ref(), s_ref, c),
                    |c| read_cell_text(ops.as_ref(), s_ref, c),
                );
                (tsv, edits)
            };
            if let Some(tsv) = tsv {
                tx.copy(tsv);
            }
            ops.commit_batch(s, edits, GridCommitKind::Clear, tx);
            true
        }
        GridEditKeyAction::PasteAt { origin, range } => {
            let paste_ops = Rc::clone(ops);
            tx.read_clipboard_erased(move |s: StateAccess<'_>, content, tx| {
                let edits = {
                    let view = StateView::Erased(s.as_state_ref());
                    GridEditState::plan_paste_edits_at(
                        origin,
                        range,
                        paste_ops.len(view),
                        paste_ops.vis_cols().len(),
                        content.text(),
                        |c| is_cell_editable(paste_ops.as_ref(), view, c),
                        |c| read_cell_text(paste_ops.as_ref(), view, c),
                    )
                };
                paste_ops.commit_batch(StateMut::Erased(s), edits, GridCommitKind::Paste, tx);
            });
            true
        }
    }
}

#[inline(never)]
fn build_inline_editor(
    st: &GridEditState,
    coord: CellCoord,
    col: &GridColumn,
    row_index_1based: usize,
    theme: InlineEditorTheme<'_>,
    ops: &Rc<dyn GridOps>,
) -> El {
    let validation_err = st.validation_error().map(str::to_owned);
    let editor_key = st.editor_key();

    let mut input = TextInput::new(st.editor())
        .plain()
        .width(None)
        .height((theme.style.row_height - 2.0).max(1.0))
        .text_style(theme.style.font)
        .label(format!("{}, row {row_index_1based}", col.accessible_label()))
        .placeholder(col.placeholder_text())
        .invalid(validation_err.is_some());
    if let Some(err) = validation_err {
        input = input.description(err);
    }

    input = ops.wire_inline_input(ops, input, coord, col.id().to_owned());

    let kp_ops = Rc::clone(ops);
    input.build(theme.kit).key(editor_key).on_key_preview_handler(KeyHandler::from_erased(
        move |s: StateAccess<'_>, ev: &KeyEvent, tx: &mut Tx| {
            handle_editor_preview_key(kp_ops.as_ref(), StateMut::Erased(s), coord, ev, tx)
        },
    ))
}

/// Wraps a caller-supplied custom cell editor so `Tx::focus_in`, `Escape` cancel, `Enter`/`Tab`
/// commit & traversal, and focus-leave commit work identically to the built-in plain `TextInput`.
#[inline(never)]
fn wrap_custom_editor(editor_key: String, coord: CellCoord, custom_el: El, ops: &Rc<dyn GridOps>) -> El {
    let kp_ops = Rc::clone(ops);
    let blur_ops = Rc::clone(ops);
    row()
        .key(editor_key)
        .w_full()
        .h_full()
        .center_y()
        .child(custom_el)
        .on_key_preview_handler(KeyHandler::from_erased(move |s: StateAccess<'_>, ev: &KeyEvent, tx: &mut Tx| {
            handle_editor_preview_key(kp_ops.as_ref(), StateMut::Erased(s), coord, ev, tx)
        }))
        .on_focus_within_change_handler(BoolHandler::from_erased(
            move |s: StateAccess<'_>, within: bool, tx: &mut Tx| {
                if within {
                    tx.live_only();
                } else {
                    commit_on_editor_leave(blur_ops.as_ref(), StateMut::Erased(s), coord, tx);
                }
            },
        ))
}

pub(super) fn build_editable_grid<S: 'static>(grid: EditableGrid<S>, state: &S, k: &Kit) -> El {
    let snapshot = (grid.get)(state);
    let row_count = (grid.len)(state);
    let (meta, col_specs, erased) = ops::erase_grid(grid, snapshot, row_count);
    build_editable_grid_inner(meta, col_specs, erased, snapshot.table(), k)
}

#[inline(never)]
fn build_editable_grid_inner(
    meta: GridBuildMeta,
    col_specs: Vec<TableColumnSpec>,
    erased: ErasedGrid,
    snapshot: &TableState,
    k: &Kit,
) -> El {
    let style = meta.style.unwrap_or_else(|| EditableGridStyle::from_kit(k));
    let sort_tokens = HeaderSortTokens::from_kit(k);
    // Only clone `Kit` when an inline editor is actively mounted (needed by `TextInput::build`
    // and caller-supplied `cell_editor` callbacks); idle/scrolling frames pay 0 `Kit` clones.
    let edit_kit: Option<Rc<Kit>> = meta.is_editing.then(|| Rc::new(k.clone()));
    let fallback_dark = k.dark;
    let ops = erased.ops;
    let vis_col_count = ops.vis_cols().len();

    let mut headless = HeadlessTable::new(meta.grid_key)
        .role(TableRole::Grid)
        .columns(col_specs)
        .row_count(meta.row_count)
        .estimated_row_height(style.row_height)
        .show_header(meta.show_header)
        .page_rows(meta.page_rows)
        .version(meta.version)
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
        .state_lens(erased.state_ref, erased.state_mut)
        .row_id_erased(erased.row_id);

    if let Some(name) = meta.name {
        headless = headless.label(name);
    }

    // Clicking another cell commits any active edit first (or blocks if invalid).
    {
        let sel_ops = Rc::clone(&ops);
        headless = headless.on_cell_select_handler(Rc::new(move |s: StateAccess<'_>, coord, tx| {
            let mut sm = StateMut::Erased(s);
            if !commit_before_cell_switch(sel_ops.as_ref(), sm.reborrow(), coord, true, tx) {
                return;
            }
            let (rows, cols) = (sel_ops.len(sm.as_view()), sel_ops.vis_cols().len());
            if coord.row >= rows || coord.col >= cols {
                if let Some(st) = sel_ops.get_mut(sm) {
                    clamp_selection(st, rows, cols);
                }
                return;
            }
            sel_ops.on_select(sm, coord, tx);
        }));
    }

    // Header cell visuals and guarded sort triggers.
    {
        let header_ops = Rc::clone(&ops);
        headless = headless.render_header(move |h| {
            let col = &header_ops.vis_cols()[h.visible_index];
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
                let sort_ops = Rc::clone(&header_ops);
                cell = cell
                    .cursor(Cursor::Pointer)
                    .hover(sort_tokens.hover)
                    .on_press(TxHandler::from_erased(move |s: StateAccess<'_>, tx: &mut Tx| {
                        let mut sm = StateMut::Erased(s);
                        if !commit_before_sort(sort_ops.as_ref(), sm.reborrow(), tx) {
                            return;
                        }
                        let col_id = sort_ops.vis_cols()[col_idx].id();
                        let Some(st) = sort_ops.get_mut(sm.reborrow()) else {
                            return;
                        };
                        let next = st.table_mut().toggle_sort(col_id);
                        sort_ops.on_sort(sm, col_id, Some(next), tx);
                    }));
            }
            cell
        });
    }

    // Body row and cell visuals (single inline editor mounted only on `editing_cell`).
    {
        let row_ops = Rc::clone(&ops);
        let zebra = meta.zebra;
        headless = headless.render_row_erased(Rc::new(move |s: StateRef<'_>, r| {
            let s_view = StateView::Erased(s);
            let Some(st) = row_ops.get(s_view) else {
                return row();
            };
            let vis = row_ops.vis_cols();
            let editing = st.editing_cell();
            let mut line = row().w_full().h(style.row_height).border_sides([0.0, 0.0, 1.0, 0.0], style.rule);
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
                    let editor_el = match row_ops.cell_editor(s_view, coord, col.id(), st.editor(), kit_ref) {
                        Some(custom) => wrap_custom_editor(st.editor_key(), coord, custom, &row_ops),
                        None => build_inline_editor(
                            st,
                            coord,
                            col,
                            r.index + 1,
                            InlineEditorTheme { style, kit: kit_ref },
                            &row_ops,
                        ),
                    };
                    let cell_ops = Rc::clone(&row_ops);
                    let mut cell_box = col
                        .size_el(row().h_full().center_y().clip_soft(0.0), col_w)
                        .fill(style.editing_bg)
                        .outline(2.0, -2.0, if is_invalid { style.invalid_ring } else { style.active_ring })
                        .focusable(false)
                        .preserve_focus_on_press(true)
                        .on_press(TxHandler::from_erased(move |s: StateAccess<'_>, tx: &mut Tx| {
                            let Some(st) = cell_ops.get_mut(StateMut::Erased(s)) else {
                                return;
                            };
                            if st.editing_cell() == Some(coord) && !st.editor().focused {
                                st.focus_editor(tx);
                            } else {
                                tx.live_only();
                            }
                        }))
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
                    let display = row_ops.cell_display(s_view, r.index, col.id());
                    let inner = cell_display_el(col, display, &style);
                    let mut cell_box = justify_cell(
                        col.size_el(row().h_full().px(style.cell_pad).center_y().clip_soft(0.0), col_w),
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
                    if is_cell_editable(row_ops.as_ref(), s_view, coord) {
                        let dbl_ops = Rc::clone(&row_ops);
                        cell_el = cell_el.on_double_press(TxHandler::from_erased(
                            move |s: StateAccess<'_>, tx: &mut Tx| {
                                let mut sm = StateMut::Erased(s);
                                let valid = |view: StateView<'_>| {
                                    coord.row < dbl_ops.len(view) && is_cell_editable(dbl_ops.as_ref(), view, coord)
                                };
                                if !valid(sm.as_view())
                                    || !commit_before_cell_switch(dbl_ops.as_ref(), sm.reborrow(), coord, false, tx)
                                    || dbl_ops.get(sm.as_view()).is_none_or(GridEditState::is_editing)
                                    || !valid(sm.as_view())
                                {
                                    return;
                                }
                                let view = sm.as_view();
                                let initial = read_cell_text(dbl_ops.as_ref(), view, coord);
                                let rid = dbl_ops.row_id_owned(view, coord.row);
                                if let Some(st) = dbl_ops.get_mut(sm) {
                                    st.begin_edit(coord, initial, None, Some(&rid), Some(tx));
                                }
                            },
                        ));
                    }
                    line = line.child(cell_el);
                }
            }
            line
        }));
    }

    let root = headless.build(snapshot);

    // Unified grid keyboard handler (navigation, virtual Tab/Enter, edit activation, 2D clipboard, clear).
    let page_rows = meta.page_rows;
    root.on_key_handler(KeyHandler::from_erased(move |s: StateAccess<'_>, ev: &KeyEvent, tx: &mut Tx| {
        handle_grid_key(&ops, StateMut::Erased(s), ev, page_rows, tx)
    }))
}
