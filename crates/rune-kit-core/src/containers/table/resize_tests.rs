//! Unit and headless runtime tests for paired header-divider column resizing and double-click
//! reset in [`Table`].

use std::borrow::Cow;

use rune::runtime::ElementInfo;
use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, col};

use super::state::clamp_pair_resize;
use super::{Cell, Table, TableColumn, TableState};
use crate::Kit;

const TABLE_W: f32 = 1000.0;
const TABLE_H: f32 = 300.0;

struct NetworkApp {
    table: TableState,
}

fn network_view(s: &NetworkApp, _: &mut Cx<NetworkApp>) -> El {
    let k = Kit::neutral(true);
    col().size(TABLE_W, TABLE_H).child(
        Table::new(
            |s: &NetworkApp| &s.table,
            |s: &mut NetworkApp| &mut s.table,
            |_: &NetworkApp| 6,
            |_: &NetworkApp, i| Cow::Owned(format!("r{i}")),
        )
        .column(TableColumn::new("num", "#").label("Row").width(48.0))
        .column(TableColumn::new("method", "Method").width(74.0))
        .column(TableColumn::new("host", "Host").flex(1.0))
        .column(TableColumn::new("path", "Path").flex(2.0))
        .column(TableColumn::new("status", "Status").width(64.0))
        .column(TableColumn::new("kind", "Type").width(96.0))
        .column(TableColumn::new("size", "Size").width(84.0))
        .column(TableColumn::new("time", "Time").width(72.0).max(120.0))
        .cell(|_: &NetworkApp, i, col| Cell::text(format!("{col}-{i}")))
        .build(s, &k)
        .h(TABLE_H),
    )
}

fn network_runtime() -> Runtime<NetworkApp> {
    let mut rt = Runtime::new(
        NetworkApp { table: TableState::new() },
        network_view,
        (TABLE_W, TABLE_H),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    rt
}

fn find_all<S: 'static>(rt: &Runtime<S>, pred: impl Fn(&ElementInfo) -> bool) -> Vec<ElementInfo> {
    rt.elements().into_iter().filter(pred).collect()
}

fn header<S: 'static>(rt: &Runtime<S>, id: &str) -> ElementInfo {
    find_all(rt, |e| e.role == "columnheader" && e.key.as_deref() == Some(id))
        .into_iter()
        .next()
        .unwrap_or_else(|| panic!("missing columnheader {id}"))
}

fn handle_rect<S: 'static>(rt: &Runtime<S>, label: &str) -> [f32; 4] {
    find_all(rt, |e| e.label.as_deref() == Some(label))
        .into_iter()
        .next()
        .unwrap_or_else(|| panic!("missing resize handle {label}"))
        .rect
}

fn drag_handle<S: 'static>(rt: &mut Runtime<S>, label: &str, dx: f32) {
    let h = handle_rect(rt, label);
    let (x, y) = (h[0] + h[2] * 0.5, h[1] + h[3] * 0.5);
    rt.pointer_down(x, y);
    rt.frame(0.0);
    for k in 1..=4 {
        rt.pointer_move(x + dx * k as f32 / 4.0, y);
        rt.frame(0.0);
    }
    rt.pointer_up(x + dx, y);
    rt.frame(0.0);
    rt.frame(0.0);
}

fn double_click_handle<S: 'static>(rt: &mut Runtime<S>, label: &str) {
    let h = handle_rect(rt, label);
    let (x, y) = (h[0] + h[2] * 0.5, h[1] + h[3] * 0.5);
    for _ in 0..2 {
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
    }
    rt.frame(0.0);
    for _ in 0..60 {
        rt.frame(1.0 / 60.0);
    }
}

fn assert_close(got: f32, want: f32, msg: &str) {
    assert!((got - want).abs() < 0.5, "{msg}: got {got}, want {want}");
}

