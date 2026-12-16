use std::borrow::Cow;

use rune::{ClipboardContent, Cx, El, Env, Key, KeyEvent, Mods, Runtime, col};

use super::*;
use crate::containers::table::SortDir;
use crate::{Kit, TextInput};

fn find_a11y<'a>(v: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
    if v.get("key").and_then(|k| k.as_str()) == Some(key) {
        return Some(v);
    }
    v.get("children")?.as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn find_role<'a>(v: &'a serde_json::Value, role: &str) -> Option<&'a serde_json::Value> {
    if v.get("role").and_then(|r| r.as_str()) == Some(role) {
        return Some(v);
    }
    v.get("children")?.as_array()?.iter().find_map(|c| find_role(c, role))
}

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
}

#[derive(Clone)]
struct RowData {
    id: String,
    name: String,
    qty: String,
    note: String,
}

struct SheetApp {
    rows: Vec<RowData>,
    grid: GridEditState,
    cell_commits: Vec<(GridCommitKind, GridCellEdit)>,
    batch_commits: Vec<(GridCommitKind, Vec<GridCellEdit>)>,
    undo_stack: Vec<(GridCommitKind, Vec<GridCellEdit>)>,
    sort_calls: Vec<(String, Option<SortDir>)>,
    use_custom_editor: bool,
}

impl SheetApp {
    fn new(count: usize) -> Self {
        let rows = (0..count)
            .map(|i| RowData {
                id: format!("r{i}"),
                name: format!("Item {i}"),
                qty: format!("{}", (i + 1) * 10),
                note: format!("note-{i}"),
            })
            .collect();
        let mut grid = GridEditState::new().key("sheet");
        grid.select_cell(CellCoord::new(0, 1));
        Self {
            rows,
            grid,
            cell_commits: Vec::new(),
            batch_commits: Vec::new(),
            undo_stack: Vec::new(),
            sort_calls: Vec::new(),
            use_custom_editor: false,
        }
    }

    fn value_at(&self, row: usize, col: &str) -> String {
        let r = &self.rows[row];
        match col {
            "id" => r.id.clone(),
            "name" => r.name.clone(),
            "qty" => r.qty.clone(),
            _ => r.note.clone(),
        }
    }

    fn apply_edit(&mut self, coord: CellCoord, value: String) {
        let r = &mut self.rows[coord.row];
        match coord.col {
            1 => r.name = value,
            2 => r.qty = value,
            3 => r.note = value,
            _ => {}
        }
    }

    fn undo_last(&mut self) {
        if let Some((_kind, edits)) = self.undo_stack.pop() {
            for e in edits.into_iter().rev() {
                self.apply_edit(e.coord, e.previous);
            }
        }
    }
}

fn sheet_view(s: &SheetApp, _: &mut Cx<SheetApp>) -> El {
    let k = Kit::neutral(true);
    let custom = s.use_custom_editor;
    let mut grid = EditableGrid::new(
        |a: &SheetApp| &a.grid,
        |a: &mut SheetApp| &mut a.grid,
        |a: &SheetApp| a.rows.len(),
        |a: &SheetApp, i| Cow::Borrowed(a.rows[i].id.as_str()),
    )
    .name("Inventory")
    .zebra(true)
    .column(GridColumn::new("id", "ID").width(64.0).editable(false))
    .column(GridColumn::new("name", "Name").flex(1.0).sortable().placeholder("Enter name"))
    .column(GridColumn::new("qty", "Qty").width(80.0).sortable())
    .column(GridColumn::new("note", "Note").flex(1.0))
    .cell_text(|a: &SheetApp, row, col| a.value_at(row, col))
    .validate(|_a: &SheetApp, _coord, col, draft| {
        if col == "qty" && draft.parse::<i64>().is_err() {
            return Some("Must be an integer".to_owned());
        }
        None
    })
    .on_commit_cell(|a: &mut SheetApp, edit, kind, _| {
        a.apply_edit(edit.coord, edit.value.clone());
        a.cell_commits.push((kind, edit.clone()));
        a.undo_stack.push((kind, vec![edit]));
    })
    .on_commit_batch(|a: &mut SheetApp, edits, kind, _| {
        for e in &edits {
            a.apply_edit(e.coord, e.value.clone());
        }
        a.batch_commits.push((kind, edits.clone()));
        a.undo_stack.push((kind, edits));
    })
    .on_sort(|a: &mut SheetApp, col_id, dir, _| {
        a.sort_calls.push((col_id.to_owned(), dir));
        if let Some(dir) = dir {
            a.rows.sort_by(|l, r| {
                let ord = match col_id {
                    "name" => l.name.cmp(&r.name),
                    "qty" => l.qty.parse::<i64>().unwrap_or(0).cmp(&r.qty.parse::<i64>().unwrap_or(0)),
                    _ => l.id.cmp(&r.id),
                };
                if dir == SortDir::Descending { ord.reverse() } else { ord }
            });
        }
    });
    if custom {
        grid = grid.cell_editor(|_a, _coord, col, edit, k| {
            (col == "note").then(|| {
                TextInput::new(edit)
                    .plain()
                    .width(Some(80.0))
                    .height(22.0)
                    .label("Custom Note")
                    .on_edit(|a: &mut SheetApp| a.grid.editor_mut())
                    .build(k)
                    .key("custom-note-editor")
            })
        });
    }
    col().size(480.0, 220.0).child(grid.build(s, &k).h(220.0))
}

