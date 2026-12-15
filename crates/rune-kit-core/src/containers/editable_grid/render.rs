//! Rendering and interactive wiring for [`EditableGrid`], layered over [`rune_headless::table`].

use std::rc::Rc;

use rune::{Align, Cursor, El, KeyEvent, StateRef, Tx, col, icon, row, text};
use rune_headless::table::{
    Table as HeadlessTable, TableRole, aria_cell_selected, format_tsv_range,
};

use super::view::{
    CommitBatchFn, CommitCellFn, EditableFn, EditableGrid, GetMutFn, LenFn, RowIdFn, SelectFn,
    ValidateFn, dispatch_commit_batch, dispatch_commit_single,
};
use super::{
    CellCoord, EditableGridStyle, GridColumn, GridCommitKind, GridCommitOutcome, GridEditKeyAction,
    GridEditState, GridEditorKeyOutcome, GridMove,
};
use crate::containers::table::{Cell, CellContent, SortDir};
use crate::{Kit, TextInput};

struct EditorHooks<S> {
    vis_cols: Rc<[GridColumn]>,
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

fn justify(e: El, align: Align) -> El {
    match align {
        Align::Start => e,
        Align::Center => e.justify_center(),
        Align::End => e.justify_end(),
    }
}

fn cell_display_el(col: &GridColumn, cell: Cell, style: &EditableGridStyle) -> El {
    match cell.content {
        CellContent::Text(t) => {
            let color = cell.color.unwrap_or(if cell.muted { style.muted } else { style.text });
            text(t.clone())
                .font(if cell.mono { style.mono } else { style.font })
                .color(color)
                .align(col.alignment())
                .truncate()
                .shrink()
                .min_w(0.0)
                .help_when_truncated(t)
        }
        CellContent::El(e) => e,
    }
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

fn commit_active_edit<S>(
    s: &S,
    st: &mut GridEditState,
    after: GridMove,
    focus_grid: bool,
    hooks: &EditorHooks<S>,
    tx: Option<&mut Tx>,
) -> Option<GridCommitOutcome> {
    let rows = (hooks.len)(s);
    let cols = hooks.vis_cols.len();
    let validator = |c: CellCoord, draft: &str| {
        hooks.validate.as_ref().and_then(|v| {
            let cid = hooks.vis_cols.get(c.col).map_or("", GridColumn::id);
            v(s, c, cid, draft)
        })
    };
    st.commit_edit(
        rows,
        cols,
        after,
        focus_grid,
        hooks
            .validate
            .as_ref()
            .map(|_| &validator as &dyn Fn(CellCoord, &str) -> Option<String>),
        |i| (hooks.row_id)(s, i).into_owned(),
        tx,
    )
}

fn handle_editor_preview_key<S>(
    s: &mut S,
    coord: CellCoord,
    ev: &KeyEvent,
    hooks: &EditorHooks<S>,
    tx: &mut Tx,
) -> bool {
    let rows = (hooks.len)(s);
    let cols = hooks.vis_cols.len();
    let mut st = std::mem::take((hooks.get_mut)(s));
    let outcome = {
        let s_ref: &S = s;
        let validator = |c: CellCoord, draft: &str| {
            hooks.validate.as_ref().and_then(|v| {
                let cid = hooks.vis_cols.get(c.col).map_or("", GridColumn::id);
                v(s_ref, c, cid, draft)
            })
        };
        st.handle_editor_key_preview(
            ev,
            rows,
            cols,
            hooks
                .validate
                .as_ref()
                .map(|_| &validator as &dyn Fn(CellCoord, &str) -> Option<String>),
            |i| (hooks.row_id)(s_ref, i).into_owned(),
            tx,
        )
    };
    *(hooks.get_mut)(s) = st;
    match outcome {
        GridEditorKeyOutcome::PassToEditor => false,
        GridEditorKeyOutcome::Consumed => true,
        GridEditorKeyOutcome::Committed(out) => {
            if let Some(edit) = out.edit {
                dispatch_commit_single(s, edit, &hooks.on_commit_cell, &hooks.on_commit_batch, tx);
            }
            if out.moved_to != coord
                && let Some(sel) = &hooks.on_select
            {
                sel(s, out.moved_to, tx);
            }
            true
        }
    }
}

fn commit_on_editor_leave<S>(s: &mut S, coord: CellCoord, hooks: &EditorHooks<S>, tx: &mut Tx) {
    let mut st = std::mem::take((hooks.get_mut)(s));
    if st.editing_cell() != Some(coord) {
        *(hooks.get_mut)(s) = st;
        return;
    }
    let out = {
        let s_ref: &S = s;
        commit_active_edit(s_ref, &mut st, GridMove::Stay, false, hooks, Some(tx))
    };
    *(hooks.get_mut)(s) = st;
    if let Some(out) = out
        && let Some(edit) = out.edit
    {
        dispatch_commit_single(s, edit, &hooks.on_commit_cell, &hooks.on_commit_batch, tx);
    }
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
    let mut st = std::mem::take((hooks.get_mut)(s));
    let Some(editing_coord) = st.editing_cell() else {
        *(hooks.get_mut)(s) = st;
        return true;
    };
    if editing_coord == target {
        *(hooks.get_mut)(s) = st;
        return true;
    }
    let clicked_selection = *st.cells();
    let committed = {
        let s_ref: &S = s;
        commit_active_edit(s_ref, &mut st, GridMove::Stay, false, hooks, None)
    };
    if let Some(out) = committed {
        if preserve_clicked_selection {
            *st.table_mut().cells_mut() = clicked_selection;
            st.table_mut().set_focused_row(Some(target.row));
        }
        *(hooks.get_mut)(s) = st;
        if let Some(edit) = out.edit {
            dispatch_commit_single(s, edit, &hooks.on_commit_cell, &hooks.on_commit_batch, tx);
        }
        true
    } else {
        st.table_mut().cells_mut().select(editing_coord);
        st.table_mut().set_focused_row(Some(editing_coord.row));
        st.focus_editor(tx);
        *(hooks.get_mut)(s) = st;
        false
    }
}

/// Validates and commits any active edit against pre-sort row indices before sorting.
/// Returns `true` when sorting may proceed (no active edit or valid draft committed cleanly), or
/// `false` when validation rejected the commit (re-selecting and re-focusing the invalid editor).
fn commit_before_sort<S>(s: &mut S, hooks: &EditorHooks<S>, tx: &mut Tx) -> bool {
    let mut st = std::mem::take((hooks.get_mut)(s));
    let Some(editing_coord) = st.editing_cell() else {
        *(hooks.get_mut)(s) = st;
        return true;
    };
    let committed = {
        let s_ref: &S = s;
        commit_active_edit(s_ref, &mut st, GridMove::Stay, false, hooks, None)
    };
    if let Some(out) = committed {
        *(hooks.get_mut)(s) = st;
        if let Some(edit) = out.edit {
            dispatch_commit_single(s, edit, &hooks.on_commit_cell, &hooks.on_commit_batch, tx);
        }
        true
    } else {
        st.table_mut().cells_mut().select(editing_coord);
        st.table_mut().set_focused_row(Some(editing_coord.row));
        st.focus_editor(tx);
        *(hooks.get_mut)(s) = st;
        false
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
        let get_mut_chg = Rc::clone(&hooks.get_mut);
        input = input.on_change(move |s: &mut S, _| {
            let mut st = std::mem::take(get_mut_chg(s));
            {
                let s_ref: &S = s;
                st.validate_draft(|c, draft| val_fn(s_ref, c, &col_id_for_change, draft));
            }
            *get_mut_chg(s) = st;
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
            if !within {
                commit_on_editor_leave(s, coord, &hooks, tx);
            }
        })
}

pub(super) fn build_editable_grid<S: 'static>(grid: EditableGrid<S>, state: &S, k: &Kit) -> El {
    let style = grid.style.unwrap_or_else(|| EditableGridStyle::from_kit(k));
    let kit = Rc::new(k.clone());
    let snapshot = (grid.get)(state);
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
            if let Some(sel) = &sel_hooks.on_select {
                sel(s, coord, tx);
            }
        });
    }

    // Header cell visuals and guarded sort triggers.
    {
        let vis = Rc::clone(&vis_cols);
        let kit_h = Rc::clone(&kit);
        let header_hooks = hooks.clone();
        let on_sort = grid.on_sort;
        headless = headless.render_header(move |h| {
            let col = &vis[h.visible_index];
            let last = h.visible_index + 1 == vis_col_count;
            let title = text(col.title().to_owned())
                .font(style.header_font)
                .color(if h.sort.is_some() { style.text } else { style.header_text })
                .truncate()
                .shrink()
                .min_w(0.0);
            let mut inner = row().gap(2.0).center_y().min_w(0.0).shrink().child(title).a11y_hidden();
            if let Some(dir) = h.sort {
                let glyph = if dir == SortDir::Ascending {
                    kit_h.glyph.chevron_up
                } else {
                    kit_h.glyph.chevron_down
                };
                inner = inner.child(icon(glyph, kit_h.text_size(14.0)).color(style.text));
            }
            let mut cell = justify(
                col.size_el(row().h_full().px(style.cell_pad).center_y(), h.width),
                col.alignment(),
            )
            .child(inner);
            if !last {
                cell = cell.border_sides([0.0, 1.0, 0.0, 0.0], style.rule);
            }
            if col.is_sortable() {
                let col_id = col.id().to_owned();
                let sort_hooks = header_hooks.clone();
                let on_sort = on_sort.clone();
                cell = cell
                    .cursor(Cursor::Pointer)
                    .hover(kit_h.c.hover)
                    .on_press(move |s: &mut S, tx: &mut Tx| {
                        if !commit_before_sort(s, &sort_hooks, tx) {
                            return;
                        }
                        let next = (sort_hooks.get_mut)(s).table_mut().toggle_sort(&col_id);
                        if let Some(cb) = &on_sort {
                            cb(s, &col_id, Some(next), tx);
                        }
                    });
            }
            cell
        });
    }

    // Body row and cell visuals (single inline editor mounted only on `editing_cell`).
    {
        let vis = Rc::clone(&vis_cols);
        let kit_r = Rc::clone(&kit);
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
                    let editor_el = match cell_editor
                        .as_ref()
                        .and_then(|f| f(s, coord, col.id(), st.editor(), &kit_r))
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
                            &kit_r,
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
                    let mut cell_box = justify(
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
                            if !is_cell_editable(s, &dbl_hooks.vis_cols, coord, &edit_dbl) {
                                return;
                            }
                            if !commit_before_cell_switch(s, coord, false, &dbl_hooks, tx) {
                                return;
                            }
                            let cid = dbl_hooks.vis_cols[coord.col].id();
                            let initial = text_dbl
                                .as_ref()
                                .map_or_else(String::new, |f| f(s, coord.row, cid));
                            let rid = (dbl_hooks.row_id)(s, coord.row).into_owned();
                            let mut st = std::mem::take((dbl_hooks.get_mut)(s));
                            st.begin_edit(coord, initial, None, Some(&rid), Some(tx));
                            *(dbl_hooks.get_mut)(s) = st;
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
    let get_mut = grid.get_mut;
    let len = grid.len;
    let row_id = grid.row_id;
    let vis = vis_cols;
    let cell_text = grid.cell_text;
    let editable_fn = grid.editable;
    let on_commit_cell = grid.on_commit_cell;
    let on_commit_batch = grid.on_commit_batch;
    let on_select = grid.on_select;
    let page_rows = grid.page_rows;

    root.on_key(move |s: &mut S, ev: &KeyEvent, tx: &mut Tx| {
        let rows = len(s);
        let cols = vis.len();
        let dir = tx.key_direction();
        let mut st = std::mem::take(get_mut(s));
        let action = {
            let s_ref: &S = s;
            st.handle_navigation_key(
                ev,
                dir,
                rows,
                cols,
                page_rows,
                |c| is_cell_editable(s_ref, &vis, c, &editable_fn),
                |c| {
                    vis.get(c.col)
                        .and_then(|col| cell_text.as_ref().map(|f| f(s_ref, c.row, col.id())))
                        .unwrap_or_default()
                },
                |i| row_id(s_ref, i).into_owned(),
                tx,
            )
        };
        match action {
            GridEditKeyAction::Ignored => {
                *get_mut(s) = st;
                false
            }
            GridEditKeyAction::Moved(dest) => {
                *get_mut(s) = st;
                if let Some(sel) = &on_select {
                    sel(s, dest, tx);
                }
                true
            }
            GridEditKeyAction::StartedEdit(_) => {
                *get_mut(s) = st;
                true
            }
            GridEditKeyAction::CopyRange(lo, hi) => {
                let tsv = {
                    let s_ref: &S = s;
                    format_tsv_range(lo, hi, |c| {
                        vis.get(c.col)
                            .and_then(|col| cell_text.as_ref().map(|f| f(s_ref, c.row, col.id())))
                            .unwrap_or_default()
                    })
                };
                tx.copy(tsv);
                *get_mut(s) = st;
                true
            }
            GridEditKeyAction::CutRange(lo, hi) => {
                let (tsv, edits) = {
                    let s_ref: &S = s;
                    let tsv = format_tsv_range(lo, hi, |c| {
                        vis.get(c.col)
                            .and_then(|col| cell_text.as_ref().map(|f| f(s_ref, c.row, col.id())))
                            .unwrap_or_default()
                    });
                    let edits = GridEditState::plan_clear_edits(
                        lo,
                        hi,
                        rows,
                        cols,
                        |c| is_cell_editable(s_ref, &vis, c, &editable_fn),
                        |c| {
                            vis.get(c.col)
                                .and_then(|col| cell_text.as_ref().map(|f| f(s_ref, c.row, col.id())))
                                .unwrap_or_default()
                        },
                    );
                    (tsv, edits)
                };
                tx.copy(tsv);
                *get_mut(s) = st;
                dispatch_commit_batch(
                    s,
                    edits,
                    GridCommitKind::Clear,
                    &on_commit_cell,
                    &on_commit_batch,
                    tx,
                );
                true
            }
            GridEditKeyAction::ClearRange(lo, hi) => {
                let edits = {
                    let s_ref: &S = s;
                    GridEditState::plan_clear_edits(
                        lo,
                        hi,
                        rows,
                        cols,
                        |c| is_cell_editable(s_ref, &vis, c, &editable_fn),
                        |c| {
                            vis.get(c.col)
                                .and_then(|col| cell_text.as_ref().map(|f| f(s_ref, c.row, col.id())))
                                .unwrap_or_default()
                        },
                    )
                };
                *get_mut(s) = st;
                dispatch_commit_batch(
                    s,
                    edits,
                    GridCommitKind::Clear,
                    &on_commit_cell,
                    &on_commit_batch,
                    tx,
                );
                true
            }
            GridEditKeyAction::PasteAt { origin, range } => {
                *get_mut(s) = st;
                let len_p = Rc::clone(&len);
                let vis_p = Rc::clone(&vis);
                let text_p = cell_text.clone();
                let edit_p = editable_fn.clone();
                let cc_p = on_commit_cell.clone();
                let cb_p = on_commit_batch.clone();
                tx.read_clipboard(move |s: &mut S, content, tx| {
                    let edits = {
                        let s_ref: &S = s;
                        let rows = len_p(s_ref);
                        let cols = vis_p.len();
                        GridEditState::plan_paste_edits_at(
                            origin,
                            range,
                            rows,
                            cols,
                            content.text(),
                            |c| is_cell_editable(s_ref, &vis_p, c, &edit_p),
                            |c| {
                                vis_p
                                    .get(c.col)
                                    .and_then(|col| text_p.as_ref().map(|f| f(s_ref, c.row, col.id())))
                                    .unwrap_or_default()
                            },
                        )
                    };
                    dispatch_commit_batch(s, edits, GridCommitKind::Paste, &cc_p, &cb_p, tx);
                });
                true
            }
        }
    })
}