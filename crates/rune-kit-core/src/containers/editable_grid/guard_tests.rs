use std::borrow::Cow;

use rune::{Cx, El, Env, Ime, Key, KeyEvent, Mods, Runtime, col, el, row};

use super::*;
use crate::Kit;

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
}

fn cell_center<S: 'static>(rt: &Runtime<S>, key: &str) -> (f32, f32) {
    let r = rt
        .elements()
        .into_iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("expected cell {key:?}"))
        .rect;
    (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5)
}

struct GuardApp {
    rows: Vec<(String, String)>,
    grid: GridEditState,
    commits: Vec<(CellCoord, String)>,
    selects: Vec<CellCoord>,
    locked_row: Option<usize>,
    eat_tab: bool,
    tabs_seen: usize,
}

impl GuardApp {
    fn new(count: usize) -> Self {
        let rows = (0..count).map(|i| (format!("r{i}"), format!("Item {i}"))).collect();
        let mut grid = GridEditState::new().key("g");
        if count > 0 {
            grid.select_cell(CellCoord::new(0, 1));
        }
        Self {
            rows,
            grid,
            commits: Vec::new(),
            selects: Vec::new(),
            locked_row: None,
            eat_tab: false,
            tabs_seen: 0,
        }
    }
}

fn guard_view(s: &GuardApp, _: &mut Cx<GuardApp>) -> El {
    let k = Kit::neutral(true);
    let grid = EditableGrid::new(
        |a: &GuardApp| &a.grid,
        |a: &mut GuardApp| &mut a.grid,
        |a: &GuardApp| a.rows.len(),
        |a: &GuardApp, i| Cow::Borrowed(a.rows[i].0.as_str()),
    )
    .column(GridColumn::new("id", "ID").width(64.0).editable(false))
    .column(GridColumn::new("name", "Name").flex(1.0))
    .editable(|a: &GuardApp, coord, _| {
        let _ = &a.rows[coord.row];
        a.locked_row != Some(coord.row)
    })
    .cell_text(|a: &GuardApp, row, col| match col {
        "id" => a.rows[row].0.clone(),
        _ => a.rows[row].1.clone(),
    })
    .on_commit_cell(|a: &mut GuardApp, edit, _, _| {
        a.commits.push((edit.coord, edit.value.clone()));
        match edit.value.as_str() {
            "shrink2" => a.rows.truncate(2),
            "shrink0" => a.rows.clear(),
            "lock1" => {
                a.rows[edit.coord.row].1 = edit.value;
                a.locked_row = Some(1);
            }
            _ => {
                if edit.coord.row < a.rows.len() {
                    a.rows[edit.coord.row].1 = edit.value;
                }
            }
        }
    })
    .on_select(|a: &mut GuardApp, coord, _| a.selects.push(coord));

    col()
        .size(360.0, 220.0)
        .on_key(|a: &mut GuardApp, ev: &KeyEvent, _| {
            if a.eat_tab && ev.key == Key::Tab {
                a.tabs_seen += 1;
                true
            } else {
                false
            }
        })
        .child(grid.build(s, &k).h(220.0))
}

fn start_editing(count: usize, draft: Option<&str>) -> Runtime<GuardApp> {
    let mut rt = Runtime::new(GuardApp::new(count), guard_view, (360.0, 220.0), Env::new(true, 1.0));
    rt.window_focus(true);
    settle(&mut rt);
    rt.update(|_, tx| tx.focus("g", true));
    settle(&mut rt);
    rt.key(KeyEvent::from(Key::Enter));
    settle(&mut rt);
    assert_eq!(rt.state.grid.editing_cell(), Some(CellCoord::new(0, 1)));
    assert!(rt.state.grid.editor().focused);
    if let Some(text) = draft {
        rt.key(KeyEvent::from(Key::Text(text.into())));
        settle(&mut rt);
    }
    rt
}

