//! Headless runtime and unit tests for [`Table::new_opt`] fallible state bindings.

use std::borrow::Cow;
use std::cell::Cell as StdCell;

use rune::runtime::ElementInfo;
use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, col, el, text};

use super::{Cell, SortDir, Table, TableColumn, TableRowNesting, TableState};
use crate::Kit;

const W: f32 = 600.0;
const H: f32 = 280.0;

struct Dialog {
    slot_id: u64,
    table: TableState,
    rows: Vec<String>,
}

impl Dialog {
    fn new(slot_id: u64, count: usize) -> Self {
        Self {
            slot_id,
            table: TableState::new().key("opt-tbl"),
            rows: (0..count).map(|i| format!("r{i}")).collect(),
        }
    }
}

fn find_one<S: 'static>(rt: &Runtime<S>, label: &str, pred: impl Fn(&ElementInfo) -> bool) -> ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| !e.exiting && pred(e))
        .unwrap_or_else(|| panic!("missing element: {label}"))
}

fn center(r: [f32; 4]) -> (f32, f32) {
    (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5)
}

fn settle<S: 'static>(rt: &mut Runtime<S>, n: usize) {
    for _ in 0..n {
        rt.frame(1.0 / 60.0);
    }
}

fn double_click<S: 'static>(rt: &mut Runtime<S>, x: f32, y: f32) {
    for _ in 0..2 {
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
    }
}

fn key_ev(key: Key) -> KeyEvent {
    KeyEvent { key, mods: Mods::default() }
}

#[test]
fn absent_state_build_header_visible_columns_and_measure_skip_data_callbacks() {
    struct App {
        dialog: Option<Dialog>,
    }

    fn make_table(expected: u64) -> Table<App> {
        Table::new_opt(
            move |s: &App| s.dialog.as_ref().filter(|d| d.slot_id == expected).map(|d| &d.table),
            move |s: &mut App| s.dialog.as_mut().filter(|d| d.slot_id == expected).map(|d| &mut d.table),
            |s: &App| s.dialog.as_ref().unwrap().rows.len(),
            |s: &App, i| Cow::Borrowed(s.dialog.as_ref().unwrap().rows[i].as_str()),
        )
        .key("opt-tbl")
        .column(TableColumn::new("name", "Name").width(200.0).sortable())
        .column(TableColumn::new("size", "Size").width(120.0))
        .header_cell(|s: &App, col, _| Some(text(format!("{}:{col}", s.dialog.as_ref().unwrap().slot_id))))
        .cell(|s: &App, i, col| Cell::text(format!("{}:{col}", s.dialog.as_ref().unwrap().rows[i])))
        .virtual_row_heights(|s: &App, i| Some(28.0 + s.dialog.as_ref().unwrap().rows[i].len() as f32))
        .row_nesting(|s: &App, _| TableRowNesting::leaf(s.dialog.as_ref().unwrap().slot_id as u32))
    }

    let k = Kit::neutral(true);
    let app = App { dialog: None };
    let vis = make_table(1).visible_columns(&app);
    assert_eq!(vis.iter().map(|c| c.id()).collect::<Vec<_>>(), vec!["name", "size"]);
    drop(make_table(1).header(&app, &k));
    let fit = make_table(1).measure_column_fit(&app, &k, "name").expect("declared column");
    assert_eq!(fit.sampled_rows, 0);
    assert!(make_table(1).measure_column_fit(&app, &k, "missing").is_none());

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let expected = s.dialog.as_ref().map_or(99, |d| d.slot_id);
        let t = Table::new_opt(
            move |s: &App| s.dialog.as_ref().filter(|d| d.slot_id == expected).map(|d| &d.table),
            move |s: &mut App| s.dialog.as_mut().filter(|d| d.slot_id == expected).map(|d| &mut d.table),
            |s: &App| s.dialog.as_ref().unwrap().rows.len(),
            |s: &App, i| Cow::Borrowed(s.dialog.as_ref().unwrap().rows[i].as_str()),
        )
        .key("opt-tbl")
        .column(TableColumn::new("name", "Name").width(200.0).sortable())
        .column(TableColumn::new("size", "Size").width(120.0))
        .header_cell(|s: &App, col, _| Some(text(format!("{}:{col}", s.dialog.as_ref().unwrap().slot_id))))
        .cell(|s: &App, i, col| Cell::text(format!("{}:{col}", s.dialog.as_ref().unwrap().rows[i])))
        .virtual_row_heights(|s: &App, i| Some(28.0 + s.dialog.as_ref().unwrap().rows[i].len() as f32))
        .build(s, &k)
        .h(H);
        col().size(W, H).child(t)
    }

    // Absent table still builds interactive grid chrome (unlike Table::new_static) with zero rows.
    let mut rt = Runtime::new(App { dialog: None }, view, (W, H), Env::new(true, 1.0));
    settle(&mut rt, 4);
    let root = find_one(&rt, "grid root", |e| e.key.as_deref() == Some("opt-tbl"));
    assert_eq!(root.role, "grid");
    assert!(root.focusable);
    assert!(rt.elements().into_iter().all(|e| e.exiting || e.key.as_deref() != Some("r0")));

    // Populate and then dismiss while virtual_row_heights is active.
    rt.update(|s, _| s.dialog = Some(Dialog::new(1, 5)));
    settle(&mut rt, 4);
    assert!(rt.elements().into_iter().any(|e| !e.exiting && e.key.as_deref() == Some("r0")));
    rt.update(|s, _| s.dialog = None);
    settle(&mut rt, 4);
    rt.frame(0.3);
    assert!(rt.live_only_warnings().is_empty(), "{:?}", rt.live_only_warnings());
}