#[test]
fn clamp_pair_resize_enforces_both_bounds_and_handles_degenerate_inputs() {
    // Normal left and right trades preserve total width.
    assert_eq!(clamp_pair_resize(200.0, 48.0, f32::INFINITY, 100.0, 48.0, f32::INFINITY, -60.0), (140.0, 160.0));
    assert_eq!(clamp_pair_resize(200.0, 48.0, f32::INFINITY, 100.0, 48.0, f32::INFINITY, 30.0), (230.0, 70.0));

    // Clamping at left.min stops both columns together.
    assert_eq!(clamp_pair_resize(100.0, 60.0, 200.0, 100.0, 40.0, 300.0, -90.0), (60.0, 140.0));
    // Clamping at right.min stops both columns together.
    assert_eq!(clamp_pair_resize(100.0, 40.0, 300.0, 100.0, 60.0, 200.0, 90.0), (140.0, 60.0));
    // Clamping at left.max stops both columns together.
    assert_eq!(clamp_pair_resize(100.0, 40.0, 125.0, 200.0, 40.0, 300.0, 90.0), (125.0, 175.0));
    // Clamping at right.max stops both columns together.
    assert_eq!(clamp_pair_resize(200.0, 40.0, 300.0, 100.0, 40.0, 130.0, -90.0), (170.0, 130.0));

    // Inverted bounds (max < min) yield to min without panicking.
    assert_eq!(clamp_pair_resize(80.0, 80.0, 40.0, 100.0, 48.0, 200.0, 30.0), (80.0, 100.0));

    // Impossible combined sum (left_from + right_from < left_min + right_min) does not panic.
    assert_eq!(clamp_pair_resize(30.0, 48.0, 200.0, 30.0, 48.0, 200.0, 10.0), (48.0, 48.0));

    // Non-finite dx leaves both columns at their starting widths.
    assert_eq!(clamp_pair_resize(120.0, 48.0, 300.0, 80.0, 48.0, 300.0, f32::NAN), (120.0, 80.0));
    assert_eq!(clamp_pair_resize(120.0, 48.0, 300.0, 80.0, 48.0, 300.0, f32::INFINITY), (120.0, 80.0));
    assert_eq!(clamp_pair_resize(120.0, 48.0, 300.0, 80.0, 48.0, 300.0, f32::NEG_INFINITY), (120.0, 80.0));
}

#[test]
fn reset_divider_widths_resets_pair_without_touching_other_columns() {
    let mut st = TableState::new();
    st.set_column_width("num", 60.0);
    st.set_column_width("path", 290.0);
    st.set_column_width("status", 144.0);
    st.set_column_width("time", 90.0);

    st.reset_divider_widths("path", Some("status"));
    assert_eq!(st.column_width("path"), None);
    assert_eq!(st.column_width("status"), None);
    assert_eq!(st.column_width("num"), Some(60.0));
    assert_eq!(st.column_width("time"), Some(90.0));

    st.reset_divider_widths("time", None);
    assert_eq!(st.column_width("time"), None);
    assert_eq!(st.column_width("num"), Some(60.0));
}

#[test]
fn interior_divider_trades_adjacent_widths_so_hairline_tracks_pointer_in_mixed_flex_table() {
    let mut rt = network_runtime();

    let host_before = header(&rt, "host").rect;
    let path_before = header(&rt, "path").rect;
    let status_before = header(&rt, "status").rect;
    let kind_before = header(&rt, "kind").rect;
    let divider_before = path_before[0] + path_before[2];
    assert_close(divider_before, status_before[0], "status starts at path's right edge");
    assert_close(status_before[2], 64.0, "status starts at declared fixed width");

    // 1. Drag Path|Status divider 80 pt left: Path shrinks by 80, Status grows by 80,
    //    Host (flex 1 to the left) and all non-adjacent columns stay put, and the hairline tracks 1:1.
    drag_handle(&mut rt, "Resize Path", -80.0);
    let host_after = header(&rt, "host").rect;
    let path_after = header(&rt, "path").rect;
    let status_after = header(&rt, "status").rect;
    let kind_after = header(&rt, "kind").rect;

    assert_close(host_after[0], host_before[0], "host x stays unchanged");
    assert_close(host_after[2], host_before[2], "host width stays unchanged");
    assert_close(path_after[0], path_before[0], "path left edge stays unchanged");
    assert_close(path_after[2], path_before[2] - 80.0, "path shrinks by 80");
    assert_close(path_after[0] + path_after[2], divider_before - 80.0, "dragged hairline moves 80 pt left");
    assert_close(status_after[0], divider_before - 80.0, "status left edge follows hairline");
    assert_close(status_after[2], 144.0, "status grows by 80");
    assert_close(kind_after[0], kind_before[0], "type x stays unchanged");
    assert_close(kind_after[2], kind_before[2], "type width stays unchanged");
    for cell in find_all(&rt, |e| e.role == "gridcell" && e.key.as_deref() == Some("status")) {
        assert_close(cell.rect[0], status_after[0], "status body cell x aligns with header");
        assert_close(cell.rect[2], status_after[2], "status body cell width aligns with header");
    }

    // 2. Drag Path|Status right by +120 pt (past Status's 48 pt min): Status stops at 48,
    //    delta is clamped to 144 - 48 = +96 pt, and Host still does not shift.
    drag_handle(&mut rt, "Resize Path", 120.0);
    assert_close(header(&rt, "host").rect[2], host_before[2], "host still unchanged on right clamp");
    assert_close(header(&rt, "status").rect[2], 48.0, "status clamped at min 48");
    assert_close(header(&rt, "path").rect[2], path_after[2] + 96.0, "path grows by exact clamped delta");
    assert_close(header(&rt, "kind").rect[0], kind_before[0], "type stays fixed");
}

