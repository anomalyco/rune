//! Table: `Table::scroll_bar` / `Table::scroll_bar_styled`, sideways Left/Right keys on
//! `scroll_wide` tables (LTR & RTL), `Table::selectable_cells`, and `TableColumn::label`.

use std::borrow::Cow;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use rune::runtime::ElementInfo;
use rune::{Cx, Direction, El, Env, Key, KeyEvent, Mods, Runtime, ScrollBars, col};
use rune_kit::{Cell, Kit, ScrollBarStyle, Table, TableColumn, TableState};
use serde_json::Value;

use crate::support::{find_all, find_key};

const W: f32 = 480.0;
const H: f32 = 260.0;

#[allow(clippy::large_enum_variant)]
enum BarCfg {
    Default,
    Off,
    Kit,
    Styled(ScrollBarStyle),
}

struct App {
    table: TableState,
    cols: usize,
    col_w: f32,
    rows: usize,
    scroll_wide: bool,
    virtual_columns: bool,
    frozen_columns: usize,
    selectable_cells: bool,
    bar: BarCfg,
    rtl: bool,
    selects: usize,
    unhandled_keys: Vec<Key>,
    runs: Arc<AtomicUsize>,
}

impl App {
    fn wide(cols: usize, rows: usize) -> Self {
        Self {
            table: TableState::new().key("grid"),
            cols,
            col_w: 120.0,
            rows,
            scroll_wide: true,
            virtual_columns: false,
            frozen_columns: 0,
            selectable_cells: false,
            bar: BarCfg::Default,
            rtl: false,
            selects: 0,
            unhandled_keys: Vec::new(),
            runs: Arc::new(AtomicUsize::new(0)),
        }
    }
}

fn view(s: &App, _: &mut Cx<App>) -> El {
    s.runs.fetch_add(1, Ordering::Relaxed);
    let k = Kit::neutral(true);
    let mut t = Table::new(
        |s: &App| &s.table,
        |s: &mut App| &mut s.table,
        |s: &App| s.rows,
        |_: &App, i| Cow::Owned(format!("r{i}")),
    )
    .name("CSV")
    .scroll_wide(s.scroll_wide)
    .virtual_columns(s.virtual_columns)
    .frozen_columns(s.frozen_columns)
    .selectable_cells(s.selectable_cells)
    .on_select(|s: &mut App, _, _| s.selects += 1);
    t = match s.bar {
        BarCfg::Default => t,
        BarCfg::Off => t.scroll_bar(false),
        BarCfg::Kit => t.scroll_bar(true),
        BarCfg::Styled(style) => t.scroll_bar_styled(style),
    };
    for c in 0..s.cols {
        let col_def = if c == 0 {
            TableColumn::new("c0", "#").label("Row").width(s.col_w)
        } else {
            TableColumn::new(format!("c{c}"), format!("Col {c}")).flex(1.0).min(s.col_w)
        };
        t = t.column(col_def);
    }
    let table_el = t
        .cell(|_: &App, i, col| match col {
            "c0" => Cell::text(format!("row-{i}")),
            _ => Cell::text(format!("val-{i}-{col}")),
        })
        .build(s, &k);
    let mut root = col().size(W, H).child(table_el.h(H));
    if s.rtl {
        root = root.dir(Direction::Rtl);
    }
    root
}

fn frames<S>(rt: &mut Runtime<S>, n: usize) {
    for _ in 0..n {
        rt.frame(1.0 / 60.0);
    }
}

fn find_suffix<S>(rt: &Runtime<S>, suffix: &str) -> Option<ElementInfo> {
    rt.elements().into_iter().find(|e| e.path.ends_with(suffix))
}

fn find_thumb<S>(rt: &Runtime<S>, track: &str) -> ElementInfo {
    let needle = format!("/{track}/thumb-slot/thumb");
    find_suffix(rt, &needle).unwrap_or_else(|| panic!("missing thumb under {track}"))
}

fn header_by_id<S>(rt: &Runtime<S>, id: &str) -> Option<ElementInfo> {
    find_all(rt, |e| e.role == "columnheader" && e.key.as_deref() == Some(id)).into_iter().next()
}

fn find_a11y<'a>(v: &'a Value, role: &str, key: &str) -> Option<&'a Value> {
    if v["role"] == role && v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, role, key))
}

