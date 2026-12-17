use std::borrow::Cow;

use rune::machine::Effects;
use rune::{
    Cx, El, Env, Ime, Key, KeyEvent, Mods, Runtime, col, row, text, text_input,
};

use super::*;

fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v.get("key").and_then(|k| k.as_str()) == Some(key) {
        return Some(v);
    }
    v.get("children")?.as_array()?.iter().find_map(|c| find_a11y(c, key))
}

#[test]
fn tsv_round_trip_handles_quoted_tabs_newlines_quotes_and_trailing_crlf() {
    let matrix = vec![
        vec!["plain", "has\ttab", "line1\nline2"],
        vec!["he said \"hi\"", "", "mix\t\"q\"\nend"],
    ];
    let tsv = format_tsv(&matrix);
    assert_eq!(
        tsv,
        "plain\t\"has\ttab\"\t\"line1\nline2\"\n\"he said \"\"hi\"\"\"\t\t\"mix\t\"\"q\"\"\nend\""
    );
    let parsed = parse_tsv(&tsv);
    let expected: Vec<Vec<String>> = matrix
        .into_iter()
        .map(|r| r.into_iter().map(str::to_owned).collect())
        .collect();
    assert_eq!(parsed, expected);

    // Spreadsheet trailing CRLF terminator must not synthesize an extra blank row.
    assert_eq!(
        parse_tsv("a\tb\r\nc\td\r\n"),
        vec![vec!["a", "b"], vec!["c", "d"]]
    );
    assert_eq!(parse_tsv(""), Vec::<Vec<String>>::new());
    assert_eq!(parse_tsv("\t"), vec![vec!["", ""]]);
    assert_eq!(parse_tsv("\"a\r\nb\"\t\"\""), vec![vec!["a\r\nb", ""]]);

    // format_tsv_range normalizes inverted corners.
    let ranged = format_tsv_range(CellCoord::new(2, 1), CellCoord::new(1, 0), |c| {
        format!("r{}c{}", c.row, c.col)
    });
    assert_eq!(ranged, "r1c0\tr1c1\nr2c0\tr2c1");

    // Empty single-cell and trailing single-column blank rows round-trip losslessly.
    let single_empty = vec![vec![String::new()]];
    let single_tsv = format_tsv(&single_empty);
    assert_eq!(single_tsv, "\"\"");
    assert_eq!(parse_tsv(&single_tsv), single_empty);
    assert_eq!(
        format_tsv_range(CellCoord::new(0, 0), CellCoord::new(0, 0), |_| String::new()),
        "\"\""
    );

    let trailing_blank = vec![vec!["a".to_owned()], vec![String::new()]];
    let trailing_tsv = format_tsv(&trailing_blank);
    assert_eq!(trailing_tsv, "a\n\"\"");
    assert_eq!(parse_tsv(&trailing_tsv), trailing_blank);

    let two_blank_rows = vec![vec![String::new()], vec![String::new()]];
    let two_blank_tsv = format_tsv(&two_blank_rows);
    assert_eq!(two_blank_tsv, "\"\"\n\"\"");
    assert_eq!(parse_tsv(&two_blank_tsv), two_blank_rows);
    assert_eq!(
        format_tsv_range(CellCoord::new(0, 0), CellCoord::new(1, 0), |_| String::new()),
        "\"\"\n\"\""
    );
}

#[test]
fn tsv_paste_clips_to_bounds_and_supports_single_value_fill_paste() {
    // 2x2 block pasted at (1, 1) in a 2x2 grid clips to only (1, 1).
    let clipped = plan_tsv_paste(CellCoord::new(1, 1), 2, 2, "x\ty\nz\tw");
    assert_eq!(clipped, vec![(CellCoord::new(1, 1), "x".to_owned())]);

    // 1x1 value pasted over a 2x2 selection fills every cell in the selection.
    let filled = plan_tsv_paste_in_range(
        CellCoord::new(0, 0),
        Some((CellCoord::new(1, 0), CellCoord::new(2, 1))),
        4,
        3,
        "42",
    );
    assert_eq!(
        filled,
        vec![
            (CellCoord::new(1, 0), "42".to_owned()),
            (CellCoord::new(1, 1), "42".to_owned()),
            (CellCoord::new(2, 0), "42".to_owned()),
            (CellCoord::new(2, 1), "42".to_owned()),
        ]
    );
}