#[test]
fn divider_right_of_flex_and_between_flex_columns_trade_without_shifting_neighbours() {
    let mut rt = network_runtime();

    let host0 = header(&rt, "host").rect;
    let path0 = header(&rt, "path").rect;
    let status0 = header(&rt, "status").rect;
    let kind0 = header(&rt, "kind").rect;
    let size0 = header(&rt, "size").rect;

    // 1. Divider right of the last flex column (Status|Type) dragged +30 pt right:
    //    Status widens rightwards (64 -> 94), Type shrinks (96 -> 66), Host & Path do not move.
    drag_handle(&mut rt, "Resize Status", 30.0);
    assert_close(header(&rt, "host").rect[2], host0[2], "host unchanged");
    assert_close(header(&rt, "path").rect[2], path0[2], "path unchanged");
    assert_close(header(&rt, "status").rect[0], status0[0], "status left edge stays put");
    assert_close(header(&rt, "status").rect[2], 94.0, "status widens by 30");
    assert_close(header(&rt, "kind").rect[0], kind0[0] + 30.0, "type left edge moves right by 30");
    assert_close(header(&rt, "kind").rect[2], 66.0, "type shrinks by 30");
    assert_close(header(&rt, "size").rect[0], size0[0], "size stays put");

    // 2. Divider between the two flex columns (Host|Path) dragged +50 pt right:
    //    Host grows by 50, Path shrinks by 50, Status/Type/Size stay put.
    drag_handle(&mut rt, "Resize Host", 50.0);
    assert_close(header(&rt, "host").rect[2], host0[2] + 50.0, "host grows by 50");
    assert_close(header(&rt, "path").rect[0], path0[0] + 50.0, "path shifts right by 50");
    assert_close(header(&rt, "path").rect[2], path0[2] - 50.0, "path shrinks by 50");
    assert_close(header(&rt, "status").rect[0], status0[0], "status stays put");
    assert_close(header(&rt, "status").rect[2], 94.0, "status keeps its resized width");
}