#[test]
fn editable_grid_emits_aria_grid_roles_coords_and_labeled_inline_textbox() {
    let mut rt = Runtime::new(SheetApp::new(4), sheet_view, (480.0, 220.0), Env::new(true, 1.0));
    settle(&mut rt);
    rt.update(|_, tx| tx.focus("sheet", true));
    settle(&mut rt);

    let tree = rt.accessibility_json();
    let grid = find_a11y(&tree, "sheet").expect("grid node");
    assert_eq!(grid["role"], "grid");
    assert_eq!(grid["name"], "Inventory");
    assert_eq!(grid["rowCount"], 5); // 1 header + 4 body rows
    assert_eq!(grid["columnCount"], 4);
    assert_eq!(grid["activeDescendant"], "sheet-cell-0-1");

    let r0 = find_a11y(&tree, "sheet-row-r0").expect("row 0");
    assert_eq!(r0["role"], "row");
    assert_eq!(r0["rowIndex"], 2);
    let c01 = find_a11y(r0, "sheet-cell-0-1").expect("cell (0,1)");
    assert_eq!(c01["role"], "grid-cell");
    assert_eq!(c01["columnIndex"], 2);

    // Enter inline editing on qty (0, 2) and enter an invalid string.
    rt.key(KeyEvent::from(Key::Right));
    settle(&mut rt);
    rt.key(KeyEvent::from(Key::Enter));
    settle(&mut rt);
    assert_eq!(rt.state.grid.editing_cell(), Some(CellCoord::new(0, 2)));

    rt.key(KeyEvent::from(Key::Text("abc".into())));
    rt.key(KeyEvent::from(Key::Enter));
    settle(&mut rt);
    assert!(rt.state.grid.is_editing(), "invalid qty blocks Enter commit");

    let edit_tree = rt.accessibility_json();
    let cell = find_a11y(&edit_tree, "sheet-cell-0-2").expect("editing gridcell");
    let input = find_role(cell, "text-input").expect("labeled inner textbox");
    assert_eq!(input["name"], "Qty, row 1");
    assert_eq!(input["description"], "Must be an integer");
}