#[test]
fn step_grid_edit_machine_enforces_lifecycle_and_validation_gate() {
    let mut phase = GridEditPhase::Navigating;
    let c = CellCoord::new(1, 2);

    // Begin without replace_with selects all initial text.
    let eff = step_grid_edit(
        &mut phase,
        GridEditEvent::Begin { cell: c, initial: "hello".into(), replace_with: None },
    );
    assert_eq!(
        phase,
        GridEditPhase::Editing { cell: c, initial: "hello".into(), invalid: None }
    );
    assert_eq!(
        eff,
        Effects::one(GridEditEffect::FocusEditor {
            cell: c,
            text: "hello".into(),
            select_all: true,
        })
    );

    // Mark invalid: commit is rejected and stays in Editing.
    let eff = step_grid_edit(&mut phase, GridEditEvent::SetValidation(Some("required".into())));
    assert!(eff.is_empty());
    let blocked = step_grid_edit(
        &mut phase,
        GridEditEvent::Commit { value: "".into(), after: GridMove::NextRow },
    );
    assert!(blocked.is_empty());
    assert!(matches!(phase, GridEditPhase::Editing { invalid: Some(_), .. }));

    // Clear validation error: commit succeeds and returns to Navigating.
    let _ = step_grid_edit(&mut phase, GridEditEvent::SetValidation(None));
    let committed = step_grid_edit(
        &mut phase,
        GridEditEvent::Commit { value: "world".into(), after: GridMove::NextRow },
    );
    assert_eq!(phase, GridEditPhase::Navigating);
    assert_eq!(
        committed,
        Effects::two(
            GridEditEffect::Commit {
                cell: c,
                previous: "hello".into(),
                value: "world".into(),
                after: GridMove::NextRow,
            },
            GridEditEffect::FocusGrid { cell: c },
        )
    );

    // Printable replace_with starts with select_all = false; Cancel returns FocusGrid.
    let eff = step_grid_edit(
        &mut phase,
        GridEditEvent::Begin {
            cell: c,
            initial: "world".into(),
            replace_with: Some("9".into()),
        },
    );
    assert_eq!(
        eff,
        Effects::one(GridEditEffect::FocusEditor {
            cell: c,
            text: "9".into(),
            select_all: false,
        })
    );
    let cancelled = step_grid_edit(&mut phase, GridEditEvent::Cancel);
    assert_eq!(phase, GridEditPhase::Navigating);
    assert_eq!(cancelled, Effects::one(GridEditEffect::FocusGrid { cell: c }));
}

#[test]
fn step_cell_coord_wraps_tab_and_clamps_rows() {
    assert_eq!(step_cell_coord(CellCoord::new(0, 0), GridMove::NextCell, 2, 2), Some(CellCoord::new(0, 1)));
    assert_eq!(step_cell_coord(CellCoord::new(0, 1), GridMove::NextCell, 2, 2), Some(CellCoord::new(1, 0)));
    assert_eq!(step_cell_coord(CellCoord::new(1, 1), GridMove::NextCell, 2, 2), None);
    assert_eq!(step_cell_coord(CellCoord::new(1, 0), GridMove::PrevCell, 2, 2), Some(CellCoord::new(0, 1)));
    assert_eq!(step_cell_coord(CellCoord::new(0, 0), GridMove::PrevCell, 2, 2), None);
    assert_eq!(step_cell_coord(CellCoord::new(0, 1), GridMove::NextRow, 2, 2), Some(CellCoord::new(1, 1)));
    assert_eq!(step_cell_coord(CellCoord::new(1, 1), GridMove::NextRow, 2, 2), None);
    assert_eq!(step_cell_coord(CellCoord::new(1, 1), GridMove::PrevRow, 2, 2), Some(CellCoord::new(0, 1)));
    assert_eq!(step_cell_coord(CellCoord::new(0, 1), GridMove::PrevRow, 2, 2), None);
    assert_eq!(step_cell_coord(CellCoord::new(0, 0), GridMove::NextCell, 0, 2), None);
}