#[test]
fn same_turn_replacement_and_removal_skip_sort_menu_and_row_clicks() {
    struct App {
        dialog: Option<Dialog>,
        sorts: usize,
        menus: usize,
        selects: usize,
        opens: usize,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let root = col().size(W, H);
        let Some(d) = &s.dialog else {
            return root;
        };
        let expected = d.slot_id;
        let t = Table::new_opt(
            move |s: &App| s.dialog.as_ref().filter(|d| d.slot_id == expected).map(|d| &d.table),
            move |s: &mut App| s.dialog.as_mut().filter(|d| d.slot_id == expected).map(|d| &mut d.table),
            |s: &App| s.dialog.as_ref().unwrap().rows.len(),
            |s: &App, i| Cow::Borrowed(s.dialog.as_ref().unwrap().rows[i].as_str()),
        )
        .key("opt-tbl")
        .column(TableColumn::new("name", "Name").width(200.0).sortable())
        .column(TableColumn::new("size", "Size").width(120.0))
        .cell(|s: &App, i, col| Cell::text(format!("{}:{col}", s.dialog.as_ref().unwrap().rows[i])))
        .on_sort(|s: &mut App, _, _: SortDir, _| s.sorts += 1)
        .on_header_secondary_press(|s: &mut App, _, _, _| s.menus += 1)
        .on_select(|s: &mut App, _, _| s.selects += 1)
        .on_open(|s: &mut App, _, _| s.opens += 1)
        .build(s, &k)
        .h(H);
        root.child(t)
    }

    let mut rt = Runtime::new(
        App { dialog: Some(Dialog::new(1, 3)), sorts: 0, menus: 0, selects: 0, opens: 0 },
        view,
        (W, H),
        Env::new(true, 1.0),
    );
    settle(&mut rt, 4);

    // Live parity checks.
    let (hx, hy) = center(find_one(&rt, "name hdr", |e| e.role == "columnheader" && e.key.as_deref() == Some("name")).rect);
    rt.pointer_down(hx, hy);
    rt.pointer_up(hx, hy);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.sorts, 1);
    rt.secondary_down(hx, hy);
    rt.secondary_up(hx, hy);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.menus, 1);
    let (rx, ry) = center(find_one(&rt, "r0", |e| e.role == "row" && e.key.as_deref() == Some("r0")).rect);
    rt.pointer_down(rx, ry);
    rt.pointer_up(rx, ry);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.selects, 1);
    rt.frame(1.0);
    double_click(&mut rt, rx, ry);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.opens, 1);
    rt.frame(1.0);
    (rt.state.sorts, rt.state.menus, rt.state.selects, rt.state.opens) = (0, 0, 0, 0);

    // Same-turn generation replacement on sort press/release.
    rt.pointer_down(hx, hy);
    rt.update(|s, _| s.dialog = Some(Dialog::new(2, 3)));
    rt.pointer_up(hx, hy);
    settle(&mut rt, 4);
    assert_eq!(rt.state.sorts, 0);
    assert_eq!(rt.state.dialog.as_ref().unwrap().table.sort(), None);

    // Same-turn removal on header secondary press.
    rt.secondary_down(hx, hy);
    rt.update(|s, _| s.dialog = None);
    rt.secondary_up(hx, hy);
    settle(&mut rt, 4);
    assert_eq!(rt.state.menus, 0);

    // Same-turn replacement on row click.
    rt.update(|s, _| s.dialog = Some(Dialog::new(3, 3)));
    settle(&mut rt, 4);
    let (rx, ry) = center(find_one(&rt, "r0", |e| e.role == "row" && e.key.as_deref() == Some("r0")).rect);
    rt.frame(1.0);
    rt.pointer_down(rx, ry);
    rt.update(|s, _| s.dialog = Some(Dialog::new(4, 3)));
    rt.pointer_up(rx, ry);
    settle(&mut rt, 4);
    assert_eq!(rt.state.selects, 0);
    assert_eq!(rt.state.dialog.as_ref().unwrap().table.selected_len(), 0);

    // Same-turn removal on row double-click.
    rt.frame(1.0);
    rt.pointer_down(rx, ry);
    rt.pointer_up(rx, ry);
    rt.update(|s, _| s.dialog = None);
    rt.pointer_down(rx, ry);
    rt.pointer_up(rx, ry);
    settle(&mut rt, 4);
    rt.frame(0.3);
    assert_eq!((rt.state.selects, rt.state.opens), (0, 0));
    assert!(rt.live_only_warnings().is_empty(), "{:?}", rt.live_only_warnings());
}