#[test]
fn editable_grid_atomic_edit_paste_clear_callbacks_and_app_owned_undo() {
    let mut rt = Runtime::new(SheetApp::new(4), sheet_view, (480.0, 220.0), Env::new(true, 1.0));
    settle(&mut rt);
    rt.update(|_, tx| tx.focus("sheet", true));
    settle(&mut rt);

    // 1. Single-cell edit (Enter -> type -> Tab) fires on_commit_cell(Edit) once, NOT on_commit_batch.
    rt.key(KeyEvent::from(Key::Enter));
    settle(&mut rt);
    rt.key(KeyEvent::from(Key::Text("Renamed".into())));
    rt.key(KeyEvent::from(Key::Tab));
    settle(&mut rt);
    assert!(!rt.state.grid.is_editing());
    assert_eq!(rt.state.rows[0].name, "Renamed");
    assert_eq!(rt.state.grid.active_cell(), Some(CellCoord::new(0, 2)));
    assert_eq!(rt.state.cell_commits.len(), 1);
    assert_eq!(rt.state.cell_commits[0].0, GridCommitKind::Edit);
    assert_eq!(rt.state.cell_commits[0].1.previous, "Item 0");
    assert_eq!(rt.state.cell_commits[0].1.value, "Renamed");
    assert!(rt.state.batch_commits.is_empty(), "single Edit must not double-fire batch callback");

    // 2. Escape cancels edit without committing.
    rt.key(KeyEvent::from(Key::Function(2)));
    settle(&mut rt);
    rt.key(KeyEvent::from(Key::Text("999".into())));
    rt.key(KeyEvent::from(Key::Escape));
    settle(&mut rt);
    assert!(!rt.state.grid.is_editing());
    assert_eq!(rt.state.rows[0].qty, "10");
    assert_eq!(rt.state.cell_commits.len(), 1);

    // 3. Shift+Arrow selects a 2x2 block ((0,1)..=(1,2)) and Cmd/Ctrl+C copies 2D TSV.
    rt.key(KeyEvent::from(Key::Left)); // (0, 1)
    rt.key(KeyEvent { key: Key::Right, mods: Mods::SHIFT }); // (0,1)..=(0,2)
    rt.key(KeyEvent { key: Key::Down, mods: Mods::SHIFT }); // (0,1)..=(1,2)
    rt.key(KeyEvent { key: Key::Command('c'), mods: Mods::CMD });
    settle(&mut rt);
    let copied = rt.take_copy_request().expect("copy request");
    assert_eq!(copied.content().text(), "Renamed\t10\nItem 1\t20");

    // 4. Move to (2, 0) (col 0 is non-editable ID!) and paste a 2x2 TSV block via Cmd/Ctrl+V.
    //    Col 0 must be skipped; col 1 ("Name") receives the second column of the TSV atomically.
    rt.update(|s, _| s.grid.select_cell(CellCoord::new(2, 0)));
    settle(&mut rt);
    rt.key(KeyEvent { key: Key::Command('v'), mods: Mods::CMD });
    settle(&mut rt);
    let reads = rt.take_clipboard_read_requests();
    assert_eq!(reads.len(), 1);
    assert!(rt.complete_clipboard_read(
        reads[0].id,
        ClipboardContent::new("skip0\t\"Pasted\tTab\"\nskip1\tPasted2"),
    ));
    settle(&mut rt);
    assert_eq!(rt.state.rows[2].id, "r2", "non-editable ID column stays untouched");
    assert_eq!(rt.state.rows[3].id, "r3", "non-editable ID column stays untouched");
    assert_eq!(rt.state.rows[2].name, "Pasted\tTab");
    assert_eq!(rt.state.rows[3].name, "Pasted2");
    assert_eq!(rt.state.batch_commits.len(), 1);
    assert_eq!(rt.state.batch_commits[0].0, GridCommitKind::Paste);
    assert_eq!(rt.state.batch_commits[0].1.len(), 2);

    // 5. Select (2,1)..=(3,1) and press Delete -> atomic GridCommitKind::Clear batch.
    rt.update(|s, _| s.grid.select_cell(CellCoord::new(2, 1)));
    settle(&mut rt);
    rt.key(KeyEvent { key: Key::Down, mods: Mods::SHIFT });
    rt.key(KeyEvent::from(Key::Delete));
    settle(&mut rt);
    assert_eq!(rt.state.rows[2].name, "");
    assert_eq!(rt.state.rows[3].name, "");
    assert_eq!(rt.state.batch_commits.len(), 2);
    assert_eq!(rt.state.batch_commits[1].0, GridCommitKind::Clear);
    assert_eq!(rt.state.batch_commits[1].1.len(), 2);

    // 6. App-owned undo rolls back Clear, then Paste, then Edit atomically.
    rt.update(|s, _| s.undo_last());
    assert_eq!(rt.state.rows[2].name, "Pasted\tTab");
    assert_eq!(rt.state.rows[3].name, "Pasted2");
    rt.update(|s, _| s.undo_last());
    assert_eq!(rt.state.rows[2].name, "Item 2");
    assert_eq!(rt.state.rows[3].name, "Item 3");
    rt.update(|s, _| s.undo_last());
    assert_eq!(rt.state.rows[0].name, "Item 0");
}