#[test]
fn grid_edit_state_virtual_cell_traversal_validation_and_focus_in_runtime() {
    struct App {
        grid: GridEditState,
        cells: Vec<[String; 2]>,
        committed: Vec<GridCellEdit>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let editing = s.grid.editing_cell();
        let editor_key = s.grid.editor_key();
        let grid_key = s.grid.grid_key().to_owned();
        let root = Table::new(grid_key.clone())
            .label("Sheet")
            .role(TableRole::Grid)
            .container(col().size(280.0, 120.0))
            .column(TableColumnSpec::new("a", "A"))
            .column(TableColumnSpec::new("b", "B"))
            .row_count(s.cells.len())
            .estimated_row_height(24.0)
            .state(|a: &App| a.grid.table(), |a: &mut App| a.grid.table_mut())
            .row_id(|_: &App, i| Cow::Owned(format!("r{i}")))
            .render_header(|h| row().size(120.0, 24.0).child(text(h.column.label.clone())))
            .render_row(move |a: &App, r| {
                let mut line = row().size(240.0, 24.0);
                for col_i in 0..2 {
                    let coord = CellCoord::new(r.index, col_i);
                    let cell_el = if editing == Some(coord) {
                        let editor = text_input(a.grid.editor(), rune::TextStyle::new(13.0, 400.0))
                            .single_line()
                            .key(editor_key.clone())
                            .size(120.0, 24.0)
                            .label(format!("Cell {},{}", r.index + 1, col_i + 1))
                            .on_edit(|a: &mut App| a.grid.editor_mut())
                            .on_key_preview(|a: &mut App, ev, tx| {
                                let rows = a.cells.len();
                                let validator = |_c: CellCoord, val: &str| {
                                    val.trim().is_empty().then(|| "cannot be empty".to_owned())
                                };
                                match a.grid.handle_editor_key_preview(
                                    ev,
                                    rows,
                                    2,
                                    Some(&validator),
                                    |i| format!("r{i}"),
                                    tx,
                                ) {
                                    GridEditorKeyOutcome::PassToEditor => false,
                                    GridEditorKeyOutcome::Consumed => true,
                                    GridEditorKeyOutcome::Committed(out) => {
                                        if let Some(edit) = out.edit {
                                            a.cells[edit.coord.row][edit.coord.col] = edit.value.clone();
                                            a.committed.push(edit);
                                        }
                                        true
                                    }
                                }
                            });
                        aria_cell_selected(
                            row().key(r.cell_key(col_i)).size(120.0, 24.0).child(editor),
                            true,
                            Some(col_i + 1),
                            None,
                            Some(true),
                        )
                    } else {
                        r.cell(
                            row().size(120.0, 24.0).child(text(a.cells[r.index][col_i].clone())),
                            col_i,
                        )
                    };
                    line = line.child(cell_el);
                }
                line
            })
            .build(s.grid.table());

        root.on_key(|a: &mut App, ev, tx| {
            let rows = a.cells.len();
            let dir = tx.key_direction();
            let vals: Vec<[String; 2]> = a.cells.clone();
            let action = a.grid.handle_navigation_key(
                ev,
                dir,
                rows,
                2,
                4,
                |_| true,
                |c| vals[c.row][c.col].clone(),
                |i| format!("r{i}"),
                tx,
            );
            !matches!(action, GridEditKeyAction::Ignored)
        })
    }

    let cells: Vec<[String; 2]> = (0..60).map(|i| [format!("a{i}"), format!("b{i}")]).collect();
    let mut grid = GridEditState::new().key("sheet");
    grid.select_cell(CellCoord::new(0, 0));
    let mut rt = Runtime::new(
        App { grid, cells, committed: Vec::new() },
        view,
        (280.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("sheet", true));
    rt.frame(0.0);

    // Verify aria-activedescendant targets cell (0, 0).
    let a11y = rt.accessibility_json();
    let grid_node = find_a11y(&a11y, "sheet").expect("sheet grid");
    assert_eq!(grid_node["activeDescendant"], "sheet-cell-0-0");

    // F2 enters edit mode and focuses the single inline editor via Tx::focus_in.
    rt.key(KeyEvent::from(Key::Function(2)));
    rt.frame(0.0);
    assert_eq!(rt.state.grid.editing_cell(), Some(CellCoord::new(0, 0)));
    assert!(rt.state.grid.editor().focused);
    assert_eq!(rt.state.grid.editor().selected(), "a0");

    // Escape cancels edit without committing and restores focus to the grid.
    rt.key(KeyEvent::from(Key::Escape));
    rt.frame(0.0);
    assert!(!rt.state.grid.is_editing());
    assert!(rt.state.committed.is_empty());

    // Enter starts edit; clearing text triggers validation and blocks Enter commit.
    rt.key(KeyEvent::from(Key::Enter));
    rt.frame(0.0);
    rt.key(KeyEvent::from(Key::Backspace));
    rt.key(KeyEvent::from(Key::Enter));
    rt.frame(0.0);
    assert!(rt.state.grid.is_editing(), "invalid draft must block commit");
    assert_eq!(rt.state.grid.validation_error(), Some("cannot be empty"));

    // Type valid text and press Tab: commits (0,0) and advances to (0,1).
    rt.key(KeyEvent::from(Key::Text("updated".into())));
    rt.key(KeyEvent::from(Key::Tab));
    rt.frame(0.0);
    assert!(!rt.state.grid.is_editing());
    assert_eq!(rt.state.cells[0][0], "updated");
    assert_eq!(rt.state.committed.len(), 1);
    assert_eq!(rt.state.grid.active_cell(), Some(CellCoord::new(0, 1)));

    // Tab from last column (0,1) wraps to (1,0); Shift+Tab goes back to (0,1).
    rt.key(KeyEvent::from(Key::Tab));
    rt.frame(0.0);
    assert_eq!(rt.state.grid.active_cell(), Some(CellCoord::new(1, 0)));
    rt.key(KeyEvent { key: Key::Tab, mods: Mods::SHIFT });
    rt.frame(0.0);
    assert_eq!(rt.state.grid.active_cell(), Some(CellCoord::new(0, 1)));

    // Jump to unmounted row 59 via navigation (End+Ctrl/Cmd -> row 59, then Shift+Enter -> row 58).
    rt.key(KeyEvent { key: Key::End, mods: Mods::CMD });
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.grid.active_cell(), Some(CellCoord::new(59, 1)));
    assert_eq!(
        find_a11y(&rt.accessibility_json(), "sheet").unwrap()["activeDescendant"],
        "sheet-cell-59-1"
    );
    assert!(
        find_a11y(&rt.accessibility_json(), "sheet-row-r59").is_some(),
        "virtual row 59 must mount after scroll_into_view_in"
    );

    // Shift+Enter moves up from row 59 to row 58.
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::SHIFT });
    rt.frame(0.0);
    assert_eq!(rt.state.grid.active_cell(), Some(CellCoord::new(58, 1)));

    // Printable character activation replaces draft and Enter commits + moves to (59, 1).
    rt.key(KeyEvent::from(Key::Text("Z".into())));
    rt.frame(0.0);
    assert_eq!(rt.state.grid.editing_cell(), Some(CellCoord::new(58, 1)));
    assert_eq!(rt.state.grid.editor().text, "Z");
    rt.key(KeyEvent::from(Key::Enter));
    rt.frame(0.0);
    assert_eq!(rt.state.cells[58][1], "Z");
    assert_eq!(rt.state.grid.active_cell(), Some(CellCoord::new(59, 1)));
}

