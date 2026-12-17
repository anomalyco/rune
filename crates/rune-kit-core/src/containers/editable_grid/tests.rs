use std::borrow::Cow;
use std::cell::Cell;

use rune::{ClipboardContent, Cx, El, Env, Key, KeyEvent, Mods, PhysicalInput, Runtime, col};

use super::*;
use crate::containers::table::SortDir;
use crate::{Kit, TextInput};

fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v.get("key").and_then(|k| k.as_str()) == Some(key) {
        return Some(v);
    }
    v.get("children")?.as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn find_role<'a>(v: &'a rune::rune_json::Value, role: &str) -> Option<&'a rune::rune_json::Value> {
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

const AUDIT_COLS: [&str; 4] = ["id", "name", "qty", "note"];

struct ProbeApp {
    rows: Vec<RowData>,
    grid: GridEditState,
    builds: Cell<usize>,
    validate_calls: Cell<usize>,
    row_id_calls: Cell<usize>,
    editable_calls: Cell<usize>,
    cell_text_calls: Cell<usize>,
    cell_commits: Vec<(GridCommitKind, GridCellEdit)>,
    batch_commits: Vec<(GridCommitKind, Vec<GridCellEdit>)>,
    selects: Vec<(CellCoord, Option<CellCoord>)>,
    sorts: Vec<(String, Option<SortDir>)>,
    chain_on_commit: Option<CellCoord>,
    chain_on_batch: Option<CellCoord>,
    chain_on_select: Option<CellCoord>,
}

impl ProbeApp {
    fn new(count: usize) -> Self {
        let rows = (0..count)
            .map(|i| RowData {
                id: format!("r{i}"),
                name: format!("Item {i}"),
                qty: format!("{}", (i + 1) * 10),
                note: format!("note-{i}"),
            })
            .collect();
        let mut grid = GridEditState::new().key("audit-grid");
        grid.select_cell(CellCoord::new(0, 1));
        Self {
            rows,
            grid,
            builds: Cell::new(0),
            validate_calls: Cell::new(0),
            row_id_calls: Cell::new(0),
            editable_calls: Cell::new(0),
            cell_text_calls: Cell::new(0),
            cell_commits: Vec::new(),
            batch_commits: Vec::new(),
            selects: Vec::new(),
            sorts: Vec::new(),
            chain_on_commit: None,
            chain_on_batch: None,
            chain_on_select: None,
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

    fn begin_chained(&mut self, next: CellCoord, tx: &mut rune::Tx) {
        let initial = self.value_at(next.row, AUDIT_COLS[next.col]);
        let rid = self.rows[next.row].id.clone();
        self.grid.begin_edit(next, initial, None, Some(&rid), Some(tx));
    }
}

fn probe_view(s: &ProbeApp, _: &mut Cx<ProbeApp>) -> El {
    s.builds.set(s.builds.get() + 1);
    let k = Kit::neutral(true);
    let grid = EditableGrid::new(
        |a: &ProbeApp| &a.grid,
        |a: &mut ProbeApp| &mut a.grid,
        |a: &ProbeApp| a.rows.len(),
        |a: &ProbeApp, i| {
            assert_eq!(a.grid.grid_key(), "audit-grid", "row_id saw wiped GridEditState");
            a.row_id_calls.set(a.row_id_calls.get() + 1);
            Cow::Borrowed(a.rows[i].id.as_str())
        },
    )
    .name("Audit")
    .column(GridColumn::new("id", "ID").width(64.0).editable(false))
    .column(GridColumn::new("name", "Name").flex(1.0).sortable())
    .column(GridColumn::new("qty", "Qty").width(80.0))
    .column(GridColumn::new("note", "Note").flex(1.0))
    .editable(|a: &ProbeApp, _coord, _col| {
        assert_eq!(a.grid.grid_key(), "audit-grid", "editable saw wiped GridEditState");
        a.editable_calls.set(a.editable_calls.get() + 1);
        true
    })
    .cell_text(|a: &ProbeApp, row, col| {
        assert_eq!(a.grid.grid_key(), "audit-grid", "cell_text saw wiped GridEditState");
        a.cell_text_calls.set(a.cell_text_calls.get() + 1);
        a.value_at(row, col)
    })
    .validate(|a: &ProbeApp, coord, col, draft| {
        assert_eq!(a.grid.grid_key(), "audit-grid", "validate saw wiped GridEditState");
        assert_eq!(a.grid.editing_cell(), Some(coord), "validate saw mismatched editing_cell");
        assert_eq!(col, AUDIT_COLS[coord.col], "validate saw stale column id");
        assert_eq!(a.grid.editor().text, draft, "validate saw mismatched editor text");
        a.validate_calls.set(a.validate_calls.get() + 1);
        None
    })
    .on_commit_cell(|a: &mut ProbeApp, edit, kind, tx| {
        assert_eq!(a.grid.grid_key(), "audit-grid", "on_commit_cell saw wiped GridEditState");
        assert_eq!(a.grid.editing_cell(), None, "on_commit_cell expects Navigating phase");
        a.apply_edit(edit.coord, edit.value.clone());
        a.cell_commits.push((kind, edit));
        if let Some(next) = a.chain_on_commit.take() {
            a.begin_chained(next, tx);
        }
    })
    .on_commit_batch(|a: &mut ProbeApp, edits, kind, tx| {
        assert_eq!(a.grid.grid_key(), "audit-grid", "on_commit_batch saw wiped GridEditState");
        for e in &edits {
            a.apply_edit(e.coord, e.value.clone());
        }
        a.batch_commits.push((kind, edits));
        if let Some(next) = a.chain_on_batch.take() {
            a.begin_chained(next, tx);
        }
    })
    .on_select(|a: &mut ProbeApp, coord, _| {
        assert_eq!(a.grid.grid_key(), "audit-grid", "on_select saw wiped GridEditState");
        a.selects.push((coord, a.grid.editing_cell()));
        if let Some(next) = a.chain_on_select.take() {
            a.grid.select_cell(next);
        }
    })
    .on_sort(|a: &mut ProbeApp, col_id, dir, _| {
        assert_eq!(a.grid.grid_key(), "audit-grid", "on_sort saw wiped GridEditState");
        a.sorts.push((col_id.to_owned(), dir));
    });
    col().size(480.0, 220.0).child(grid.build(s, &k).h(220.0))
}

fn center_of<S: 'static>(rt: &Runtime<S>, key: &str) -> (f32, f32) {
    let r = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("expected element {key:?}"))
        .rect;
    (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5)
}