#[test]
fn editable_grid_custom_cell_editor_wires_focus_cancel_commit_and_virtualized_traversal() {
    let mut app = SheetApp::new(80);
    app.use_custom_editor = true;
    app.grid.select_cell(CellCoord::new(0, 3));
    let mut rt = Runtime::new(app, sheet_view, (480.0, 220.0), Env::new(true, 1.0));
    settle(&mut rt);
    rt.update(|_, tx| tx.focus("sheet", true));
    settle(&mut rt);

    // Custom editor mounts and receives focus automatically via wrapped editor_key + Tx::focus_in.
    rt.key(KeyEvent::from(Key::Enter));
    settle(&mut rt);
    assert!(
        rt.elements().iter().any(|e| e.key.as_deref() == Some("custom-note-editor")),
        "custom cell_editor must mount in place of default TextInput"
    );
    assert!(rt.state.grid.editor().focused, "custom editor receives focus");

    // Typing then Escape cancels via built-in preview wrapper and returns focus to grid.
    rt.key(KeyEvent::from(Key::Text("discard-me".into())));
    rt.key(KeyEvent::from(Key::Escape));
    settle(&mut rt);
    assert!(!rt.state.grid.is_editing());
    assert_eq!(rt.state.rows[0].note, "note-0");

    // Re-opening, typing, and pressing Enter commits via built-in preview wrapper and moves down.
    rt.key(KeyEvent::from(Key::Enter));
    settle(&mut rt);
    rt.key(KeyEvent::from(Key::Text("custom-saved".into())));
    rt.key(KeyEvent::from(Key::Enter));
    settle(&mut rt);
    assert!(!rt.state.grid.is_editing());
    assert_eq!(rt.state.rows[0].note, "custom-saved");
    assert_eq!(rt.state.grid.active_cell(), Some(CellCoord::new(1, 3)));
    assert_eq!(rt.state.cell_commits.len(), 1);
    assert_eq!(rt.state.cell_commits[0].0, GridCommitKind::Edit);

    // Jump to unmounted row 79 via Cmd/Ctrl+End; virtualizer mounts row 79.
    rt.key(KeyEvent { key: Key::End, mods: Mods::CMD });
    settle(&mut rt);
    assert_eq!(rt.state.grid.active_cell(), Some(CellCoord::new(79, 3)));
    let tree = rt.accessibility_json();
    assert!(
        find_a11y(&tree, "sheet-row-r79").is_some(),
        "virtualized row 79 must mount after navigation reveal"
    );
    assert_eq!(find_a11y(&tree, "sheet").unwrap()["activeDescendant"], "sheet-cell-79-3");
}