#[test]
fn static_table_preserves_header_secondary_press_and_row_open() {
    struct StaticApp {
        menus: usize,
        opens: usize,
    }

    fn view(s: &StaticApp, _: &mut Cx<StaticApp>) -> El {
        let k = Kit::neutral(true);
        col().size(W, H).child(
            Table::new_static(|_: &StaticApp| 2, |_: &StaticApp, i| Cow::Owned(format!("s{i}")))
                .key("static-tbl")
                .column(TableColumn::new("name", "Name").width(200.0))
                .cell(|_: &StaticApp, i, _| Cell::text(format!("row-{i}")))
                .on_header_secondary_press(|s: &mut StaticApp, _, _, _| s.menus += 1)
                .on_open(|s: &mut StaticApp, _, _| s.opens += 1)
                .build(s, &k)
                .h(H),
        )
    }

    let mut rt = Runtime::new(StaticApp { menus: 0, opens: 0 }, view, (W, H), Env::new(true, 1.0));
    settle(&mut rt, 4);
    let (hx, hy) = center(find_one(&rt, "hdr", |e| e.role == "columnheader" && e.key.as_deref() == Some("name")).rect);
    rt.secondary_down(hx, hy);
    rt.secondary_up(hx, hy);
    rt.frame(1.0 / 60.0);
    let (rx, ry) = center(find_one(&rt, "s0", |e| e.role == "row" && e.key.as_deref() == Some("s0")).rect);
    double_click(&mut rt, rx, ry);
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.menus, rt.state.opens), (1, 1));
}

#[test]
fn mid_drag_resize_and_reorder_replacement_and_removal() {
    struct App {
        dialog: Option<Dialog>,
        resize_ends: usize,
        reorders: usize,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let root = col().size(W, H);
        let Some(d) = &s.dialog else {
            return root;
        };
        let expected = d.slot_id;
        let t = Table::new_opt(
            move |s: &App| s.dialog.as_ref().filter(|d| d.slot_id == expected).map(|d| &d.table),
            move |s: &mut App| s.dialog.as_mut().filter(|d| d.slot_id == expected).map(|d| &mut d.table),
            |s: &App| s.dialog.as_ref().unwrap().rows.len(),
            |s: &App, i| Cow::Borrowed(s.dialog.as_ref().unwrap().rows[i].as_str()),
        )
        .key("opt-tbl")
        .column(TableColumn::new("name", "Name").width(200.0).min(60.0))
        .column(TableColumn::new("kind", "Kind").width(150.0).min(60.0))
        .column(TableColumn::new("size", "Size").width(150.0).min(60.0))
        .cell(|s: &App, i, col| Cell::text(format!("{}:{col}", s.dialog.as_ref().unwrap().rows[i])))
        .on_column_resize_end(|s: &mut App, _, _| s.resize_ends += 1)
        .on_reorder(|s: &mut App, _, _, _| s.reorders += 1)
        .build(s, &k)
        .h(H);
        root.child(t)
    }

    let mut rt = Runtime::new(
        App { dialog: Some(Dialog::new(1, 3)), resize_ends: 0, reorders: 0 },
        view,
        (W, H),
        Env::new(true, 1.0),
    );
    settle(&mut rt, 6);

    // Resize drag: replace generation mid-drag.
    let (sx, sy) = center(find_one(&rt, "resize", |e| e.role == "separator" && e.label.as_deref() == Some("Resize Name")).rect);
    rt.pointer_move(sx, sy);
    rt.pointer_down(sx, sy);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(sx + 40.0, sy);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.dialog.as_ref().unwrap().table.is_resizing());
    rt.update(|s, _| s.dialog = Some(Dialog::new(2, 3)));
    rt.frame(1.0 / 60.0);
    rt.pointer_move(sx + 80.0, sy);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(sx + 80.0, sy);
    settle(&mut rt, 4);
    assert_eq!(rt.state.resize_ends, 0);
    assert_eq!(rt.state.dialog.as_ref().unwrap().table.column_width("name"), None);
    assert!(!rt.state.dialog.as_ref().unwrap().table.is_resizing());

    // Resize drag: remove Option mid-drag.
    let (sx, sy) = center(find_one(&rt, "resize", |e| e.role == "separator" && e.label.as_deref() == Some("Resize Name")).rect);
    rt.pointer_move(sx, sy);
    rt.pointer_down(sx, sy);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(sx + 30.0, sy);
    rt.frame(1.0 / 60.0);
    rt.update(|s, _| s.dialog = None);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(sx + 50.0, sy);
    settle(&mut rt, 4);
    assert_eq!(rt.state.resize_ends, 0);

    // Reorder drag: replace generation mid-drag and exercise held on_pointer_move_local.
    rt.update(|s, _| s.dialog = Some(Dialog::new(3, 3)));
    settle(&mut rt, 6);
    let (hx, hy) = center(find_one(&rt, "name hdr", |e| e.role == "columnheader" && e.key.as_deref() == Some("name")).rect);
    rt.pointer_move(hx, hy);
    rt.pointer_down(hx, hy);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(hx + 60.0, hy);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.dialog.as_ref().unwrap().table.dragged_column().is_some());
    rt.update(|s, _| s.dialog = Some(Dialog::new(4, 3)));
    rt.pointer_move(hx + 200.0, hy);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(hx + 200.0, hy);
    settle(&mut rt, 6);
    assert_eq!(rt.state.reorders, 0);
    assert!(rt.state.dialog.as_ref().unwrap().table.column_order().is_empty());
    assert!(rt.state.dialog.as_ref().unwrap().table.dragged_column().is_none());

    // Reorder drag: remove Option mid-drag before frame (hits on_pointer_move_local on None).
    rt.pointer_move(hx, hy);
    rt.pointer_down(hx, hy);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(hx + 60.0, hy);
    rt.frame(1.0 / 60.0);
    rt.update(|s, _| s.dialog = None);
    rt.pointer_move(hx + 180.0, hy);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(hx + 180.0, hy);
    settle(&mut rt, 4);
    rt.frame(0.3);
    assert_eq!(rt.state.reorders, 0);
    assert!(rt.live_only_warnings().is_empty(), "{:?}", rt.live_only_warnings());
}