fn start_probe_runtime(count: usize) -> Runtime<ProbeApp> {
    let mut rt = Runtime::new(ProbeApp::new(count), probe_view, (480.0, 220.0), Env::new(true, 1.0));
    rt.window_focus(true);
    settle(&mut rt);
    rt.update(|_, tx| tx.focus("audit-grid", true));
    settle(&mut rt);
    rt
}

#[test]
fn editable_grid_callbacks_observe_intact_grid_state_across_all_handlers() {
    let mut rt = start_probe_runtime(4);

    // 1. Inline editor on_change and Enter preview-key commit both see intact GridEditState.
    rt.key(KeyEvent::from(Key::Enter));
    settle(&mut rt);
    let vc = rt.state.validate_calls.get();
    rt.key(KeyEvent::from(Key::Text("X".into())));
    settle(&mut rt);
    assert!(rt.state.validate_calls.get() > vc, "on_change must invoke validate");

    let (vc, rc) = (rt.state.validate_calls.get(), rt.state.row_id_calls.get());
    rt.key(KeyEvent::from(Key::Enter));
    settle(&mut rt);
    assert!(rt.state.validate_calls.get() > vc, "Enter commit must invoke validate");
    assert!(rt.state.row_id_calls.get() > rc, "Enter commit must invoke row_id");
    assert_eq!(rt.state.rows[0].name, "X");
    assert_eq!(rt.state.grid.active_cell(), Some(CellCoord::new(1, 1)));

    // 2. Editor blur (commit_on_editor_leave) commits while exposing intact GridEditState.
    rt.key(KeyEvent::from(Key::Enter));
    settle(&mut rt);
    rt.key(KeyEvent::from(Key::Text("BlurVal".into())));
    settle(&mut rt);
    let vc = rt.state.validate_calls.get();
    rt.physical_input(PhysicalInput::FocusLost);
    settle(&mut rt);
    assert!(rt.state.validate_calls.get() > vc, "blur commit must invoke validate");
    assert_eq!(rt.state.rows[1].name, "BlurVal");
    assert!(!rt.state.grid.is_editing());

    // 3. Cell-switch click (commit_before_cell_switch) and header sort (commit_before_sort).
    rt.window_focus(true);
    rt.update(|_, tx| tx.focus("audit-grid", true));
    settle(&mut rt);
    rt.key(KeyEvent::from(Key::Enter));
    settle(&mut rt);
    rt.key(KeyEvent::from(Key::Text("SwitchVal".into())));
    settle(&mut rt);
    let vc = rt.state.validate_calls.get();
    let (cx, cy) = center_of(&rt, "audit-grid-cell-2-1");
    click_at(&mut rt, cx, cy);
    assert!(rt.state.validate_calls.get() > vc, "cell switch must invoke validate");
    assert_eq!(rt.state.rows[1].name, "SwitchVal");
    assert_eq!(rt.state.grid.active_cell(), Some(CellCoord::new(2, 1)));

    rt.key(KeyEvent::from(Key::Enter));
    settle(&mut rt);
    rt.key(KeyEvent::from(Key::Text("SortVal".into())));
    settle(&mut rt);
    let vc = rt.state.validate_calls.get();
    let (hx, hy) = center_of(&rt, "audit-grid-col-name");
    click_at(&mut rt, hx, hy);
    assert!(rt.state.validate_calls.get() > vc, "sort commit must invoke validate");
    assert_eq!(rt.state.rows[2].name, "SortVal");
    assert_eq!(rt.state.sorts, [("name".to_owned(), Some(SortDir::Ascending))]);

    // 4. Double-press starts editing directly without taking GridEditState.
    let (dx, dy) = center_of(&rt, "audit-grid-cell-0-1");
    for _ in 0..2 {
        rt.pointer_move(dx, dy);
        rt.pointer_down(dx, dy);
        rt.pointer_up(dx, dy);
    }
    settle(&mut rt);
    assert_eq!(rt.state.grid.editing_cell(), Some(CellCoord::new(0, 1)));
    assert_eq!(rt.state.grid.editor().text, "X");
    rt.key(KeyEvent::from(Key::Escape));
    settle(&mut rt);

    // 5. Navigation, copy/cut/clear, and printable activation all see intact GridEditState.
    rt.update(|_, tx| tx.focus("audit-grid", true));
    settle(&mut rt);
    let (ec, tc, rc) = (
        rt.state.editable_calls.get(),
        rt.state.cell_text_calls.get(),
        rt.state.row_id_calls.get(),
    );
    rt.key(KeyEvent::from(Key::Down));
    rt.key(KeyEvent::from(Key::Tab));
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::SHIFT });
    rt.key(KeyEvent { key: Key::Command('c'), mods: Mods::CMD });
    settle(&mut rt);
    assert_eq!(rt.take_copy_request().expect("copy TSV").content().text(), "10");

    rt.key(KeyEvent { key: Key::Command('x'), mods: Mods::CMD });
    rt.key(KeyEvent::from(Key::Down));
    rt.key(KeyEvent::from(Key::Delete));
    rt.key(KeyEvent::from(Key::Text("7".into())));
    settle(&mut rt);
    assert_eq!(rt.state.rows[0].qty, "");
    assert_eq!(rt.state.rows[1].qty, "");
    assert_eq!(rt.state.batch_commits.len(), 2);
    assert_eq!(rt.state.grid.editing_cell(), Some(CellCoord::new(1, 2)));
    assert_eq!(rt.state.grid.editor().text, "7");
    assert!(rt.state.editable_calls.get() > ec);
    assert!(rt.state.cell_text_calls.get() > tc);
    assert!(rt.state.row_id_calls.get() > rc);
}