#[test]
fn editable_grid_async_paste_uses_original_target_and_rejects_invalid_double_click_switch() {
    let mut rt = Runtime::new(SheetApp::new(4), sheet_view, (480.0, 220.0), Env::new(true, 1.0));
    settle(&mut rt);
    rt.update(|_, tx| tx.focus("sheet", true));
    settle(&mut rt);

    // 1. Trigger async Cmd/Ctrl+V at (2, 1), then move selection to (0, 3) before clipboard resolves.
    rt.update(|s, _| s.grid.select_cell(CellCoord::new(2, 1)));
    settle(&mut rt);
    rt.key(KeyEvent { key: Key::Command('v'), mods: Mods::CMD });
    settle(&mut rt);
    let reads = rt.take_clipboard_read_requests();
    assert_eq!(reads.len(), 1);

    rt.update(|s, _| s.grid.select_cell(CellCoord::new(0, 3)));
    settle(&mut rt);
    assert!(rt.complete_clipboard_read(reads[0].id, ClipboardContent::new("Anchored")));
    settle(&mut rt);
    assert_eq!(rt.state.rows[2].name, "Anchored", "paste must apply at captured PasteAt target");
    assert_eq!(rt.state.rows[0].note, "note-0", "moved selection must not hijack in-flight paste");

    // 2. Enter invalid text in qty (0, 2), then double-click cell (1, 1): switch must be rejected.
    rt.update(|s, _| s.grid.select_cell(CellCoord::new(0, 2)));
    settle(&mut rt);
    rt.key(KeyEvent::from(Key::Enter));
    settle(&mut rt);
    rt.key(KeyEvent::from(Key::Text("not-a-number".into())));
    settle(&mut rt);

    let target = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("sheet-cell-1-1"))
        .expect("cell (1,1) mounted");
    let (dx, dy) = (target.rect[0] + target.rect[2] * 0.5, target.rect[1] + target.rect[3] * 0.5);
    for _ in 0..2 {
        rt.pointer_move(dx, dy);
        rt.pointer_down(dx, dy);
        rt.pointer_up(dx, dy);
    }
    settle(&mut rt);
    assert_eq!(
        rt.state.grid.editing_cell(),
        Some(CellCoord::new(0, 2)),
        "double-clicking another cell must not bypass validation on the active invalid draft"
    );
    assert_eq!(rt.state.grid.validation_error(), Some("Must be an integer"));
    assert_eq!(rt.state.rows[0].qty, "10");

    // 3. Cancel invalid edit, select rows 1..=3, shrink rows to 2, and copy/cut/clear without panic.
    rt.key(KeyEvent::from(Key::Escape));
    settle(&mut rt);
    rt.update(|s, _| {
        s.grid.table_mut().cells_mut().select(CellCoord::new(1, 1));
        s.grid.table_mut().cells_mut().extend_to(CellCoord::new(3, 2));
        s.rows.truncate(2);
    });
    settle(&mut rt);
    rt.key(KeyEvent { key: Key::Command('c'), mods: Mods::CMD });
    settle(&mut rt);
    let copied = rt.take_copy_request().expect("clamped copy succeeds after row shrink");
    assert_eq!(copied.content().text(), "Item 1	20");

    rt.key(KeyEvent::from(Key::Delete));
    settle(&mut rt);
    assert_eq!(rt.state.rows[1].name, "");
    assert_eq!(rt.state.rows[1].qty, "");
}

fn click_at<S: 'static>(rt: &mut Runtime<S>, x: f32, y: f32) {
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(rt);
}

#[test]
fn editable_grid_header_sort_blocks_invalid_edit_and_commits_valid_draft_before_sorting() {
    let mut rt = Runtime::new(SheetApp::new(4), sheet_view, (480.0, 220.0), Env::new(true, 1.0));
    settle(&mut rt);
    rt.update(|_, tx| tx.focus("sheet", true));
    settle(&mut rt);

    // 1. Start editing qty (0, 2) with an invalid draft and click the sortable "Name" header.
    rt.key(KeyEvent::from(Key::Right));
    settle(&mut rt);
    rt.key(KeyEvent::from(Key::Enter));
    settle(&mut rt);
    rt.key(KeyEvent::from(Key::Text("not-int".into())));
    settle(&mut rt);

    let header = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("sheet-col-name"))
        .expect("sortable Name header");
    let (hx, hy) = (header.rect[0] + header.rect[2] * 0.5, header.rect[1] + header.rect[3] * 0.5);
    click_at(&mut rt, hx, hy);

    assert_eq!(rt.state.grid.table().sort(), None, "invalid draft must block TableState::sort mutation");
    assert!(rt.state.sort_calls.is_empty(), "invalid draft must block on_sort callback");
    assert_eq!(rt.state.grid.editing_cell(), Some(CellCoord::new(0, 2)));
    assert_eq!(rt.state.grid.validation_error(), Some("Must be an integer"));
    assert!(rt.state.grid.editor().focused, "invalid draft editor must stay focused after blocked sort");
    assert_eq!(rt.state.rows[0].qty, "10");

    // 2. Cancel invalid edit, edit name (0, 1) to "Zebra" (sorts last), and click "Name" header.
    rt.key(KeyEvent::from(Key::Escape));
    settle(&mut rt);
    rt.update(|s, _| s.grid.select_cell(CellCoord::new(0, 1)));
    settle(&mut rt);
    rt.key(KeyEvent::from(Key::Enter));
    settle(&mut rt);
    rt.key(KeyEvent::from(Key::Text("Zebra".into())));
    settle(&mut rt);

    click_at(&mut rt, hx, hy);

    assert!(!rt.state.grid.is_editing(), "valid draft commits before sorting");
    assert_eq!(rt.state.grid.table().sort(), Some(("name", SortDir::Ascending)));
    assert_eq!(rt.state.sort_calls, [("name".to_owned(), Some(SortDir::Ascending))]);
    assert_eq!(rt.state.cell_commits.len(), 1);
    assert_eq!(rt.state.cell_commits[0].1.coord, CellCoord::new(0, 1));
    assert_eq!(rt.state.cell_commits[0].1.value, "Zebra");
    let ordered: Vec<(&str, &str)> = rt.state.rows.iter().map(|r| (r.id.as_str(), r.name.as_str())).collect();
    assert_eq!(
        ordered,
        [("r1", "Item 1"), ("r2", "Item 2"), ("r3", "Item 3"), ("r0", "Zebra")],
        "valid draft must commit to pre-sort row r0 before rows reorder"
    );
}