#[test]
fn editable_grid_ime_composition_skips_preview_commit_and_cancel() {
    let mut rt = start_editing(3, None);

    rt.ime(Ime::Preedit("nihon".into(), Some((5, 5)), Vec::new()));
    rt.frame(1.0 / 60.0);
    assert!(rt.state.grid.editor().is_composing());

    for ev in [
        KeyEvent::from(Key::Enter),
        KeyEvent { key: Key::Enter, mods: Mods::SHIFT },
        KeyEvent::from(Key::Escape),
    ] {
        rt.key(ev);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.grid.editing_cell(), Some(CellCoord::new(0, 1)));
        assert!(rt.state.grid.editor().is_composing());
        assert!(rt.state.commits.is_empty());
        assert_eq!(rt.state.rows[0].1, "Item 0");
    }

    // Intercept Tab/Shift+Tab on the wrapper so focus traversal does not blur the input;
    // seeing both events proves `handle_editor_preview_key` returned `false` while composing.
    rt.state.eat_tab = true;
    rt.key(KeyEvent::from(Key::Tab));
    rt.key(KeyEvent { key: Key::Tab, mods: Mods::SHIFT });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.tabs_seen, 2);
    assert_eq!(rt.state.grid.editing_cell(), Some(CellCoord::new(0, 1)));
    assert!(rt.state.grid.editor().is_composing());
    assert!(rt.state.commits.is_empty());

    rt.state.eat_tab = false;
    rt.ime(Ime::Commit("日本".into()));
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.grid.editor().is_composing());

    rt.key(KeyEvent::from(Key::Enter));
    settle(&mut rt);
    assert!(!rt.state.grid.is_editing());
    assert_eq!(rt.state.commits.len(), 1);
    assert_eq!(rt.state.rows[0].1, "日本");
    assert_eq!(rt.state.grid.active_cell(), Some(CellCoord::new(1, 1)));
}

#[test]
fn editable_grid_row_shrinking_commit_clamps_selection_and_skips_oob_switch() {
    // 1. Single-clicking row 3 while committing a shrink to 2 rows clamps selection and skips on_select.
    let mut rt = start_editing(4, Some("shrink2"));
    let (cx, cy) = cell_center(&rt, "g-cell-3-1");
    rt.pointer_move(cx, cy);
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    settle(&mut rt);
    assert_eq!(rt.state.rows.len(), 2);
    assert!(!rt.state.grid.is_editing());
    assert_eq!(rt.state.grid.active_cell(), Some(CellCoord::new(1, 1)));
    assert_eq!(rt.state.grid.cells().anchor, Some(CellCoord::new(1, 1)));
    assert_eq!(rt.state.grid.table().focused_row(), Some(1));
    assert!(rt.state.selects.is_empty(), "OOB target must not be sent to on_select");

    // 2. Double-clicking row 3 while committing a shrink to 2 rows never panics or starts OOB edit.
    let mut rt = start_editing(4, Some("shrink2"));
    let (dx, dy) = cell_center(&rt, "g-cell-3-1");
    for _ in 0..2 {
        rt.pointer_move(dx, dy);
        rt.pointer_down(dx, dy);
        rt.pointer_up(dx, dy);
    }
    settle(&mut rt);
    assert_eq!(rt.state.rows.len(), 2);
    assert!(!rt.state.grid.is_editing());
    assert_eq!(rt.state.grid.active_cell(), Some(CellCoord::new(1, 1)));
    assert_eq!(rt.state.grid.table().focused_row(), Some(1));
    assert!(rt.state.selects.is_empty());

    // 3. Double-clicking row 3 while committing a shrink to 0 rows clears selection and focused_row.
    let mut rt = start_editing(4, Some("shrink0"));
    let (dx, dy) = cell_center(&rt, "g-cell-3-1");
    for _ in 0..2 {
        rt.pointer_move(dx, dy);
        rt.pointer_down(dx, dy);
        rt.pointer_up(dx, dy);
    }
    settle(&mut rt);
    assert!(rt.state.rows.is_empty());
    assert!(!rt.state.grid.is_editing());
    assert_eq!(rt.state.grid.active_cell(), None);
    assert_eq!(rt.state.grid.cells().anchor, None);
    assert_eq!(rt.state.grid.table().focused_row(), None);
    assert!(rt.state.selects.is_empty());

    // 4. Double-clicking an in-bounds row made non-editable by the commit does not open an editor.
    let mut rt = start_editing(3, Some("lock1"));
    let (dx, dy) = cell_center(&rt, "g-cell-1-1");
    for _ in 0..2 {
        rt.pointer_move(dx, dy);
        rt.pointer_down(dx, dy);
        rt.pointer_up(dx, dy);
    }
    settle(&mut rt);
    assert_eq!(rt.state.commits.len(), 1);
    assert!(!rt.state.grid.is_editing());
}