#[test]
fn grid_edit_state_intersects_copy_cut_clear_and_paste_when_rows_shrink() {
    let mut grid = GridEditState::new().key("shrink");
    // Selection spans rows 1..=5, cols 0..=2 on a 6x3 grid.
    grid.table_mut().cells_mut().select(CellCoord::new(1, 0));
    grid.table_mut().cells_mut().extend_to(CellCoord::new(5, 2));

    let data = [["r0c0", "r0c1"], ["r1c0", "r1c1"]];

    // Partial overlap after shrinking to 2x2 intersects to surviving cells (1,0)..=(1,1).
    assert_eq!(
        grid.clamped_selection_range(2, 2),
        Some((CellCoord::new(1, 0), CellCoord::new(1, 1)))
    );
    assert_eq!(
        grid.copy_selection_tsv(2, 2, |c| data[c.row][c.col].to_owned()),
        Some("r1c0\tr1c1".to_owned())
    );
    assert_eq!(grid.clamped_selection_range(0, 2), None);
    assert_eq!(
        grid.copy_selection_tsv(0, 2, |_| panic!("empty grid must not invoke cell reader")),
        None
    );

    let clear_edits = GridEditState::plan_clear_edits(
        CellCoord::new(1, 0),
        CellCoord::new(5, 2),
        2,
        2,
        |_| true,
        |c| data[c.row][c.col].to_owned(),
    );
    assert_eq!(
        clear_edits,
        vec![
            GridCellEdit { coord: CellCoord::new(1, 0), previous: "r1c0".into(), value: "".into() },
            GridCellEdit { coord: CellCoord::new(1, 1), previous: "r1c1".into(), value: "".into() },
        ]
    );

    // Completely deleted selection/targets are dropped as no-ops without touching surviving cells.
    grid.table_mut().cells_mut().select(CellCoord::new(4, 0));
    grid.table_mut().cells_mut().extend_to(CellCoord::new(5, 1));
    assert_eq!(grid.clamped_selection_range(2, 2), None);
    assert_eq!(
        grid.copy_selection_tsv(2, 2, |_| panic!("deleted selection must not invoke cell reader")),
        None
    );
    assert!(GridEditState::plan_clear_edits(
        CellCoord::new(4, 0),
        CellCoord::new(5, 1),
        2,
        2,
        |_| true,
        |_| panic!("deleted clear range must not invoke cell reader"),
    )
    .is_empty());
    assert!(GridEditState::plan_paste_edits_at(
        CellCoord::new(4, 2),
        Some((CellCoord::new(4, 2), CellCoord::new(5, 2))),
        2,
        2,
        "new",
        |_| true,
        |_| panic!("deleted paste range must not invoke cell reader"),
    )
    .is_empty());
    assert!(GridEditState::plan_paste_edits_at(
        CellCoord::new(4, 0),
        None,
        2,
        2,
        "new",
        |_| true,
        |_| panic!("deleted paste origin must not invoke cell reader"),
    )
    .is_empty());
}