#[test]
fn paired_drag_clamps_to_left_and_right_min_and_max_bounds() {
    struct BoundsApp {
        table: TableState,
    }

    fn view(s: &BoundsApp, _: &mut Cx<BoundsApp>) -> El {
        let k = Kit::neutral(true);
        col().size(600.0, 200.0).child(
            Table::new(
                |s: &BoundsApp| &s.table,
                |s: &mut BoundsApp| &mut s.table,
                |_: &BoundsApp| 2,
                |_: &BoundsApp, i| Cow::Owned(format!("r{i}")),
            )
            .column(TableColumn::new("lead", "Lead").flex(1.0))
            .column(TableColumn::new("left", "Left").width(120.0).min(80.0).max(150.0))
            .column(TableColumn::new("right", "Right").width(120.0).min(70.0).max(145.0))
            .column(TableColumn::new("tail", "Tail").width(100.0))
            .cell(|_: &BoundsApp, i, col| Cell::text(format!("{col}-{i}")))
            .build(s, &k)
            .h(200.0),
        )
    }

    let mut rt = Runtime::new(BoundsApp { table: TableState::new() }, view, (600.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    let lead0 = header(&rt, "lead").rect[2];
    let tail0 = header(&rt, "tail").rect;

    // Drag far right: Left.max (150, +30) hits before Right.min (70, +50).
    drag_handle(&mut rt, "Resize Left", 200.0);
    assert_close(header(&rt, "left").rect[2], 150.0, "clamped by left.max");
    assert_close(header(&rt, "right").rect[2], 90.0, "right shrinks only by 30");
    assert_close(header(&rt, "lead").rect[2], lead0, "lead untouched");
    assert_close(header(&rt, "tail").rect[0], tail0[0], "tail untouched");

    // Drag far left from (150, 90): Right.max (145, -55) hits before Left.min (80, -70).
    drag_handle(&mut rt, "Resize Left", -200.0);
    assert_close(header(&rt, "left").rect[2], 95.0, "left shrinks only by 55");
    assert_close(header(&rt, "right").rect[2], 145.0, "clamped by right.max");
    assert_close(header(&rt, "lead").rect[2], lead0, "lead untouched");

    // Drag far left again from (95, 145): Right is already at Right.max so delta is 0.
    drag_handle(&mut rt, "Resize Left", -200.0);
    assert_close(header(&rt, "left").rect[2], 95.0, "left cannot shrink past right.max");
    assert_close(header(&rt, "right").rect[2], 145.0, "right stays at right.max");
}

#[test]
fn double_click_resets_both_adjacent_columns_and_preserves_other_custom_widths() {
    let mut rt = network_runtime();
    let path0 = header(&rt, "path").rect[2];
    let status0 = header(&rt, "status").rect[2];

    // Customize a non-adjacent column pair first, then drag Path|Status.
    rt.update(|s, _| s.table.set_column_width("method", 110.0));
    rt.frame(0.0);
    rt.frame(0.0);

    drag_handle(&mut rt, "Resize Path", -80.0);
    assert!(rt.state.table.column_width("path").is_some());
    assert_eq!(rt.state.table.column_width("status"), Some(144.0));
    assert_eq!(rt.state.table.column_width("method"), Some(110.0));

    // Advance past double-click interval, then double-click Path|Status divider.
    rt.frame(1.0);
    double_click_handle(&mut rt, "Resize Path");
    assert_eq!(rt.state.table.column_width("path"), None, "left column of pair resets");
    assert_eq!(rt.state.table.column_width("status"), None, "right column of pair resets");
    assert_eq!(rt.state.table.column_width("method"), Some(110.0), "unrelated custom width preserved");

    // Restoring Method too puts Path and Status right back at their original layout.
    rt.update(|s, _| s.table.reset_column_width("method"));
    rt.frame(0.0);
    rt.frame(0.0);
    assert_close(header(&rt, "path").rect[2], path0, "path restored to flex share");
    assert_close(header(&rt, "status").rect[2], status0, "status restored to declared width");
}

#[test]
fn cancelling_paired_resize_with_escape_restores_both_columns() {
    for preset in [(None, None), (Some(320.0), Some(110.0))] {
        let mut rt = network_runtime();
        rt.update(|s, _| {
            if let Some(w) = preset.0 {
                s.table.set_column_width("path", w);
            }
            if let Some(w) = preset.1 {
                s.table.set_column_width("status", w);
            }
        });
        rt.frame(0.0);
        rt.frame(0.0);

        let h = handle_rect(&rt, "Resize Path");
        let (x, y) = (h[0] + h[2] * 0.5, h[1] + h[3] * 0.5);
        rt.pointer_down(x, y);
        rt.pointer_move(x - 40.0, y);
        rt.frame(0.0);
        assert_ne!(rt.state.table.column_width("path"), preset.0);
        assert_ne!(rt.state.table.column_width("status"), preset.1);

        rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
        rt.frame(0.0);
        assert_eq!(rt.state.table.column_width("path"), preset.0);
        assert_eq!(rt.state.table.column_width("status"), preset.1);

        rt.pointer_up(x - 40.0, y);
        rt.frame(0.0);
        assert_eq!(rt.state.table.column_width("path"), preset.0);
        assert_eq!(rt.state.table.column_width("status"), preset.1);
    }
}

#[test]
fn trailing_divider_and_hidden_columns_behave_cleanly() {
    let mut rt = network_runtime();

    // 1. Trailing/rightmost divider (Time, no right neighbour): clamps cleanly to [48, 120]
    //    and double-click resets Time alone.
    drag_handle(&mut rt, "Resize Time", 200.0);
    assert_eq!(rt.state.table.column_width("time"), Some(120.0));
    drag_handle(&mut rt, "Resize Time", -200.0);
    assert_eq!(rt.state.table.column_width("time"), Some(48.0));
    rt.frame(1.0);
    double_click_handle(&mut rt, "Resize Time");
    assert_eq!(rt.state.table.column_width("time"), None);
    assert_close(header(&rt, "time").rect[2], 72.0, "trailing column restored to declared width");

    // 2. Hiding Status makes Type the adjacent visible column right of Path: dragging Path's
    //    divider trades width with Type while leaving hidden Status untouched.
    rt.update(|s, _| s.table.hide_column("status"));
    rt.frame(0.0);
    rt.frame(0.0);
    let host_w = header(&rt, "host").rect[2];
    let path_w = header(&rt, "path").rect[2];
    let kind_w = header(&rt, "kind").rect[2];
    drag_handle(&mut rt, "Resize Path", -40.0);
    assert_close(header(&rt, "host").rect[2], host_w, "host unchanged when pairing across hidden column");
    assert_close(header(&rt, "path").rect[2], path_w - 40.0, "path shrinks by 40");
    assert_close(header(&rt, "kind").rect[2], kind_w + 40.0, "adjacent visible type grows by 40");
    assert_eq!(rt.state.table.column_width("status"), None, "hidden status untouched");
}