#[test]
fn key_treegrid_chevron_toggle_and_virtual_columns_focus_teardown() {
    struct TreeApp {
        dialog: Option<Dialog>,
        swap_on_key: Option<Option<Dialog>>,
        watch_id: u64,
        declined: StdCell<usize>,
        toggles: usize,
        selects: usize,
        opens: usize,
        unhandled: Vec<Key>,
    }

    fn selected_dialog(slot_id: u64) -> Dialog {
        let mut d = Dialog::new(slot_id, 2);
        d.table.select("r0");
        d
    }

    fn tree_view(s: &TreeApp, _: &mut Cx<TreeApp>) -> El {
        let k = Kit::neutral(true);
        // Swap `dialog` inside `on_key_preview` (same key turn, no intervening commit) so the
        // focused table's retired `on_key` lens actually runs and declines.
        let root = col().size(W, H).on_key_preview(|s: &mut TreeApp, _, _| {
            if let Some(next) = s.swap_on_key.take() {
                s.dialog = next;
            }
            false
        });
        let Some(d) = &s.dialog else {
            return root;
        };
        let expected = d.slot_id;
        let t = Table::new_opt(
            move |s: &TreeApp| {
                let matched = s.dialog.as_ref().filter(|d| d.slot_id == expected).map(|d| &d.table);
                if matched.is_none() && expected == s.watch_id {
                    s.declined.set(s.declined.get() + 1);
                }
                matched
            },
            move |s: &mut TreeApp| {
                if !s.dialog.as_ref().is_some_and(|d| d.slot_id == expected) {
                    if expected == s.watch_id {
                        s.declined.set(s.declined.get() + 1);
                    }
                    return None;
                }
                s.dialog.as_mut().map(|d| &mut d.table)
            },
            |s: &TreeApp| s.dialog.as_ref().unwrap().rows.len(),
            |s: &TreeApp, i| Cow::Borrowed(s.dialog.as_ref().unwrap().rows[i].as_str()),
        )
        .key("opt-tbl")
        .column(TableColumn::new("name", "Name").width(240.0))
        .cell(|s: &TreeApp, i, _| Cell::text(s.dialog.as_ref().unwrap().rows[i].clone()))
        .row_nesting(|s: &TreeApp, i| {
            assert!(s.dialog.is_some());
            if i == 0 { TableRowNesting::branch(0, false) } else { TableRowNesting::leaf(0) }
        })
        .on_toggle(|s: &mut TreeApp, _, _, _| s.toggles += 1)
        .on_select(|s: &mut TreeApp, _, _| s.selects += 1)
        .on_open(|s: &mut TreeApp, _, _| s.opens += 1)
        .build(s, &k)
        .h(H);
        root.child(t)
    }

    let mut rt = Runtime::new(
        TreeApp {
            dialog: Some(selected_dialog(1)),
            swap_on_key: None,
            watch_id: 1,
            declined: StdCell::new(0),
            toggles: 0,
            selects: 0,
            opens: 0,
            unhandled: Vec::new(),
        },
        tree_view,
        (W, H),
        Env::new(true, 1.0),
    );
    rt.on_key = Some(|s, ev, _| {
        s.unhandled.push(ev.key.clone());
        true
    });
    settle(&mut rt, 4);

    // Same-turn removal on disclosure chevron toggle skips on_toggle without panicking.
    let row0 = find_one(&rt, "r0", |e| e.role == "row" && e.key.as_deref() == Some("r0"));
    let chev_path = format!("{}/name/chevron", row0.path);
    let (cx, cy) = center(find_one(&rt, "chevron", |e| e.path == chev_path).rect);
    rt.pointer_down(cx, cy);
    rt.update(|s, _| s.dialog = None);
    rt.pointer_up(cx, cy);
    settle(&mut rt, 4);
    assert!(rt.state.declined.get() > 0, "retired gen-1 lens must run on chevron press");
    assert_eq!(rt.state.toggles, 0);

    // Same-turn Right (tree expand) replaced in on_key_preview (2 -> 3) skips on_toggle.
    rt.update(|s, _| s.dialog = Some(selected_dialog(2)));
    settle(&mut rt, 2);
    rt.update(|_, tx| tx.focus("opt-tbl", false));
    settle(&mut rt, 2);
    rt.state.watch_id = 2;
    rt.state.declined.set(0);
    rt.state.swap_on_key = Some(Some(selected_dialog(3)));
    rt.key(key_ev(Key::Right));
    settle(&mut rt, 4);
    assert!(rt.state.declined.get() > 0, "retired gen-2 lens must decline on Key::Right");
    assert_eq!(rt.state.toggles, 0);
    assert_eq!(rt.state.unhandled, vec![Key::Right]);

    // Same-turn Down removed in on_key_preview (3 -> None) skips on_select.
    rt.update(|_, tx| tx.focus("opt-tbl", false));
    settle(&mut rt, 2);
    rt.state.watch_id = 3;
    rt.state.declined.set(0);
    rt.state.swap_on_key = Some(None);
    rt.key(key_ev(Key::Down));
    settle(&mut rt, 4);
    assert!(rt.state.declined.get() > 0, "retired gen-3 lens must decline on Key::Down");
    assert_eq!(rt.state.selects, 0);
    assert_eq!(rt.state.unhandled, vec![Key::Right, Key::Down]);

    // Same-turn Enter replaced in on_key_preview (4 -> 5) skips on_open.
    rt.update(|s, _| s.dialog = Some(selected_dialog(4)));
    settle(&mut rt, 2);
    rt.update(|_, tx| tx.focus("opt-tbl", false));
    settle(&mut rt, 2);
    rt.state.watch_id = 4;
    rt.state.declined.set(0);
    rt.state.swap_on_key = Some(Some(selected_dialog(5)));
    rt.key(key_ev(Key::Enter));
    settle(&mut rt, 4);
    rt.frame(0.3);
    assert!(rt.state.declined.get() > 0, "retired gen-4 lens must decline on Key::Enter");
    assert_eq!(rt.state.opens, 0);
    assert_eq!(rt.state.unhandled, vec![Key::Right, Key::Down, Key::Enter]);
    assert!(rt.live_only_warnings().is_empty(), "{:?}", rt.live_only_warnings());

    // virtual_columns(true) focus teardown across generation replacement and Option removal.
    struct FocusApp {
        dialog: Option<Dialog>,
        show_focusable: bool,
    }

    fn focus_view(s: &FocusApp, _: &mut Cx<FocusApp>) -> El {
        let k = Kit::neutral(true);
        let root = col().size(400.0, 240.0);
        let Some(d) = &s.dialog else {
            return root;
        };
        let expected = d.slot_id;
        let show = s.show_focusable;
        let mut t = Table::new_opt(
            move |s: &FocusApp| s.dialog.as_ref().filter(|d| d.slot_id == expected).map(|d| &d.table),
            move |s: &mut FocusApp| s.dialog.as_mut().filter(|d| d.slot_id == expected).map(|d| &mut d.table),
            |s: &FocusApp| s.dialog.as_ref().unwrap().rows.len(),
            |s: &FocusApp, i| Cow::Borrowed(s.dialog.as_ref().unwrap().rows[i].as_str()),
        )
        .key("opt-tbl")
        .scroll_wide(true)
        .virtual_columns(true);
        for c in 0..20 {
            t = t.column(TableColumn::new(format!("c{c}"), format!("Col {c}")).width(100.0));
        }
        let built = t
            .cell(move |_: &FocusApp, i, col| {
                if show && i == 0 && col == "c1" {
                    Cell::el(el().key("cell-focus").focusable(true).size(24.0, 20.0))
                } else {
                    Cell::text(format!("{i}:{col}"))
                }
            })
            .build(s, &k)
            .h(240.0);
        root.child(built)
    }

    let mut frt = Runtime::new(
        FocusApp { dialog: Some(Dialog::new(1, 2)), show_focusable: true },
        focus_view,
        (400.0, 240.0),
        Env::new(true, 1.0),
    );
    settle(&mut frt, 6);
    frt.update(|_, tx| tx.focus("cell-focus", true));
    settle(&mut frt, 4);
    assert_eq!(frt.state.dialog.as_ref().unwrap().table.columns.focused_column(), Some("c1"));

    // Replace generation and drop focusable cell: old focus-within-change must not touch gen 2.
    frt.update(|s, _| {
        s.dialog = Some(Dialog::new(2, 2));
        s.show_focusable = false;
    });
    settle(&mut frt, 6);
    assert_eq!(frt.state.dialog.as_ref().unwrap().table.columns.focused_column(), None);

    // Focus again on gen 2, then remove Option while focused.
    frt.update(|s, _| s.show_focusable = true);
    settle(&mut frt, 4);
    frt.update(|_, tx| tx.focus("cell-focus", true));
    settle(&mut frt, 4);
    frt.update(|s, _| s.dialog = None);
    settle(&mut frt, 6);
    frt.frame(0.3);
    assert!(frt.live_only_warnings().is_empty(), "{:?}", frt.live_only_warnings());
}