#[test]
fn editable_grid_preserves_reentrant_state_mutations_in_callbacks() {
    let mut rt = start_probe_runtime(4);

    // 1. Tab commit callback opens the next cell editor re-entrantly without being overwritten.
    rt.key(KeyEvent::from(Key::Enter));
    settle(&mut rt);
    rt.key(KeyEvent::from(Key::Text("Chained".into())));
    settle(&mut rt);
    rt.state.chain_on_commit = Some(CellCoord::new(0, 2));
    rt.key(KeyEvent::from(Key::Tab));
    settle(&mut rt);
    assert_eq!(rt.state.rows[0].name, "Chained");
    assert_eq!(rt.state.grid.editing_cell(), Some(CellCoord::new(0, 2)));
    assert_eq!(rt.state.grid.editor().text, "10");
    assert_eq!(rt.state.selects.last(), Some(&(CellCoord::new(0, 2), Some(CellCoord::new(0, 2)))));

    // 2. Blur commit callback opens the next cell editor re-entrantly without being overwritten.
    rt.update(|s, tx| {
        s.grid.cancel_edit(false, None);
        s.grid.select_cell(CellCoord::new(0, 2));
        tx.focus("audit-grid", true);
    });
    settle(&mut rt);
    rt.key(KeyEvent::from(Key::Enter));
    settle(&mut rt);
    rt.key(KeyEvent::from(Key::Text("42".into())));
    settle(&mut rt);
    rt.state.chain_on_commit = Some(CellCoord::new(0, 3));
    rt.physical_input(PhysicalInput::FocusLost);
    settle(&mut rt);
    assert_eq!(rt.state.rows[0].qty, "42");
    assert_eq!(rt.state.grid.editing_cell(), Some(CellCoord::new(0, 3)));
    assert_eq!(rt.state.grid.editor().text, "note-0");

    // 3. Batch clear callback opens an edit and on_select redirects the active cell.
    rt.window_focus(true);
    rt.update(|s, tx| {
        s.grid.cancel_edit(false, None);
        s.grid.select_cell(CellCoord::new(1, 1));
        tx.focus("audit-grid", true);
    });
    settle(&mut rt);
    rt.state.chain_on_batch = Some(CellCoord::new(1, 2));
    rt.key(KeyEvent::from(Key::Delete));
    settle(&mut rt);
    assert_eq!(rt.state.rows[1].name, "");
    assert_eq!(rt.state.grid.editing_cell(), Some(CellCoord::new(1, 2)));
    assert_eq!(rt.state.grid.editor().text, "20");

    rt.update(|s, tx| {
        s.grid.cancel_edit(false, None);
        tx.focus("audit-grid", true);
    });
    settle(&mut rt);
    rt.state.chain_on_select = Some(CellCoord::new(3, 3));
    rt.key(KeyEvent::from(Key::Right));
    settle(&mut rt);
    assert_eq!(rt.state.grid.active_cell(), Some(CellCoord::new(3, 3)));
}