#[test]
fn table_scroll_bars_off_by_default_and_wide_table_mounts_draggable_xy_bars() {
    // Defaults mount no scroll bars.
    for cfg in [BarCfg::Default, BarCfg::Off] {
        let mut app = App::wide(10, 40);
        app.bar = cfg;
        let mut rt = Runtime::new(app, view, (W, H), Env::new(true, 1.0));
        rt.set_system_scroll_bars(ScrollBars::Always);
        frames(&mut rt, 4);
        assert!(find_key(&rt, "scroll-bar").is_none());
        assert!(find_key(&rt, "scroll-bar-x").is_none());
    }

    // Narrow table with scroll_bar(true) mounts vertical bar only.
    let mut narrow = App::wide(3, 40);
    narrow.scroll_wide = false;
    narrow.bar = BarCfg::Kit;
    let mut rt = Runtime::new(narrow, view, (W, H), Env::new(true, 1.0));
    rt.set_system_scroll_bars(ScrollBars::Always);
    frames(&mut rt, 4);
    assert!(find_key(&rt, "scroll-bar").is_some(), "vertical bar mounted");
    assert!(find_key(&rt, "scroll-bar-x").is_none(), "no horizontal bar when scroll_wide is false");

    // Wide table with scroll_bar(true) mounts both bars, clears sticky header, and drags sideways.
    let mut wide = App::wide(10, 40);
    wide.bar = BarCfg::Kit;
    wide.virtual_columns = true;
    wide.frozen_columns = 1;
    let mut rt = Runtime::new(wide, view, (W, H), Env::new(true, 1.0));
    rt.set_system_scroll_bars(ScrollBars::Always);
    frames(&mut rt, 4);

    let v_track = find_key(&rt, "scroll-bar").expect("vertical bar mounted").rect;
    let h_track = find_key(&rt, "scroll-bar-x").expect("horizontal bar mounted").rect;
    assert!(v_track[1] >= 30.0 - 0.5, "vertical track clears 30 pt sticky header: {v_track:?}");
    assert!(v_track[1] + v_track[3] < h_track[1], "vertical clears horizontal corner: {v_track:?} vs {h_track:?}");
    assert!(h_track[0] + h_track[2] < v_track[0], "horizontal clears vertical corner: {h_track:?} vs {v_track:?}");
    assert!(header_by_id(&rt, "c9").is_none_or(|h| h.visible[2] < 1.0), "last column initially offscreen");

    // Drag the horizontal thumb to the right end to reveal c9.
    let ht = find_thumb(&rt, "scroll-bar-x").rect;
    let (hx, hy) = (ht[0] + ht[2] / 2.0, ht[1] + ht[3] / 2.0);
    rt.pointer_move(hx, hy);
    rt.pointer_down(hx, hy);
    rt.pointer_move(h_track[0] + h_track[2], hy);
    frames(&mut rt, 4);
    rt.pointer_up(h_track[0] + h_track[2], hy);
    frames(&mut rt, 4);

    let c9 = header_by_id(&rt, "c9").expect("last column mounted after dragging horizontal bar");
    assert!(c9.visible[2] > 20.0, "last column visible after horizontal thumb drag: {:?}", c9.visible);
    let c0 = header_by_id(&rt, "c0").expect("frozen col stays mounted");
    assert!(c0.rect[0].abs() < 0.5, "frozen column stays pinned at x=0: {:?}", c0.rect);

    // Wide table whose columns fit still measures wrapped viewport width so flex columns fill W.
    let mut fits = App::wide(3, 5);
    fits.col_w = 80.0;
    fits.bar = BarCfg::Styled(ScrollBarStyle::from_kit(&Kit::neutral(true)).always_visible());
    let mut rt = Runtime::new(fits, view, (W, H), Env::new(true, 1.0));
    rt.set_system_scroll_bars(ScrollBars::Always);
    frames(&mut rt, 4);
    let last_edge = header_by_id(&rt, "c2").expect("c2").rect;
    assert!((last_edge[0] + last_edge[2] - W).abs() < 1.0, "flex columns still fill viewport width: {last_edge:?}");

    // Disabling after styled removes bars.
    rt.update(|s, tx| {
        tx.instant();
        s.bar = BarCfg::Off;
    });
    frames(&mut rt, 2);
    assert!(find_key(&rt, "scroll-bar").is_none());
    assert!(find_key(&rt, "scroll-bar-x").is_none());
}

