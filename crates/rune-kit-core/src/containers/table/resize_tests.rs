//! Unit and headless runtime tests for paired header-divider column resizing and double-click
//! reset in [`Table`].

use std::borrow::Cow;

use rune::runtime::ElementInfo;
use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, col, row};

use super::state::clamp_pair_resize;
use super::{Cell, ColumnResizeMode, Table, TableColumn, TableState, TableStyle};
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
    for _ in 0..60 {
        rt.frame(1.0 / 60.0);
    }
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
    rt.update(|s, tx| {
        s.table.set_column_width("method", 110.0);
        tx.instant();
    });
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
    rt.update(|s, tx| {
        s.table.reset_column_width("method");
        tx.instant();
    });
    rt.frame(0.0);
    rt.frame(0.0);
    assert_close(header(&rt, "path").rect[2], path0, "path restored to flex share");
    assert_close(header(&rt, "status").rect[2], status0, "status restored to declared width");
}

#[test]
fn cancelling_paired_resize_with_escape_restores_both_columns() {
    for preset in [(None, None), (Some(320.0), Some(110.0))] {
        let mut rt = network_runtime();
        rt.update(|s, tx| {
            if let Some(w) = preset.0 {
                s.table.set_column_width("path", w);
            }
            if let Some(w) = preset.1 {
                s.table.set_column_width("status", w);
            }
            tx.instant();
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
    rt.update(|s, tx| {
        s.table.hide_column("status");
        tx.instant();
    });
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

#[test]
fn fractional_flex_sibling_keeps_width_when_adjacent_flex_column_becomes_fixed() {
    struct FractionalApp {
        table: TableState,
    }

    fn view(s: &FractionalApp, _: &mut Cx<FractionalApp>) -> El {
        let k = Kit::neutral(true);
        let style = TableStyle { cell_pad: 0.0, ..TableStyle::from_kit(&k) };
        col().size(600.0, 200.0).child(
            Table::new(
                |s: &FractionalApp| &s.table,
                |s: &mut FractionalApp| &mut s.table,
                |_: &FractionalApp| 2,
                |_: &FractionalApp, i| Cow::Owned(format!("r{i}")),
            )
            .style(style)
            .column(TableColumn::new("a", "A").flex(0.5))
            .column(TableColumn::new("b", "B").flex(1.0))
            .column(TableColumn::new("c", "C").width(120.0))
            .cell(|_: &FractionalApp, i, col| Cell::text(format!("{col}-{i}")))
            .build(s, &k)
            .h(200.0),
        )
    }

    let mut rt = Runtime::new(
        FractionalApp { table: TableState::new() },
        view,
        (600.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    // Before drag: 600 - 120 = 480 split 0.5 : 1.0 -> 160 | 320 | 120 (divider 2 at 480).
    let a0 = header(&rt, "a").rect;
    let b0 = header(&rt, "b").rect;
    let c0 = header(&rt, "c").rect;
    assert_close(a0[2], 160.0, "a starts at 160");
    assert_close(b0[2], 320.0, "b starts at 320");
    assert_close(c0[2], 120.0, "c starts at 120");
    assert_close(b0[0] + b0[2], 480.0, "divider 2 starts at 480");

    // Drag divider 2 (B|C) left by 20 pt: B becomes 300, C becomes 140,
    // and un-overridden Flex(0.5) A stays at 160 so divider 2 lands at 460.
    drag_handle(&mut rt, "Resize B", -20.0);
    let a1 = header(&rt, "a").rect;
    let b1 = header(&rt, "b").rect;
    let c1 = header(&rt, "c").rect;
    assert_eq!(rt.state.table.column_width("a"), None, "a stays flex without an explicit override");
    assert_close(a1[0], 0.0, "a left edge stays at 0");
    assert_close(a1[2], 160.0, "a stays at 160 instead of shrinking to 80");
    assert_close(b1[0], 160.0, "b left edge stays at 160");
    assert_close(b1[2], 300.0, "b shrinks by 20 to 300");
    assert_close(b1[0] + b1[2], 460.0, "divider 2 lands at 460");
    assert_close(c1[0], 460.0, "c left edge lands at 460");
    assert_close(c1[2], 140.0, "c grows by 20 to 140");
    for cell in find_all(&rt, |e| e.role == "gridcell" && e.key.as_deref() == Some("a")) {
        assert_close(cell.rect[2], 160.0, "a body cell matches 160 header width");
    }
    for cell in find_all(&rt, |e| e.role == "gridcell" && e.key.as_deref() == Some("c")) {
        assert_close(cell.rect[0], 460.0, "c body cell x matches 460 divider");
        assert_close(cell.rect[2], 140.0, "c body cell width matches 140 header width");
    }

    // Double-clicking divider 2 restores 160 | 320 | 120 cleanly.
    rt.frame(1.0);
    double_click_handle(&mut rt, "Resize B");
    assert_eq!(rt.state.table.column_width("b"), None);
    assert_eq!(rt.state.table.column_width("c"), None);
    assert_close(header(&rt, "a").rect[2], 160.0, "a restored to 160");
    assert_close(header(&rt, "b").rect[2], 320.0, "b restored to 320");
    assert_close(header(&rt, "c").rect[2], 120.0, "c restored to 120");
}

#[test]
fn sub_unit_declared_flex_preserves_untouched_fill_and_tracks_divider_drag() {
    struct SubFlexApp {
        table: TableState,
    }

    fn view(s: &SubFlexApp, _: &mut Cx<SubFlexApp>) -> El {
        let k = Kit::neutral(true);
        let style = TableStyle { cell_pad: 0.0, ..TableStyle::from_kit(&k) };
        col().size(600.0, 200.0).child(
            Table::new(
                |s: &SubFlexApp| &s.table,
                |s: &mut SubFlexApp| &mut s.table,
                |_: &SubFlexApp| 2,
                |_: &SubFlexApp, i| Cow::Owned(format!("r{i}")),
            )
            .style(style)
            .column(TableColumn::new("a", "A").flex(0.3))
            .column(TableColumn::new("b", "B").flex(0.3))
            .column(TableColumn::new("c", "C").width(120.0))
            .cell(|_: &SubFlexApp, i, col| Cell::text(format!("{col}-{i}")))
            .build(s, &k)
            .h(200.0),
        )
    }

    let mut rt = Runtime::new(
        SubFlexApp { table: TableState::new() },
        view,
        (600.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    // Untouched sum(grow) = 0.6 < 1.0 preserves partial-fill semantics: 144 | 144 | 120.
    assert_close(header(&rt, "a").rect[2], 144.0, "untouched a fills 0.3 of 480");
    assert_close(header(&rt, "b").rect[2], 144.0, "untouched b fills 0.3 of 480");
    assert_close(header(&rt, "c").rect[2], 120.0, "untouched c fixed at 120");

    // Dragging divider 2 left 20 pt keeps a at 144 and moves divider 2 from 288 to 268.
    drag_handle(&mut rt, "Resize B", -20.0);
    let b1 = header(&rt, "b").rect;
    assert_close(header(&rt, "a").rect[2], 144.0, "a stays at 144");
    assert_close(b1[2], 124.0, "b shrinks to 124");
    assert_close(header(&rt, "c").rect[2], 140.0, "c grows to 140");
    assert_close(b1[0] + b1[2], 268.0, "divider 2 lands at 268");
    assert_eq!(rt.state.table.column_width("a"), None, "a stays un-overridden");
}

#[test]
fn clamped_zero_delta_drag_leaves_unoverridden_flex_columns_unset() {
    struct ClampedApp {
        table: TableState,
    }

    fn view(s: &ClampedApp, _: &mut Cx<ClampedApp>) -> El {
        let k = Kit::neutral(true);
        col().size(600.0, 200.0).child(
            Table::new(
                |s: &ClampedApp| &s.table,
                |s: &mut ClampedApp| &mut s.table,
                |_: &ClampedApp| 2,
                |_: &ClampedApp, i| Cow::Owned(format!("r{i}")),
            )
            .column(TableColumn::new("left", "Left").flex(1.0).min(100.0))
            .column(TableColumn::new("right", "Right").width(120.0).min(80.0).max(120.0))
            .cell(|_: &ClampedApp, i, col| Cell::text(format!("{col}-{i}")))
            .build(s, &k)
            .h(200.0),
        )
    }

    fn min_flex_view(s: &ClampedApp, _: &mut Cx<ClampedApp>) -> El {
        let k = Kit::neutral(true);
        col().size(240.0, 200.0).child(
            Table::new(
                |s: &ClampedApp| &s.table,
                |s: &mut ClampedApp| &mut s.table,
                |_: &ClampedApp| 2,
                |_: &ClampedApp, i| Cow::Owned(format!("r{i}")),
            )
            .column(TableColumn::new("a", "A").flex(1.0).min(120.0))
            .column(TableColumn::new("b", "B").flex(1.0).min(120.0))
            .cell(|_: &ClampedApp, i, col| Cell::text(format!("{col}-{i}")))
            .build(s, &k)
            .h(200.0),
        )
    }

    let mut rt = Runtime::new(
        ClampedApp { table: TableState::new() },
        view,
        (600.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    // 1. Right is already at its max (120), so dragging Left|Right left clamps delta to 0.
    //    Neither column moved, so un-overridden flex/fixed widths stay unset in TableState.
    drag_handle(&mut rt, "Resize Left", -60.0);
    assert_eq!(rt.state.table.column_width("left"), None, "zero-delta drag must not freeze flex left");
    assert_eq!(rt.state.table.column_width("right"), None, "zero-delta drag must not write right override");
    assert_close(header(&rt, "left").rect[2], 480.0, "left stays at 480");
    assert_close(header(&rt, "right").rect[2], 120.0, "right stays at 120");

    // 2. Dragging right (+30, valid) then returning left into the clamped 0-delta zone (-50)
    //    within one drag restores both columns back to their un-overridden state.
    let h = handle_rect(&rt, "Resize Left");
    let (x, y) = (h[0] + h[2] * 0.5, h[1] + h[3] * 0.5);
    rt.pointer_down(x, y);
    rt.frame(0.0);
    rt.pointer_move(x + 30.0, y);
    rt.frame(0.0);
    assert_eq!(rt.state.table.column_width("left"), Some(510.0));
    assert_eq!(rt.state.table.column_width("right"), Some(90.0));
    rt.pointer_move(x - 50.0, y);
    rt.frame(0.0);
    assert_eq!(rt.state.table.column_width("left"), None, "returning to 0-delta restores flex left");
    assert_eq!(rt.state.table.column_width("right"), None, "returning to 0-delta restores right");
    rt.pointer_up(x - 50.0, y);
    rt.frame(0.0);
    assert_eq!(rt.state.table.column_width("left"), None);
    assert_eq!(rt.state.table.column_width("right"), None);

    // 3. Two adjacent flex columns already at their min bounds: dragging either way clamps
    //    delta to 0 and leaves both flex columns un-overridden.

    let mut rt_min = Runtime::new(
        ClampedApp { table: TableState::new() },
        min_flex_view,
        (240.0, 200.0),
        Env::new(true, 1.0),
    );
    rt_min.frame(0.0);
    rt_min.frame(1.0 / 60.0);
    drag_handle(&mut rt_min, "Resize A", -40.0);
    assert_eq!(rt_min.state.table.column_width("a"), None);
    assert_eq!(rt_min.state.table.column_width("b"), None);
    drag_handle(&mut rt_min, "Resize A", 40.0);
    assert_eq!(rt_min.state.table.column_width("a"), None);
    assert_eq!(rt_min.state.table.column_width("b"), None);
}

#[test]
fn max_capped_fractional_flex_keeps_sibling_width_on_divider_drag() {
    struct CappedFlexApp {
        table: TableState,
        width: f32,
    }

    fn view(s: &CappedFlexApp, _: &mut Cx<CappedFlexApp>) -> El {
        let k = Kit::neutral(true);
        let style = TableStyle { cell_pad: 0.0, ..TableStyle::from_kit(&k) };
        col().size(s.width, 200.0).child(
            Table::new(
                |s: &CappedFlexApp| &s.table,
                |s: &mut CappedFlexApp| &mut s.table,
                |_: &CappedFlexApp| 2,
                |_: &CappedFlexApp, i| Cow::Owned(format!("r{i}")),
            )
            .style(style)
            .column(TableColumn::new("a", "A").flex(0.5))
            .column(TableColumn::new("b", "B").flex(1.0).max(100.0))
            .column(TableColumn::new("c", "C").width(120.0))
            .cell(|_: &CappedFlexApp, i, col| Cell::text(format!("{col}-{i}")))
            .build(s, &k)
            .h(200.0),
        )
    }

    // 1. Wide 600 pt table: Flex(1).max(100) caps at 100, leaving Flex(0.5) at 0.5 * 480 = 240.
    //    Before drag: 240 | 100 | 120 (divider 2 at 340).
    let mut rt = Runtime::new(
        CappedFlexApp { table: TableState::new(), width: 600.0 },
        view,
        (600.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    let a0 = header(&rt, "a").rect;
    let b0 = header(&rt, "b").rect;
    let c0 = header(&rt, "c").rect;
    assert_close(a0[2], 240.0, "a starts at 240");
    assert_close(b0[2], 100.0, "b caps at max 100");
    assert_close(c0[2], 120.0, "c starts at 120");
    assert_close(b0[0] + b0[2], 340.0, "divider 2 starts at 340");

    // Drag divider 2 (B|C) left by 20 pt: A must stay at 240 (never jumping to 380 or shrinking to 190),
    // B becomes 80, C becomes 140, and divider 2 lands at 320.
    drag_handle(&mut rt, "Resize B", -20.0);
    let a1 = header(&rt, "a").rect;
    let b1 = header(&rt, "b").rect;
    let c1 = header(&rt, "c").rect;
    assert_eq!(rt.state.table.column_width("a"), None, "a stays un-overridden flex");
    assert_close(a1[0], 0.0, "a left edge stays at 0");
    assert_close(a1[2], 240.0, "a stays at 240");
    assert_close(b1[0], 240.0, "b left edge stays at 240");
    assert_close(b1[2], 80.0, "b shrinks by 20 to 80");
    assert_close(b1[0] + b1[2], 320.0, "divider 2 moves left by exactly 20 to 320");
    assert_close(c1[0], 320.0, "c left edge lands at 320");
    assert_close(c1[2], 140.0, "c grows by 20 to 140");
    for (id, want) in [("a", a1), ("b", b1), ("c", c1)] {
        for cell in find_all(&rt, |e| e.role == "gridcell" && e.key.as_deref() == Some(id)) {
            assert_close(cell.rect[0], want[0], &format!("{id} body cell x matches header"));
            assert_close(cell.rect[2], want[2], &format!("{id} body cell width matches header"));
        }
    }

    // Double-clicking divider 2 restores 240 | 100 | 120.
    rt.frame(1.0);
    double_click_handle(&mut rt, "Resize B");
    assert_eq!(rt.state.table.column_width("b"), None);
    assert_eq!(rt.state.table.column_width("c"), None);
    assert_close(header(&rt, "a").rect[2], 240.0, "a restored to 240");
    assert_close(header(&rt, "b").rect[2], 100.0, "b restored to 100");
    assert_close(header(&rt, "c").rect[2], 120.0, "c restored to 120");

    // 2. Narrow 300 pt table: F_0 = 180, B caps at 100, remaining 80 < 0.5 * 180 = 90 so A fills 80.
    //    Dragging divider 2 left 20 pt keeps A at 80 (80 | 80 | 140).
    let mut rt_narrow = Runtime::new(
        CappedFlexApp { table: TableState::new(), width: 300.0 },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt_narrow.frame(0.0);
    rt_narrow.frame(1.0 / 60.0);
    assert_close(header(&rt_narrow, "a").rect[2], 80.0, "narrow a starts at 80");
    assert_close(header(&rt_narrow, "b").rect[2], 100.0, "narrow b caps at 100");
    assert_close(header(&rt_narrow, "c").rect[2], 120.0, "narrow c starts at 120");

    drag_handle(&mut rt_narrow, "Resize B", -20.0);
    assert_close(header(&rt_narrow, "a").rect[2], 80.0, "narrow a stays at 80");
    assert_close(header(&rt_narrow, "b").rect[2], 80.0, "narrow b shrinks to 80");
    assert_close(header(&rt_narrow, "c").rect[2], 140.0, "narrow c grows to 140");
}

#[test]
fn header_and_custom_rows_using_visible_columns_size_el_stay_aligned_on_fractional_flex_drags() {
    struct CustomRowApp {
        table: TableState,
        b_max: f32,
    }

    fn view(s: &CustomRowApp, _: &mut Cx<CustomRowApp>) -> El {
        let k = Kit::neutral(true);
        let style = TableStyle { cell_pad: 0.0, ..TableStyle::from_kit(&k) };
        let b_col = if s.b_max.is_finite() {
            TableColumn::new("b", "B").flex(1.0).max(s.b_max)
        } else {
            TableColumn::new("b", "B").flex(1.0)
        };
        let t = Table::new(
            |s: &CustomRowApp| &s.table,
            |s: &mut CustomRowApp| &mut s.table,
            |_: &CustomRowApp| 1,
            |_: &CustomRowApp, i| Cow::Owned(format!("r{i}")),
        )
        .style(style)
        .column(TableColumn::new("a", "A").flex(0.5))
        .column(b_col)
        .column(TableColumn::new("c", "C").width(120.0));

        let cols = t.visible_columns(s);
        let hdr = t.header(s, &k);
        let mut custom = row().key("custom-row").w_full().h(28.0);
        for c in &cols {
            custom = custom.child(
                c.size_el(row().key(format!("custom-{}", c.id())).h_full(), s.table.column_width(c.id())),
            );
        }
        col().size(600.0, 200.0).child(hdr).child(custom)
    }

    let assert_aligned = |rt: &Runtime<CustomRowApp>, expected: [(&str, f32, f32); 3], phase: &str| {
        for (id, want_x, want_w) in expected {
            let hr = header(rt, id).rect;
            let key = format!("custom-{id}");
            let cr = find_all(rt, |e| e.key.as_deref() == Some(key.as_str()))
                .into_iter()
                .next()
                .unwrap_or_else(|| panic!("missing custom cell {key}"))
                .rect;
            assert_close(hr[0], want_x, &format!("{phase} header {id} x"));
            assert_close(hr[2], want_w, &format!("{phase} header {id} width"));
            assert_close(cr[0], hr[0], &format!("{phase} custom {id} x matches header"));
            assert_close(cr[2], hr[2], &format!("{phase} custom {id} width matches header"));
        }
    };

    // 1. Uncapped Flex(0.5) | Flex(1.0) | Fixed(120): 160 | 320 | 120 -> drag -20 -> 160 | 300 | 140.
    let mut rt_uncapped = Runtime::new(
        CustomRowApp { table: TableState::new(), b_max: f32::INFINITY },
        view,
        (600.0, 200.0),
        Env::new(true, 1.0),
    );
    rt_uncapped.frame(0.0);
    rt_uncapped.frame(1.0 / 60.0);
    assert_aligned(&rt_uncapped, [("a", 0.0, 160.0), ("b", 160.0, 320.0), ("c", 480.0, 120.0)], "uncapped initial");

    drag_handle(&mut rt_uncapped, "Resize B", -20.0);
    assert_aligned(&rt_uncapped, [("a", 0.0, 160.0), ("b", 160.0, 300.0), ("c", 460.0, 140.0)], "uncapped dragged");

    rt_uncapped.frame(1.0);
    double_click_handle(&mut rt_uncapped, "Resize B");
    assert_aligned(&rt_uncapped, [("a", 0.0, 160.0), ("b", 160.0, 320.0), ("c", 480.0, 120.0)], "uncapped reset");

    // 2. Max-capped Flex(0.5) | Flex(1.0).max(100) | Fixed(120): 240 | 100 | 120 -> drag -20 -> 240 | 80 | 140.
    let mut rt_capped = Runtime::new(
        CustomRowApp { table: TableState::new(), b_max: 100.0 },
        view,
        (600.0, 200.0),
        Env::new(true, 1.0),
    );
    rt_capped.frame(0.0);
    rt_capped.frame(1.0 / 60.0);
    assert_aligned(&rt_capped, [("a", 0.0, 240.0), ("b", 240.0, 100.0), ("c", 340.0, 120.0)], "capped initial");

    drag_handle(&mut rt_capped, "Resize B", -20.0);
    assert_aligned(&rt_capped, [("a", 0.0, 240.0), ("b", 240.0, 80.0), ("c", 320.0, 140.0)], "capped dragged");

    rt_capped.frame(1.0);
    double_click_handle(&mut rt_capped, "Resize B");
    assert_aligned(&rt_capped, [("a", 0.0, 240.0), ("b", 240.0, 100.0), ("c", 340.0, 120.0)], "capped reset");
}

#[test]
fn single_resize_mode_resizes_only_dragged_column_and_grows_scroll_wide_content() {
    assert_eq!(ColumnResizeMode::default(), ColumnResizeMode::Pair);

    struct WideApp {
        table: TableState,
        mode: ColumnResizeMode,
        fit_on_dbl: bool,
        resize_ends: Vec<Vec<(String, f32)>>,
    }

    fn view(s: &WideApp, _: &mut Cx<WideApp>) -> El {
        let k = Kit::neutral(true);
        let mut t = Table::new(
            |s: &WideApp| &s.table,
            |s: &mut WideApp| &mut s.table,
            |_: &WideApp| 4,
            |_: &WideApp, i| Cow::Owned(format!("r{i}")),
        )
        .scroll_wide(true)
        .resize_mode(s.mode)
        .fit_on_double_click(s.fit_on_dbl)
        .column(TableColumn::new("c0", "Column 0").width(140.0).min(80.0).max(260.0));
        for c in 1..8 {
            t = t.column(
                TableColumn::new(format!("c{c}"), format!("Column {c}")).width(140.0).min(80.0),
            );
        }
        col().size(600.0, 300.0).child(
            t.cell(|_: &WideApp, i, c| Cell::text(format!("{c}-{i}")))
                .on_column_resize_end(|s: &mut WideApp, cols, _| {
                    s.resize_ends.push(cols.iter().map(|&(id, w)| (id.to_owned(), w)).collect());
                })
                .build(s, &k)
                .h(300.0),
        )
    }

    let content_w = |rt: &Runtime<WideApp>| {
        find_all(rt, |e| e.key.as_deref() == Some("content"))[0].rect[2]
    };

    // 1. Default Pair mode stays unchanged under scroll_wide(true): c0 and c1 trade width.
    let mut pair_rt = Runtime::new(
        WideApp {
            table: TableState::new(),
            mode: ColumnResizeMode::Pair,
            fit_on_dbl: false,
            resize_ends: Vec::new(),
        },
        view,
        (600.0, 300.0),
        Env::new(true, 1.0),
    );
    pair_rt.frame(0.0);
    pair_rt.frame(1.0 / 60.0);
    assert_close(content_w(&pair_rt), 1120.0, "pair initial content width");
    drag_handle(&mut pair_rt, "Resize Column 0", 60.0);
    assert_close(header(&pair_rt, "c0").rect[2], 200.0, "pair c0 widened");
    assert_close(header(&pair_rt, "c1").rect[2], 80.0, "pair c1 shrunk");
    assert_close(content_w(&pair_rt), 1120.0, "pair content width invariant");

    // 2. Single mode changes only c0, shifts c1 right, and updates content width.
    let mut rt = Runtime::new(
        WideApp {
            table: TableState::new(),
            mode: ColumnResizeMode::Single,
            fit_on_dbl: false,
            resize_ends: Vec::new(),
        },
        view,
        (600.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    // Active drag reports only c0; Escape cancels cleanly.
    let h = handle_rect(&rt, "Resize Column 0");
    let (hx, hy) = (h[0] + h[2] * 0.5, h[1] + h[3] * 0.5);
    rt.pointer_down(hx, hy);
    rt.frame(0.0);
    rt.pointer_move(hx + 30.0, hy);
    rt.frame(0.0);
    assert!(rt.state.table.is_resizing());
    assert_eq!(rt.state.table.resizing_columns(), Some(("c0", None)));
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(0.0);
    rt.pointer_up(hx + 30.0, hy);
    rt.frame(0.0);
    assert!(!rt.state.table.is_resizing());
    assert_eq!(rt.state.table.column_width("c0"), None);
    assert!(rt.state.resize_ends.is_empty());

    // Drag +60: c0 = 200, c1 = 140 (shifted to x = 200), content_w = 1180.
    rt.frame(1.0);
    drag_handle(&mut rt, "Resize Column 0", 60.0);
    assert_eq!(rt.state.table.column_width("c0"), Some(200.0));
    assert_eq!(rt.state.table.column_width("c1"), None);
    assert_close(header(&rt, "c0").rect[2], 200.0, "single c0 widened");
    assert_close(header(&rt, "c1").rect[2], 140.0, "single c1 unchanged");
    assert_close(header(&rt, "c1").rect[0], 200.0, "single c1 shifted right");
    assert_close(content_w(&rt), 1180.0, "single content width grown");
    assert_eq!(rt.state.resize_ends, vec![vec![("c0".to_owned(), 200.0)]]);

    // Clamps to max (260) and min (80) without touching c1.
    drag_handle(&mut rt, "Resize Column 0", 200.0);
    assert_eq!(rt.state.table.column_width("c0"), Some(260.0));
    assert_close(header(&rt, "c1").rect[2], 140.0, "single c1 unchanged at max");
    assert_close(content_w(&rt), 1240.0, "single content width at max");
    drag_handle(&mut rt, "Resize Column 0", -200.0);
    assert_eq!(rt.state.table.column_width("c0"), Some(80.0));
    assert_close(content_w(&rt), 1060.0, "single content width at min");

    // Double-click reset clears only c0, leaving c1's override intact.
    rt.update(|s, _| s.table.set_column_width("c1", 180.0));
    rt.frame(1.0);
    double_click_handle(&mut rt, "Resize Column 0");
    assert_eq!(rt.state.table.column_width("c0"), None);
    assert_eq!(rt.state.table.column_width("c1"), Some(180.0));

    // Double-click fit in Single mode fits only c0 and leaves c1's override intact.
    rt.update(|s, _| s.fit_on_dbl = true);
    rt.frame(1.0);
    double_click_handle(&mut rt, "Resize Column 0");
    assert!(rt.state.table.column_width("c0").is_some());
    assert_eq!(rt.state.table.column_width("c1"), Some(180.0));
}