#[test]
fn editable_grid_post_commit_blur_uses_live_only_and_active_blur_rebuilds() {
    // 1. Active-edit blur commits the draft and rebuilds the view.
    let mut rt = start_probe_runtime(4);
    rt.key(KeyEvent::from(Key::Enter));
    settle(&mut rt);
    rt.key(KeyEvent::from(Key::Text("CommittedOnBlur".into())));
    settle(&mut rt);
    rt.check_live_only(false);
    let (commits, builds, skips) = (rt.stats.commits, rt.state.builds.get(), rt.live_only_events());
    rt.physical_input(PhysicalInput::FocusLost);
    rt.frame(0.0);
    assert!(!rt.state.grid.is_editing());
    assert_eq!(rt.state.rows[0].name, "CommittedOnBlur");
    assert_eq!(rt.state.cell_commits.len(), 1);
    assert!(rt.stats.commits > commits, "active-edit blur must commit a rebuild");
    assert!(rt.state.builds.get() > builds, "active-edit blur must rebuild the view");
    assert_eq!(rt.live_only_events(), skips, "active-edit blur must not be live_only");

    // 2. Post-commit blur calls tx.live_only() and triggers 0 extra rebuilds or commits.
    let mut post_commit = start_probe_runtime(4);
    post_commit.key(KeyEvent::from(Key::Enter));
    settle(&mut post_commit);
    post_commit.key(KeyEvent::from(Key::Text("AlreadyDone".into())));
    settle(&mut post_commit);
    post_commit.check_live_only(false);
    assert!(
        post_commit.state.grid.commit_edit(4, 4, GridMove::Stay, false, None, |_| "r0".into(), None).is_some()
    );
    let (commits, builds, skips) = (
        post_commit.stats.commits,
        post_commit.state.builds.get(),
        post_commit.live_only_events(),
    );
    post_commit.physical_input(PhysicalInput::FocusLost);
    post_commit.frame(0.0);
    assert!(post_commit.state.cell_commits.is_empty(), "post-commit blur must not double-commit");
    assert_eq!(post_commit.stats.commits, commits, "post-commit blur must add 0 commits");
    assert_eq!(post_commit.state.builds.get(), builds, "post-commit blur must add 0 rebuilds");
    assert_eq!(post_commit.live_only_events(), skips + 1, "post-commit blur must call tx.live_only()");

    // 3. Post-cancel blur and stale-cell blur after re-opening another cell also stay live_only.
    let mut post_cancel = start_probe_runtime(4);
    post_cancel.key(KeyEvent::from(Key::Enter));
    settle(&mut post_cancel);
    post_cancel.check_live_only(false);
    post_cancel.state.grid.cancel_edit(false, None);
    let (commits, builds, skips) = (
        post_cancel.stats.commits,
        post_cancel.state.builds.get(),
        post_cancel.live_only_events(),
    );
    post_cancel.physical_input(PhysicalInput::FocusLost);
    post_cancel.frame(0.0);
    assert_eq!(post_cancel.stats.commits, commits, "post-cancel blur must add 0 commits");
    assert_eq!(post_cancel.state.builds.get(), builds, "post-cancel blur must add 0 rebuilds");
    assert_eq!(post_cancel.live_only_events(), skips + 1, "post-cancel blur must call tx.live_only()");

    let mut switched = start_probe_runtime(4);
    switched.key(KeyEvent::from(Key::Enter));
    settle(&mut switched);
    switched.check_live_only(false);
    switched.state.grid.begin_edit(CellCoord::new(0, 2), "10", None, None, None);
    let (commits, builds, skips) = (
        switched.stats.commits,
        switched.state.builds.get(),
        switched.live_only_events(),
    );
    switched.physical_input(PhysicalInput::FocusLost);
    switched.frame(0.0);
    assert_eq!(switched.state.grid.editing_cell(), Some(CellCoord::new(0, 2)));
    assert_eq!(switched.stats.commits, commits, "stale-cell blur must add 0 commits");
    assert_eq!(switched.state.builds.get(), builds, "stale-cell blur must add 0 rebuilds");
    assert_eq!(switched.live_only_events(), skips + 1, "stale-cell blur must call tx.live_only()");
}