#[test]
fn editable_grid_editing_cell_border_clicks_keep_inline_and_custom_editors_focused() {
    // 1. Default inline TextInput editor: clicking top, bottom, and right cell border/padding.
    let mut rt = Runtime::new(SheetApp::new(4), sheet_view, (480.0, 220.0), Env::new(true, 1.0));
    settle(&mut rt);
    rt.update(|_, tx| tx.focus("sheet", true));
    settle(&mut rt);

    rt.key(KeyEvent::from(Key::Enter));
    settle(&mut rt);
    rt.key(KeyEvent::from(Key::Text("Drafting".into())));
    settle(&mut rt);

    let cell = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("sheet-cell-0-1"))
        .expect("editing cell (0,1)")
        .rect;
    for (label, x, y) in [
        ("top", cell[0] + cell[2] * 0.5, cell[1] + 0.4),
        ("bottom", cell[0] + cell[2] * 0.5, cell[1] + cell[3] - 0.4),
        ("right", cell[0] + cell[2] - 0.4, cell[1] + cell[3] * 0.5),
    ] {
        click_at(&mut rt, x, y);
        assert_eq!(
            rt.state.grid.editing_cell(),
            Some(CellCoord::new(0, 1)),
            "{label} border click must keep inline editor open"
        );
        assert!(rt.state.grid.editor().focused, "{label} border click must keep inline editor focused");
        assert!(rt.state.cell_commits.is_empty(), "{label} border click must not prematurely commit");
    }
    rt.key(KeyEvent::from(Key::Text("!".into())));
    settle(&mut rt);
    assert_eq!(rt.state.grid.editor().text, "Drafting!");

    // 2. Custom cell editor: clicking top, bottom, and right cell border/padding keeps focus.
    let mut app = SheetApp::new(4);
    app.use_custom_editor = true;
    app.grid.select_cell(CellCoord::new(0, 3));
    let mut rt_custom = Runtime::new(app, sheet_view, (480.0, 220.0), Env::new(true, 1.0));
    settle(&mut rt_custom);
    rt_custom.update(|_, tx| tx.focus("sheet", true));
    settle(&mut rt_custom);

    rt_custom.key(KeyEvent::from(Key::Enter));
    settle(&mut rt_custom);
    rt_custom.key(KeyEvent::from(Key::Text("CustomDraft".into())));
    settle(&mut rt_custom);

    let ccell = rt_custom
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("sheet-cell-0-3"))
        .expect("custom editing cell (0,3)")
        .rect;
    for (label, x, y) in [
        ("top", ccell[0] + ccell[2] * 0.5, ccell[1] + 1.0),
        ("bottom", ccell[0] + ccell[2] * 0.5, ccell[1] + ccell[3] - 1.0),
        ("right", ccell[0] + ccell[2] - 2.0, ccell[1] + ccell[3] * 0.5),
    ] {
        click_at(&mut rt_custom, x, y);
        assert_eq!(
            rt_custom.state.grid.editing_cell(),
            Some(CellCoord::new(0, 3)),
            "{label} border click must keep custom editor open"
        );
        assert!(rt_custom.state.grid.editor().focused, "{label} border click must keep custom editor focused");
        assert!(rt_custom.state.cell_commits.is_empty(), "{label} border click must not prematurely commit");
    }
    rt_custom.key(KeyEvent::from(Key::Text("!".into())));
    settle(&mut rt_custom);
    assert_eq!(rt_custom.state.grid.editor().text, "CustomDraft!");
}