#[test]
fn grid_edit_state_preview_passes_keys_through_during_ime_preedit() {
    struct App {
        grid: GridEditState,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let editor_key = s.grid.editor_key();
        let grid_key = s.grid.grid_key().to_owned();
        let mut root = col().key(grid_key).size(240.0, 60.0);
        if s.grid.is_editing() {
            let editor = text_input(s.grid.editor(), rune::TextStyle::new(13.0, 400.0))
                .single_line()
                .key(editor_key)
                .size(120.0, 24.0)
                .label("Cell 1,1")
                .on_edit(|a: &mut App| a.grid.editor_mut());
            root = root.child(editor);
        }
        root
    }

    let mut grid = GridEditState::new().key("ime-sheet");
    assert!(grid.begin_edit(CellCoord::new(0, 0), "orig", None, Some("r0"), None));
    let mut rt = Runtime::new(App { grid }, view, (240.0, 60.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|a, tx| tx.focus(a.grid.editor_key(), false));
    rt.frame(0.0);
    assert!(rt.state.grid.editor().focused);

    // 1. Active IME preedit: invoke handle_editor_key_preview directly because Runtime::key
    //    consumes composing Enter/Escape before dispatching on_key_preview.
    rt.ime(Ime::Preedit("nihon".into(), Some((5, 5)), Vec::new()));
    rt.frame(1.0 / 60.0);
    assert!(rt.state.grid.editor().is_composing());

    for ev in [
        KeyEvent::from(Key::Enter),
        KeyEvent { key: Key::Enter, mods: Mods::SHIFT },
        KeyEvent::from(Key::Escape),
        KeyEvent::from(Key::Tab),
        KeyEvent { key: Key::Tab, mods: Mods::SHIFT },
    ] {
        rt.update(move |a, tx| {
            let outcome =
                a.grid.handle_editor_key_preview(&ev, 3, 2, None, |i| format!("r{i}"), tx);
            assert_eq!(outcome, GridEditorKeyOutcome::PassToEditor);
        });
        assert!(rt.state.grid.is_editing());
        assert_eq!(rt.state.grid.editing_cell(), Some(CellCoord::new(0, 0)));
        assert!(rt.state.grid.editor().is_composing());
    }

    // 2. Clearing composition via Ime::Commit restores Enter commit.
    rt.ime(Ime::Commit("日本".into()));
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.grid.editor().is_composing());

    rt.update(|a, tx| {
        let ev = KeyEvent::from(Key::Enter);
        let outcome = a.grid.handle_editor_key_preview(&ev, 3, 2, None, |i| format!("r{i}"), tx);
        assert!(matches!(
            outcome,
            GridEditorKeyOutcome::Committed(out)
                if out.edit.as_ref().is_some_and(|e| e.value == "日本")
        ));
    });
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.grid.is_editing());
    assert_eq!(rt.state.grid.active_cell(), Some(CellCoord::new(1, 0)));

    // 3. Clearing composition via empty Ime::Preedit restores Escape cancel.
    rt.update(|a, _| {
        assert!(a.grid.begin_edit(CellCoord::new(1, 0), "stay", None, Some("r1"), None));
    });
    rt.frame(0.0);
    rt.update(|a, tx| tx.focus(a.grid.editor_key(), false));
    rt.frame(0.0);
    assert!(rt.state.grid.editor().focused);

    rt.ime(Ime::Preedit("ka".into(), Some((2, 2)), Vec::new()));
    rt.frame(1.0 / 60.0);
    assert!(rt.state.grid.editor().is_composing());
    rt.ime(Ime::Preedit(String::new(), None, Vec::new()));
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.grid.editor().is_composing());

    rt.update(|a, tx| {
        let ev = KeyEvent::from(Key::Escape);
        let outcome = a.grid.handle_editor_key_preview(&ev, 3, 2, None, |i| format!("r{i}"), tx);
        assert_eq!(outcome, GridEditorKeyOutcome::Consumed);
    });
    assert!(!rt.state.grid.is_editing());
    assert_eq!(rt.state.grid.active_cell(), Some(CellCoord::new(1, 0)));
}