#[test]
fn editable_grid_double_press_keeps_chained_edit_and_ignores_stale_editor_callbacks() {
    let mut rt = start_probe_runtime(4);
    let (dx, dy) = center_of(&rt, "audit-grid-cell-1-1");
    rt.pointer_move(dx, dy);
    rt.pointer_down(dx, dy);
    rt.pointer_up(dx, dy);
    rt.pointer_down(dx, dy);
    rt.frame(0.0); // Drain press_on_down clicks before arming the edit committed on release.
    rt.state.grid.begin_edit(CellCoord::new(0, 1), "Item 0", Some("Dirty".into()), None, None);
    rt.state.chain_on_commit = Some(CellCoord::new(0, 3));
    rt.pointer_up(dx, dy);
    settle(&mut rt);
    assert_eq!(rt.state.rows[0].name, "Dirty");
    assert_eq!(rt.state.grid.editing_cell(), Some(CellCoord::new(0, 3)));
    assert_eq!(rt.state.grid.editor().text, "note-0");

    let open_then_switch = || {
        let mut r = start_probe_runtime(4);
        r.key(KeyEvent::from(Key::Enter));
        settle(&mut r);
        r.state.grid.begin_edit(CellCoord::new(0, 2), "10", Some("99".into()), None, None);
        r
    };
    let mut kp = open_then_switch();
    let vc = kp.state.validate_calls.get();
    kp.key(KeyEvent::from(Key::Enter));
    kp.frame(0.0);
    assert_eq!((kp.state.grid.editing_cell(), kp.state.grid.editor().text.as_str()), (Some(CellCoord::new(0, 2)), "99"));
    assert_eq!((kp.state.rows[0].qty.as_str(), kp.state.cell_commits.len(), kp.state.validate_calls.get()), ("10", 0, vc));

    let mut chg = open_then_switch();
    assert!(!chg.state.grid.validate_draft(|_, _| Some("keep".into())));
    let vc = chg.state.validate_calls.get();
    chg.key(KeyEvent::from(Key::Text("5".into())));
    chg.frame(0.0);
    assert_eq!((chg.state.grid.editor().text.as_str(), chg.state.validate_calls.get()), ("995", vc));
    assert_eq!(chg.state.grid.validation_error(), Some("keep"));
}