#[test]
fn wide_table_sideways_keys_scroll_and_keep_home_end_on_rows() {
    let mut app = App::wide(10, 20);
    app.bar = BarCfg::Kit;
    app.virtual_columns = true;
    app.frozen_columns = 1;
    let mut rt = Runtime::new(app, view, (W, H), Env::new(true, 1.0));
    rt.on_key = Some(|s, ev, _| {
        s.unhandled_keys.push(ev.key.clone());
        true
    });
    rt.set_system_scroll_bars(ScrollBars::Always);
    frames(&mut rt, 4);

    // Focus the table.
    rt.update(|_, tx| tx.focus("grid", true));
    frames(&mut rt, 2);

    // Start at x = 0; c1 is right after frozen c0 at x = 120.
    let c1_x0 = header_by_id(&rt, "c1").expect("c1").rect[0];
    assert!((c1_x0 - 120.0).abs() < 0.5, "initial c1 x: {c1_x0}");

    // Press Right several times: scrolls sideways and keeps view rebuilds to column window moves only.
    for _ in 0..4 {
        rt.key(KeyEvent { key: Key::Right, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
    }
    frames(&mut rt, 2);
    assert!(rt.state.unhandled_keys.is_empty(), "Right consumed by wide table: {:?}", rt.state.unhandled_keys);
    let c1_after_right = header_by_id(&rt, "c1").expect("c1").rect[0];
    assert!(c1_after_right < c1_x0 - 100.0, "Right scrolled columns left: {c1_x0} -> {c1_after_right}");

    // Keep pressing Right until c9 is revealed.
    for _ in 0..20 {
        rt.key(KeyEvent { key: Key::Right, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
    }
    frames(&mut rt, 2);
    let c9 = header_by_id(&rt, "c9").expect("c9 mounted after Right keys");
    assert!(c9.visible[2] > 20.0, "c9 visible after Right keys: {:?}", c9.visible);

    // Press Left to scroll back.
    for _ in 0..30 {
        rt.key(KeyEvent { key: Key::Left, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
    }
    frames(&mut rt, 2);
    let c1_back = header_by_id(&rt, "c1").expect("c1 back").rect[0];
    assert!((c1_back - c1_x0).abs() < 1.0, "Left scrolled back to start: {c1_back}");

    // Home and End stay on rows.
    rt.key(KeyEvent { key: Key::End, mods: Mods::default() });
    frames(&mut rt, 2);
    assert_eq!(rt.state.table.cursor(), Some("r19"));
    rt.key(KeyEvent { key: Key::Home, mods: Mods::default() });
    frames(&mut rt, 2);
    assert_eq!(rt.state.table.cursor(), Some("r0"));

    // Shift+Right is not swallowed by horizontal scroll.
    rt.key(KeyEvent { key: Key::Right, mods: Mods { shift: true, ..Mods::default() } });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.unhandled_keys, vec![Key::Right], "Shift+Right stays unconsumed for selection");

    // Non-wide table leaves Left/Right unconsumed.
    let mut narrow = App::wide(3, 10);
    narrow.scroll_wide = false;
    let mut nrt = Runtime::new(narrow, view, (W, H), Env::new(true, 1.0));
    nrt.on_key = Some(|s, ev, _| {
        s.unhandled_keys.push(ev.key.clone());
        true
    });
    frames(&mut nrt, 3);
    nrt.update(|_, tx| tx.focus("grid", true));
    frames(&mut nrt, 2);
    nrt.key(KeyEvent { key: Key::Right, mods: Mods::default() });
    nrt.frame(1.0 / 60.0);
    assert_eq!(nrt.state.unhandled_keys, vec![Key::Right], "non-wide table does not swallow Right");

    // RTL: Left advances horizontally, Right scrolls back.
    let mut rtl = App::wide(8, 10);
    rtl.rtl = true;
    let mut rrt = Runtime::new(rtl, view, (W, H), Env::new(true, 1.0));
    frames(&mut rrt, 4);
    rrt.update(|_, tx| tx.focus("grid", true));
    frames(&mut rrt, 2);
    let c0_rtl_before = header_by_id(&rrt, "c0").expect("c0 rtl").rect[0];
    for _ in 0..4 {
        rrt.key(KeyEvent { key: Key::Left, mods: Mods::default() });
        rrt.frame(1.0 / 60.0);
    }
    frames(&mut rrt, 2);
    let c0_rtl_after = header_by_id(&rrt, "c0").expect("c0 rtl").rect[0];
    assert!(c0_rtl_after > c0_rtl_before + 100.0, "RTL Left scrolls toward end: {c0_rtl_before} -> {c0_rtl_after}");
}

#[test]
fn selectable_cells_drag_copies_substring_and_html_while_click_selects_row() {
    let mut app = App::wide(4, 10);
    app.selectable_cells = true;
    let mut rt = Runtime::new(app, view, (W, H), Env::new(true, 1.0));
    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);
    frames(&mut rt, 4);

    // Find row 0's c1 cell ("val-0-c1") and c2 cell ("val-0-c2").
    let c1_text = find_all(&rt, |e| e.text.as_deref() == Some("val-0-c1"))
        .into_iter()
        .next()
        .expect("val-0-c1 text");
    let c2_text = find_all(&rt, |e| e.text.as_deref() == Some("val-0-c2"))
        .into_iter()
        .next()
        .expect("val-0-c2 text");
    let [x, y, w, h] = c1_text.rect;
    let cy = y + h / 2.0;

    // 1. Plain click on the cell selects row 0 and focuses the table.
    rt.pointer_move(x + 4.0, cy);
    rt.pointer_down(x + 4.0, cy);
    rt.pointer_up(x + 4.0, cy);
    frames(&mut rt, 2);
    assert_eq!(rt.state.table.cursor(), Some("r0"), "plain click selects row");
    assert_eq!(rt.state.selects, 1);

    // 2. Drag across part of one cell ("val-0-c1"): selects a substring, does NOT re-fire row click.
    let selects_before = rt.state.selects;
    rt.pointer_move(x + 1.0, cy);
    rt.pointer_down(x + 1.0, cy);
    rt.pointer_move(x + w * 0.6, cy);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(x + w * 0.6, cy);
    frames(&mut rt, 2);
    assert_eq!(rt.state.selects, selects_before, "drag selection must not fire row press");

    rt.key(KeyEvent { key: Key::Command('c'), mods: Mods { cmd: true, ..Mods::default() } });
    rt.frame(1.0 / 60.0);
    let copied = clipboard.text().expect("Cmd/Ctrl+C copies dragged cell text");
    assert!(!copied.is_empty() && "val-0-c1".starts_with(copied.as_str()) && copied.len() < "val-0-c1".len(),
        "expected substring of val-0-c1, got {:?}", copied.as_str());

    // 3. Drag across c1 into c2: copies tab-separated plain text and HTML table cells.
    rt.pointer_move(x + 1.0, cy);
    rt.pointer_down(x + 1.0, cy);
    rt.pointer_move(c2_text.rect[0] + c2_text.rect[2] - 1.0, cy);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(c2_text.rect[0] + c2_text.rect[2] - 1.0, cy);
    frames(&mut rt, 2);

    rt.key(KeyEvent { key: Key::Command('c'), mods: Mods { cmd: true, ..Mods::default() } });
    rt.frame(1.0 / 60.0);
    let clip = clipboard.content().expect("Cmd/Ctrl+C copies multi-cell selection");
    assert!(clip.text().contains('\t'), "cells in a row join with tab: {:?}", clip.text());
    let html = clip.html().expect("HTML clipboard populated");
    assert!(html.contains("<table>") && html.contains("<td>"), "HTML uses table/td for gridcell: {html:?}");
}

#[test]
fn table_column_label_sets_accessible_name_in_tree_and_accesskit() {
    let app = App::wide(3, 3);
    let mut rt = Runtime::new(app, view, (W, H), Env::new(true, 1.0));
    frames(&mut rt, 4);

    // Visible title is "#", accessible name is "Row".
    let c0_hdr = header_by_id(&rt, "c0").expect("c0 columnheader");
    assert_eq!(c0_hdr.label.as_deref(), Some("Row"));
    let title_el = find_all(&rt, |e| e.key.as_deref() == Some("title") && e.text.as_deref() == Some("#"));
    assert_eq!(title_el.len(), 1, "visible header title remains '#'");

    // Resize handle also uses "Row".
    let resize = find_all(&rt, |e| e.role == "separator" && e.label.as_deref() == Some("Resize Row"));
    assert_eq!(resize.len(), 1, "resize handle uses column accessible label");

    // AccessKit / accessibility_json reports "Row" for c0 and "Col 1" for unlabelled c1,
    // and "Resize Row" on the splitter resize handle.
    let a11y = rt.accessibility_json();
    let c0_a11y = find_a11y(&a11y, "column-header", "c0").expect("c0 in a11y tree");
    assert_eq!(c0_a11y["name"], "Row");
    let c0_resize = find_a11y(c0_a11y, "splitter", "resize").expect("c0 resize handle in a11y tree");
    assert_eq!(c0_resize["name"], "Resize Row");
    let c1_a11y = find_a11y(&a11y, "column-header", "c1").expect("c1 in a11y tree");
    assert_eq!(c1_a11y["name"], "Col 1");
}