#[test]
fn fit_double_click_deferred_anchor_mid_callback_dismissal_and_reset_fallback() {
    #[derive(Clone, Copy)]
    enum DismissAt {
        Never,
        OnFit,
        OnFitWithReplace,
    }

    struct FitApp {
        dialog: Option<Dialog>,
        active: StdCell<bool>,
        arm_mut_after_len: StdCell<Option<usize>>,
        mut_countdown: StdCell<Option<usize>>,
        declined: StdCell<usize>,
        len_calls: StdCell<usize>,
        fit_on_dc: bool,
        with_hook: bool,
        fit_hook: bool,
        dismiss: DismissAt,
        fits: usize,
        fit_withs: usize,
        resize_ends: usize,
    }

    fn fit_view(s: &FitApp, _: &mut Cx<FitApp>) -> El {
        let k = Kit::neutral(true);
        let expected = s.dialog.as_ref().map_or(999, |d| d.slot_id);
        let dismiss = s.dismiss;
        let mut t = Table::new_opt(
            move |s: &FitApp| {
                if !s.active.get() {
                    return None;
                }
                s.dialog.as_ref().filter(|d| d.slot_id == expected).map(|d| &d.table)
            },
            move |s: &mut FitApp| {
                if let Some(rem) = s.mut_countdown.get() {
                    if rem == 0 {
                        s.active.set(false);
                        s.mut_countdown.set(None);
                    } else {
                        s.mut_countdown.set(Some(rem - 1));
                    }
                }
                if !s.active.get() || !s.dialog.as_ref().is_some_and(|d| d.slot_id == expected) {
                    s.declined.set(s.declined.get() + 1);
                    return None;
                }
                s.dialog.as_mut().map(|d| &mut d.table)
            },
            |s: &FitApp| {
                assert!(s.active.get(), "len called while state absent");
                s.len_calls.set(s.len_calls.get() + 1);
                if let Some(n) = s.arm_mut_after_len.take() {
                    s.mut_countdown.set(Some(n));
                }
                s.dialog.as_ref().unwrap().rows.len()
            },
            |s: &FitApp, i| {
                assert!(s.active.get(), "row_id called while state absent");
                Cow::Borrowed(s.dialog.as_ref().unwrap().rows[i].as_str())
            },
        )
        .key("opt-tbl")
        .column(TableColumn::new("name", "Name").width(60.0).min(48.0).max(500.0))
        .column(TableColumn::new("size", "Size").width(120.0).min(48.0).max(500.0))
        .cell(|s: &FitApp, i, col| {
            assert!(s.active.get(), "cell called while state absent");
            Cell::text(format!("A wide sample value for {}:{col}", s.dialog.as_ref().unwrap().rows[i]))
        })
        .fit_on_double_click(s.fit_on_dc)
        .on_column_resize_end(|s: &mut FitApp, _, _| s.resize_ends += 1);
        if s.fit_hook {
            t = t.on_column_fit(move |s: &mut FitApp, _, _| {
                s.fits += 1;
                if matches!(dismiss, DismissAt::OnFit) {
                    s.dialog = None;
                }
            });
        }
        if s.with_hook {
            t = t.on_column_fit_with(move |s: &mut FitApp, _, _, _| {
                s.fit_withs += 1;
                if matches!(dismiss, DismissAt::OnFitWithReplace) {
                    s.dialog = Some(Dialog::new(expected + 100, 4));
                }
            });
        }
        col().size(W, H).child(t.build(s, &k).h(H))
    }

    let make_rt = |rows, fit_on_dc, fit_hook, with_hook, dismiss| {
        let mut rt = Runtime::new(
            FitApp {
                dialog: Some(Dialog::new(1, rows)),
                active: StdCell::new(true),
                arm_mut_after_len: StdCell::new(None),
                mut_countdown: StdCell::new(None),
                declined: StdCell::new(0),
                len_calls: StdCell::new(0),
                fit_on_dc,
                with_hook,
                fit_hook,
                dismiss,
                fits: 0,
                fit_withs: 0,
                resize_ends: 0,
            },
            fit_view,
            (W, H),
            Env::new(true, 1.0),
        );
        settle(&mut rt, 6);
        rt
    };

    let handle_center = |rt: &Runtime<FitApp>| {
        center(find_one(rt, "resize", |e| e.role == "separator" && e.label.as_deref() == Some("Resize Name")).rect)
    };

    // > 128 rows: dropped before FitDoubleClick::run bails before calling len().
    let mut rt = make_rt(200, true, true, true, DismissAt::Never);
    let (hx, hy) = handle_center(&rt);
    rt.state.len_calls.set(0);
    rt.update(|s, _| s.dialog = None);
    double_click(&mut rt, hx, hy);
    rt.frame(0.0);
    rt.frame(0.3);
    assert_eq!(rt.state.len_calls.get(), 0);
    assert_eq!((rt.state.fits, rt.state.fit_withs, rt.state.resize_ends), (0, 0, 0));
    assert!(rt.live_only_warnings().is_empty(), "{:?}", rt.live_only_warnings());

    // > 128 rows: invalidated right after len() (0), before read_scroll_offset (1), and before
    // read_anchor (2) — each bails before tx.live_only() / apply() with zero warnings.
    for countdown in [0, 1, 2] {
        let mut rt = make_rt(200, true, true, true, DismissAt::Never);
        let (hx, hy) = handle_center(&rt);
        rt.state.len_calls.set(0);
        rt.state.declined.set(0);
        rt.state.arm_mut_after_len.set(Some(countdown));
        double_click(&mut rt, hx, hy);
        rt.frame(0.0);
        rt.frame(0.3);
        assert!(rt.state.mut_countdown.get().is_none(), "countdown={countdown} not consumed");
        assert!(!rt.state.active.get(), "countdown={countdown} did not deactivate");
        assert!(rt.state.declined.get() >= 1, "countdown={countdown} lens must decline");
        assert_eq!(rt.state.len_calls.get(), 1, "countdown={countdown}");
        assert_eq!((rt.state.fits, rt.state.fit_withs, rt.state.resize_ends), (0, 0, 0), "countdown={countdown}");
        assert!(rt.live_only_warnings().is_empty(), "countdown={countdown}: {:?}", rt.live_only_warnings());
    }

    // Mid-callback dismissal in on_column_fit skips on_column_fit_with and on_column_resize_end.
    let mut rt = make_rt(4, true, true, true, DismissAt::OnFit);
    let (hx, hy) = handle_center(&rt);
    double_click(&mut rt, hx, hy);
    rt.frame(0.0);
    rt.frame(0.3);
    assert_eq!((rt.state.fits, rt.state.fit_withs, rt.state.resize_ends), (1, 0, 0));
    assert!(rt.live_only_warnings().is_empty(), "{:?}", rt.live_only_warnings());

    // Mid-callback replacement in on_column_fit_with skips on_column_resize_end.
    let mut rt = make_rt(4, true, true, true, DismissAt::OnFitWithReplace);
    let (hx, hy) = handle_center(&rt);
    double_click(&mut rt, hx, hy);
    rt.frame(0.0);
    rt.frame(0.3);
    assert_eq!((rt.state.fits, rt.state.fit_withs, rt.state.resize_ends), (1, 1, 0));
    assert_eq!(rt.state.dialog.as_ref().unwrap().table.column_width("name"), None);
    assert!(rt.live_only_warnings().is_empty(), "{:?}", rt.live_only_warnings());

    // fit_on_double_click(false): on_column_fit dismissal skips on_column_fit_with.
    let mut rt = make_rt(4, false, true, true, DismissAt::OnFit);
    let (hx, hy) = handle_center(&rt);
    double_click(&mut rt, hx, hy);
    rt.frame(0.0);
    rt.frame(0.3);
    assert_eq!((rt.state.fits, rt.state.fit_withs, rt.state.resize_ends), (1, 0, 0));
    assert!(rt.live_only_warnings().is_empty(), "{:?}", rt.live_only_warnings());

    // Non-measured double-click: skips on_column_fit on None, and skips reset_divider_widths on replacement.
    let mut rt = make_rt(4, false, true, false, DismissAt::Never);
    let (hx, hy) = handle_center(&rt);
    rt.update(|s, _| s.dialog = None);
    double_click(&mut rt, hx, hy);
    rt.frame(0.0);
    assert_eq!(rt.state.fits, 0);

    let mut rt = make_rt(4, false, false, false, DismissAt::Never);
    let (hx, hy) = handle_center(&rt);
    rt.update(|s, _| {
        let mut next = Dialog::new(2, 4);
        next.table.set_column_width("name", 140.0);
        s.dialog = Some(next);
    });
    double_click(&mut rt, hx, hy);
    rt.frame(0.0);
    rt.frame(0.3);
    assert_eq!(rt.state.dialog.as_ref().unwrap().table.column_width("name"), Some(140.0));
    assert!(rt.live_only_warnings().is_empty(), "{:?}", rt.live_only_warnings());
}