#[test]
fn grid_column_ignores_non_finite_and_clamps_inverted_bounds() {
    let col_def = GridColumn::new("c", "C")
        .width(120.0)
        .width(f32::NAN)
        .width(f32::INFINITY)
        .width(f32::NEG_INFINITY)
        .flex(f32::NAN)
        .min(60.0)
        .min(f32::NAN)
        .min(f32::INFINITY)
        .min(f32::NEG_INFINITY)
        .max(240.0)
        .max(f32::NAN)
        .max(f32::NEG_INFINITY);
    assert_eq!(col_def.fixed_width(), Some(120.0));
    assert_eq!(col_def.min_width(), 60.0);
    assert_eq!(col_def.max_width(), 240.0);
    assert_eq!(col_def.clone().max(f32::INFINITY).max_width(), f32::INFINITY);

    let flex_col = GridColumn::new("f", "F")
        .flex(2.0)
        .flex(f32::NAN)
        .flex(f32::INFINITY)
        .flex(f32::NEG_INFINITY)
        .width(f32::NAN);
    assert_eq!(flex_col.flex_weight(), Some(2.0));

    let neg = GridColumn::new("n", "N").width(-10.0).min(-5.0).max(-1.0);
    assert_eq!((neg.fixed_width(), neg.min_width(), neg.max_width()), (Some(0.0), 0.0, 0.0));
    assert_eq!(GridColumn::new("nf", "NF").flex(-3.0).flex_weight(), Some(0.0));

    let inv = GridColumn::new("inv", "Inv").width(50.0).min(200.0).max(100.0);
    let inv_spec = inv.to_spec();
    assert_eq!((inv_spec.min_width, inv_spec.max_width), (200.0, 200.0));

    let wide_spec = GridColumn::new("wide", "Wide").min(2500.0).max(f32::INFINITY).to_spec();
    assert_eq!((wide_spec.min_width, wide_spec.max_width), (2500.0, 2500.0));

    let default_spec = GridColumn::new("def", "Def").to_spec();
    assert_eq!((default_spec.min_width, default_spec.max_width), (64.0, 2000.0));

    let ovr = GridColumn::new("ovr", "Ovr").flex(1.0).min(180.0).max(90.0);
    let mut rt = Runtime::new(
        (),
        move |_: &(), _: &mut Cx<()>| {
            row()
                .size(800.0, 40.0)
                .child(inv.size_el(el().key("inv").h_full(), None))
                .child(ovr.size_el(el().key("ovr-nan").h_full(), Some(f32::NAN)))
                .child(ovr.size_el(el().key("ovr-hi").h_full(), Some(400.0)))
                .child(ovr.size_el(el().key("ovr-flex").h_full(), None))
        },
        (800.0, 40.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let width_of = |key: &str| {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing {key}"))
            .rect[2]
    };
    assert_eq!(width_of("inv"), 200.0);
    assert_eq!(width_of("ovr-nan"), 180.0);
    assert_eq!(width_of("ovr-hi"), 180.0);
    assert_eq!(width_of("ovr-flex"), 180.0);
}