#[test]
fn declining_get_mut_after_row_id_preserves_table_state_without_default_overwrite() {
    struct App {
        dialog: Dialog,
        active: StdCell<bool>,
        drop_on_row_id: StdCell<bool>,
        selects: usize,
        unhandled: Vec<Key>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let t = Table::new_opt(
            |s: &App| if s.active.get() { Some(&s.dialog.table) } else { None },
            |s: &mut App| if s.active.get() { Some(&mut s.dialog.table) } else { None },
            |s: &App| s.dialog.rows.len(),
            |s: &App, i| {
                if s.drop_on_row_id.replace(false) {
                    s.active.set(false);
                }
                Cow::Borrowed(s.dialog.rows[i].as_str())
            },
        )
        .key("opt-tbl")
        .column(TableColumn::new("name", "Name").width(200.0).sortable())
        .cell(|s: &App, i, _| Cell::text(s.dialog.rows[i].clone()))
        .on_select(|s: &mut App, _, _| s.selects += 1)
        .build(s, &k)
        .h(H);
        col().size(W, H).child(t)
    }

    let mut dialog = Dialog::new(1, 3);
    dialog.table.set_column_width("name", 180.0);
    dialog.table.set_sort("name", SortDir::Ascending);
    dialog.table.select("r0");
    let mut rt = Runtime::new(
        App {
            dialog,
            active: StdCell::new(true),
            drop_on_row_id: StdCell::new(false),
            selects: 0,
            unhandled: Vec::new(),
        },
        view,
        (W, H),
        Env::new(true, 1.0),
    );
    rt.on_key = Some(|s, ev, _| {
        s.unhandled.push(ev.key.clone());
        true
    });
    settle(&mut rt, 4);

    // Row click where row_id invalidates the binding before get_mut(s) runs must keep TableState intact.
    let (rx, ry) = center(find_one(&rt, "r1", |e| e.role == "row" && e.key.as_deref() == Some("r1")).rect);
    rt.state.drop_on_row_id.set(true);
    rt.pointer_down(rx, ry);
    rt.pointer_up(rx, ry);
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.active.get());
    assert_eq!(rt.state.selects, 0);
    assert_eq!(rt.state.dialog.table.column_width("name"), Some(180.0));
    assert_eq!(rt.state.dialog.table.sort(), Some(("name", SortDir::Ascending)));
    assert_eq!(rt.state.dialog.table.cursor(), Some("r0"));

    // Restore, focus, and press Down where row_id invalidates the binding before get_mut(s) runs.
    rt.update(|s, _| s.active.set(true));
    settle(&mut rt, 2);
    rt.update(|_, tx| tx.focus("opt-tbl", false));
    settle(&mut rt, 2);
    rt.state.drop_on_row_id.set(true);
    rt.key(key_ev(Key::Down));
    rt.frame(1.0 / 60.0);
    rt.frame(0.3);
    assert!(!rt.state.active.get());
    assert_eq!(rt.state.selects, 0);
    assert_eq!(rt.state.unhandled, vec![Key::Down]);
    assert_eq!(rt.state.dialog.table.column_width("name"), Some(180.0));
    assert_eq!(rt.state.dialog.table.sort(), Some(("name", SortDir::Ascending)));
    assert_eq!(rt.state.dialog.table.cursor(), Some("r0"));
    assert!(rt.live_only_warnings().is_empty(), "{:?}", rt.live_only_warnings());
}
