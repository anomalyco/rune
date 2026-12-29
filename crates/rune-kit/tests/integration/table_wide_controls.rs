//! Table: `Table::scroll_bar` / `Table::scroll_bar_styled`, `Table::scroll_fade`, sideways
//! Left/Right keys on `scroll_wide` tables (LTR & RTL), `Table::selectable_cells`, and
//! `TableColumn::label`.

use std::borrow::Cow;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use rune::render::{Instance, KIND_LAYER, KIND_LAYER_END, KIND_RECT, Kind, NO_CLIP, unpack_fade};
use rune::runtime::ElementInfo;
use rune::{Cx, Direction, El, Env, Key, KeyEvent, Mods, Runtime, ScrollBars, ScrollFade, col};
use rune_kit::{Cell, Kit, ScrollBarStyle, Table, TableColumn, TableState};
use rune::rune_json::Value;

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
    frozen_trailing_columns: usize,
    selectable_cells: bool,
    bar: BarCfg,
    scroll_fade: Option<ScrollFade>,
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
            frozen_trailing_columns: 0,
            selectable_cells: false,
            bar: BarCfg::Default,
            scroll_fade: None,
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
    .frozen_trailing_columns(s.frozen_trailing_columns)
    .selectable_cells(s.selectable_cells)
    .on_select(|s: &mut App, _, _| s.selects += 1);
    t = match s.bar {
        BarCfg::Default => t,
        BarCfg::Off => t.scroll_bar(false),
        BarCfg::Kit => t.scroll_bar(true),
        BarCfg::Styled(style) => t.scroll_bar_styled(style),
    };
    if let Some(fade) = s.scroll_fade {
        t = t.scroll_fade(fade);
    }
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

fn rect_close(a: [f32; 4], b: [f32; 4]) -> bool {
    // Compare left, top, right, and bottom edges individually at 1x (at most 1 snapped pixel per
    // edge for per-edge / parent-centered snapping) so origin and size rounding cannot stack.
    let edges = |r: [f32; 4]| [r[0], r[1], r[0] + r[2], r[1] + r[3]];
    edges(a).into_iter().zip(edges(b)).all(|(ae, be)| (ae - be).abs() <= 1.0)
}

fn effective_clip_fade(instances: &[Instance], target_idx: usize) -> ([f32; 4], [f32; 4]) {
    let mut stack: Vec<usize> = Vec::new();
    for (idx, inst) in instances[..target_idx].iter().enumerate() {
        if inst.params[1] == KIND_LAYER {
            stack.push(idx);
        } else if inst.params[1] == KIND_LAYER_END {
            stack.pop();
        }
    }
    let mut clip = NO_CLIP;
    let mut fade = [0.0f32; 4];
    for idx in stack.into_iter().chain(std::iter::once(target_idx)) {
        let inst = &instances[idx];
        clip[0] = clip[0].max(inst.clip[0]);
        clip[1] = clip[1].max(inst.clip[1]);
        clip[2] = clip[2].min(inst.clip[2]);
        clip[3] = clip[3].min(inst.clip[3]);
        for (dst, src) in fade.iter_mut().zip(unpack_fade(inst.fade).0) {
            if src != 0.0 {
                *dst = src;
            }
        }
    }
    (clip, fade)
}

fn resolved_fade<S>(rt: &Runtime<S>, inst: &Instance) -> [f32; 4] {
    let mut w = unpack_fade(inst.fade).0;
    let nodes = rt.spatial_nodes();
    let mut sid = usize::from(inst.spatial_id());
    for _ in 0..4 {
        let Some(sn) = (sid != 0).then(|| nodes.get(sid)).flatten() else { break };
        let sw = unpack_fade(sn.fade).0;
        for e in 0..4 {
            if sw[e].abs() > w[e].abs() {
                w[e] = sw[e];
            }
        }
        sid = ((sn.meta >> 8) & 0xFF) as usize;
    }
    w
}

fn glyphs_in<S>(rt: &Runtime<S>, bounds: [f32; 4]) -> Vec<&Instance> {
    let nodes = rt.spatial_nodes();
    rt.instances()
        .iter()
        .filter(|i| {
            if i.kind() != Some(Kind::Glyph) {
                return false;
            }
            let (off, clip) = match (i.spatial_id() != 0).then(|| nodes.get(usize::from(i.spatial_id()))).flatten() {
                Some(n) => (
                    n.offset,
                    [
                        (i.clip[0] + n.offset[0]).max(n.clip[0]),
                        (i.clip[1] + n.offset[1]).max(n.clip[1]),
                        (i.clip[2] + n.offset[0]).min(n.clip[2]),
                        (i.clip[3] + n.offset[1]).min(n.clip[3]),
                    ],
                ),
                None => ([0.0; 2], i.clip),
            };
            let (x0, y0) = (i.rect[0] + off[0], i.rect[1] + off[1]);
            let (x1, y1) = (x0 + i.rect[2], y0 + i.rect[3]);
            if !(x1 > clip[0] && x0 < clip[2] && y1 > clip[1] && y0 < clip[3]) {
                return false;
            }
            let (cx, cy) = (x0 + i.rect[2] * 0.5, y0 + i.rect[3] * 0.5);
            cx >= bounds[0] && cx <= bounds[0] + bounds[2] && cy >= bounds[1] && cy <= bounds[1] + bounds[3]
        })
        .collect()
}

fn below_y(rect: [f32; 4], min_y: f32) -> [f32; 4] {
    let y0 = rect[1].max(min_y);
    let y1 = (rect[1] + rect[3]).max(y0);
    [rect[0], y0, rect[2], y1 - y0]
}

fn thumb_fade<S>(rt: &Runtime<S>, track: &str) -> [f32; 4] {
    let r = find_thumb(rt, track).rect;
    let nodes = rt.spatial_nodes();
    let inst = rt
        .instances()
        .iter()
        .find(|i| {
            let off = nodes.get(usize::from(i.spatial_id())).map_or([0.0; 2], |n| n.offset);
            let ir = [i.rect[0] + off[0], i.rect[1] + off[1], i.rect[2], i.rect[3]];
            i.kind() == Some(Kind::Rect) && rect_close(ir, r) && i.fill[3] > 0.0
        })
        .unwrap_or_else(|| panic!("missing rendered thumb instance for {track}: {r:?}"));
    resolved_fade(rt, inst)
}

#[test]
fn table_scroll_fade_default_zero_and_narrow_vertical() {
    // 1. Default (`None`) and zero-width `ScrollFade::strength(0.0)` leave every instance unfaded.
    for fade in [None, Some(ScrollFade::strength(0.0))] {
        for scroll_wide in [false, true] {
            let mut app = App::wide(if scroll_wide { 10 } else { 3 }, 40);
            app.scroll_wide = scroll_wide;
            app.scroll_fade = fade;
            let mut rt = Runtime::new(app, view, (W, H), Env::new(true, 1.0));
            frames(&mut rt, 4);
            rt.update(|_, tx| tx.scroll_to_instant("grid/viewport", 120.0, 120.0));
            frames(&mut rt, 2);
            assert!(
                rt.instances().iter().all(|i| resolved_fade(&rt, i) == [0.0; 4]),
                "default/zero scroll_fade must emit zero fade widths (wide={scroll_wide}, fade={fade:?})",
            );
        }
    }

    // 2. Narrow vertical table (`scroll_wide(false)`) with `ScrollFade::strength(24.0)` + `scroll_bar(true)`:
    //    at y = 0 only bottom fades; at y = 120 both top and bottom fade; header and scrollbar thumb stay [0.0; 4].
    let mut app = App::wide(3, 40);
    app.scroll_wide = false;
    app.bar = BarCfg::Kit;
    app.scroll_fade = Some(ScrollFade::strength(24.0));
    let mut rt = Runtime::new(app, view, (W, H), Env::new(true, 1.0));
    rt.set_system_scroll_bars(ScrollBars::Always);
    frames(&mut rt, 4);

    let r2_c1 = find_suffix(&rt, "/r2/c1").expect("r2/c1 at y=0").rect;
    let at_top = glyphs_in(&rt, r2_c1);
    assert!(!at_top.is_empty(), "visible body cell emits glyphs at y=0");
    for g in &at_top {
        let fade = resolved_fade(&rt, g);
        let [l, t, r, b] = fade;
        assert_eq!((l, t, r), (0.0, 0.0, 0.0), "at y=0 only bottom edge fades: {fade:?}");
        assert!(b > 0.0, "at y=0 bottom edge fades: {b}");
    }

    rt.update(|_, tx| tx.scroll_to_instant("grid/viewport-scroll-area/viewport", 0.0, 120.0));
    frames(&mut rt, 3);

    let r5_c1 = find_suffix(&rt, "/r5/c1").expect("r5/c1 at y=120").rect;
    let scrolled = glyphs_in(&rt, r5_c1);
    assert!(!scrolled.is_empty(), "visible body cell emits glyphs at y=120");
    for g in &scrolled {
        let fade = resolved_fade(&rt, g);
        let [l, t, r, b] = fade;
        assert_eq!((l, r), (0.0, 0.0), "narrow table keeps horizontal fades at zero: {fade:?}");
        assert!(t > 0.0 && b > 0.0, "at y=120 both top and bottom fade: {fade:?}");
    }

    let c1_hdr = header_by_id(&rt, "c1").expect("c1 header").rect;
    let hdr_glyphs = glyphs_in(&rt, c1_hdr);
    assert!(!hdr_glyphs.is_empty(), "header emits glyphs");
    for g in &hdr_glyphs {
        assert_eq!(resolved_fade(&rt, g), [0.0; 4], "narrow table header stays unfaded");
    }
    assert_eq!(thumb_fade(&rt, "scroll-bar"), [0.0; 4], "vertical scroll-bar thumb stays unfaded");
}

#[test]
fn table_scroll_fade_wide_below_sticky_and_end_only() {
    // 3. `scroll_wide(true)` + `frozen_columns(1)` + `ScrollFade::strength(24.0)` (without `.below_sticky()`)
    //    + `scroll_bar(true)` at (120, 120): rows clip at 30.0 with top & horizontal fades > 0, sticky header
    //    top fade is 0.0, frozen `c0` left fade is 0.0, and both scrollbar thumbs stay [0.0; 4].
    let mut wide = App::wide(10, 40);
    wide.scroll_wide = true;
    wide.frozen_columns = 1;
    wide.bar = BarCfg::Kit;
    wide.scroll_fade = Some(ScrollFade::strength(24.0));
    let mut rt = Runtime::new(wide, view, (W, H), Env::new(true, 1.0));
    rt.set_system_scroll_bars(ScrollBars::Always);
    frames(&mut rt, 4);
    rt.update(|_, tx| tx.scroll_to_instant("grid/viewport-scroll-area/viewport", 120.0, 120.0));
    frames(&mut rt, 3);

    // Row 4 (`y = 22..50`) straddles the 30 pt sticky header and clips cleanly at 30.0 with all 4 edges faded.
    let r4_c2 = find_suffix(&rt, "/r4/c2").expect("r4/c2").rect;
    let r4_glyphs = glyphs_in(&rt, below_y(r4_c2, 30.0));
    assert!(!r4_glyphs.is_empty(), "r4/c2 emits visible glyphs below sticky header");
    for g in &r4_glyphs {
        assert!((g.clip[1] - 30.0).abs() < 0.5, "row clips at sticky header bottom 30.0: {:?}", g.clip);
        let [l, t, r, b] = unpack_fade(g.fade).0;
        assert!(l > 0.0 && t > 0.0 && r > 0.0 && b > 0.0, "wide scrolled row fades all 4 edges: {:?}", unpack_fade(g.fade).0);
    }

    // Sticky header top fade stays 0.0; frozen `c0` header & body fills stay exempt from left fade.
    let c2_hdr = header_by_id(&rt, "c2").expect("c2 header").rect;
    let c2_hdr_glyphs = glyphs_in(&rt, c2_hdr);
    assert!(!c2_hdr_glyphs.is_empty(), "sticky header c2 emits glyphs");
    for g in &c2_hdr_glyphs {
        assert_eq!(unpack_fade(g.fade).0[1], 0.0, "sticky header top fade stays 0.0: {:?}", unpack_fade(g.fade).0);
    }

    let c0_hdr = header_by_id(&rt, "c0").expect("frozen c0 header").rect;
    let c0_hdr_idx = rt
        .instances()
        .iter()
        .position(|i| i.params[1] == KIND_RECT && rect_close(i.rect, c0_hdr) && i.fill[3] >= 0.99)
        .expect("frozen c0 header fill");
    let (_, c0_hdr_fade) = effective_clip_fade(rt.instances(), c0_hdr_idx);
    assert_eq!((c0_hdr_fade[0], c0_hdr_fade[1]), (0.0, 0.0), "frozen c0 header exempt from left & top fade: {c0_hdr_fade:?}");

    let r5_c0 = find_suffix(&rt, "/r5/c0").expect("frozen r5/c0").rect;
    let c0_row_idx = rt
        .instances()
        .iter()
        .position(|i| i.params[1] == KIND_RECT && rect_close(i.rect, r5_c0) && i.fill[3] >= 0.99)
        .expect("frozen r5/c0 fill");
    let (c0_row_clip, c0_row_fade) = effective_clip_fade(rt.instances(), c0_row_idx);
    assert!((c0_row_clip[1] - 30.0).abs() < 0.5, "frozen body cell clips at sticky header bottom 30.0: {c0_row_clip:?}");
    assert_eq!(c0_row_fade[0], 0.0, "frozen c0 body cell left fade stays 0.0: {c0_row_fade:?}");
    assert!(c0_row_fade[1] > 0.0, "frozen c0 body cell still fades under sticky header: {c0_row_fade:?}");

    assert_eq!(thumb_fade(&rt, "scroll-bar"), [0.0; 4], "vertical thumb stays unfaded");
    assert_eq!(thumb_fade(&rt, "scroll-bar-x"), [0.0; 4], "horizontal thumb stays unfaded");

    // 4. `scroll_wide(true)` + `ScrollFade::strength(24.0).end_only()` at (120, 120):
    //    top and left fade stay 0.0 (no unwanted `below_sticky` top fade), bottom and right > 0.
    let mut end_only = App::wide(10, 40);
    end_only.scroll_wide = true;
    end_only.scroll_fade = Some(ScrollFade::strength(24.0).end_only());
    let mut ert = Runtime::new(end_only, view, (W, H), Env::new(true, 1.0));
    frames(&mut ert, 4);
    ert.update(|_, tx| tx.scroll_to_instant("grid/viewport", 120.0, 120.0));
    frames(&mut ert, 3);
    let (sx, sy) = ert.scroll_offset_f64("grid/viewport").expect("grid/viewport scroll offset");
    assert!(
        (sx - 120.0).abs() < 0.5 && (sy - 120.0).abs() < 0.5,
        "end_only viewport scrolled to (120, 120): ({sx}, {sy})",
    );

    assert!(
        ert.instances().iter().all(|i| {
            let [l, t, _, _] = unpack_fade(i.fade).0;
            l == 0.0 && t == 0.0
        }),
        "end_only() never introduces a top or left fade",
    );
    let r5_c2 = find_suffix(&ert, "/r5/c2").expect("r5/c2 under end_only").rect;
    let end_glyphs = glyphs_in(&ert, r5_c2);
    assert!(!end_glyphs.is_empty(), "r5/c2 emits glyphs under end_only");
    for g in &end_glyphs {
        let [l, t, r, b] = unpack_fade(g.fade).0;
        assert_eq!((l, t), (0.0, 0.0), "end_only keeps left & top at 0.0: {:?}", unpack_fade(g.fade).0);
        assert!(r > 0.0 && b > 0.0, "end_only fades right & bottom edges: {:?}", unpack_fade(g.fade).0);
    }
}

fn right_of_x(rect: [f32; 4], min_x: f32) -> [f32; 4] {
    let x0 = rect[0].max(min_x);
    let x1 = (rect[0] + rect[2]).max(x0);
    [x0, rect[1], x1 - x0, rect[3]]
}

fn left_of_x(rect: [f32; 4], max_x: f32) -> [f32; 4] {
    let x1 = (rect[0] + rect[2]).min(max_x);
    let x0 = rect[0].min(x1);
    [x0, rect[1], x1 - x0, rect[3]]
}

#[test]
fn table_scroll_fade_wide_frozen_leading_and_trailing_bands() {
    let mut wide = App::wide(10, 40);
    wide.scroll_wide = true;
    wide.frozen_columns = 1;
    wide.frozen_trailing_columns = 1;
    wide.bar = BarCfg::Kit;
    wide.scroll_fade = Some(ScrollFade::strength(24.0));
    let mut rt = Runtime::new(wide, view, (W, H), Env::new(true, 1.0));
    rt.set_system_scroll_bars(ScrollBars::Always);
    frames(&mut rt, 4);

    // Scroll to x = 132 so `c2` (108..228) straddles leading frozen `c0`'s right edge (120).
    rt.update(|_, tx| tx.scroll_to_instant("grid/viewport-scroll-area/viewport", 132.0, 120.0));
    frames(&mut rt, 3);

    let c0_hdr = header_by_id(&rt, "c0").expect("frozen c0 header").rect;
    let c9_hdr = header_by_id(&rt, "c9").expect("frozen c9 header").rect;
    let c0_right = c0_hdr[0] + c0_hdr[2];
    let c9_left = c9_hdr[0];
    let c9_right = c9_hdr[0] + c9_hdr[2];

    let r5_c2 = find_suffix(&rt, "/r5/c2").expect("straddling r5/c2").rect;
    assert!(r5_c2[0] < c0_right - 1.0, "r5/c2 must straddle c0 right edge {c0_right}: {r5_c2:?}");
    let r5_c2_glyphs = glyphs_in(&rt, right_of_x(r5_c2, c0_right));
    assert!(!r5_c2_glyphs.is_empty(), "r5/c2 emits glyphs inside leading frozen edge");
    for g in &r5_c2_glyphs {
        assert!((g.clip[0] - c0_right).abs() < 0.5, "r5/c2 clip[0] matches c0 right {c0_right}: {:?}", g.clip);
        let [l, t, r, b] = unpack_fade(g.fade).0;
        assert!(l > 0.0 && t > 0.0 && r > 0.0 && b > 0.0, "r5/c2 fades all 4 edges: {:?}", unpack_fade(g.fade).0);
    }

    let c2_hdr = header_by_id(&rt, "c2").expect("straddling c2 header").rect;
    let c2_hdr_glyphs = glyphs_in(&rt, right_of_x(c2_hdr, c0_right));
    assert!(!c2_hdr_glyphs.is_empty(), "c2 header emits glyphs inside leading frozen edge");
    for g in &c2_hdr_glyphs {
        assert!((g.clip[0] - c0_right).abs() < 0.5, "c2 header clip[0] matches c0 right {c0_right}: {:?}", g.clip);
        let [l, t, r, _] = unpack_fade(g.fade).0;
        assert!(l > 0.0 && r > 0.0, "c2 header fades both sides beside frozen groups: {:?}", unpack_fade(g.fade).0);
        assert_eq!(t, 0.0, "c2 header top fade stays 0.0: {:?}", unpack_fade(g.fade).0);
    }

    // Frozen leading `c0` and trailing `c9` header & body cells keep outer clips and stay unfaded horizontally.
    for (label, rect, is_body) in [
        ("c0 header", c0_hdr, false),
        ("c9 header", c9_hdr, false),
        ("r5/c0 body", find_suffix(&rt, "/r5/c0").expect("frozen r5/c0").rect, true),
        ("r5/c9 body", find_suffix(&rt, "/r5/c9").expect("frozen r5/c9").rect, true),
    ] {
        let idx = rt
            .instances()
            .iter()
            .position(|i| i.params[1] == KIND_RECT && rect_close(i.rect, rect) && i.fill[3] >= 0.99)
            .unwrap_or_else(|| panic!("missing opaque fill for {label}: {rect:?}"));
        let (clip, fade) = effective_clip_fade(rt.instances(), idx);
        assert!((clip[0] - c0_hdr[0]).abs() < 0.5, "{label} keeps viewport left clip: {clip:?}");
        assert!((clip[2] - c9_right).abs() < 0.5, "{label} keeps viewport right clip: {clip:?}");
        let [l, t, r, _] = fade;
        assert_eq!((l, r), (0.0, 0.0), "{label} stays unfaded horizontally: {fade:?}");
        if is_body {
            assert!(t > 0.0, "{label} still fades under sticky header: {fade:?}");
        } else {
            assert_eq!(t, 0.0, "{label} header stays unfaded vertically: {fade:?}");
        }
    }

    assert_eq!(thumb_fade(&rt, "scroll-bar"), [0.0; 4], "vertical thumb stays unfaded");
    assert_eq!(thumb_fade(&rt, "scroll-bar-x"), [0.0; 4], "horizontal thumb stays unfaded");

    // Scroll to x = 200 so `c4` (280..400) straddles trailing frozen `c9`'s left edge (360).
    rt.update(|_, tx| tx.scroll_to_instant("grid/viewport-scroll-area/viewport", 200.0, 120.0));
    frames(&mut rt, 3);

    let r5_c4 = find_suffix(&rt, "/r5/c4").expect("straddling r5/c4").rect;
    assert!(r5_c4[0] + r5_c4[2] > c9_left + 1.0, "r5/c4 must straddle c9 left edge {c9_left}: {r5_c4:?}");
    let r5_c4_glyphs = glyphs_in(&rt, left_of_x(r5_c4, c9_left));
    assert!(!r5_c4_glyphs.is_empty(), "r5/c4 emits glyphs inside trailing frozen edge");
    for g in &r5_c4_glyphs {
        assert!((g.clip[2] - c9_left).abs() < 0.5, "r5/c4 clip[2] matches c9 left {c9_left}: {:?}", g.clip);
        let [l, t, r, b] = unpack_fade(g.fade).0;
        assert!(l > 0.0 && t > 0.0 && r > 0.0 && b > 0.0, "r5/c4 fades all 4 edges: {:?}", unpack_fade(g.fade).0);
    }

    let c4_hdr = header_by_id(&rt, "c4").expect("straddling c4 header").rect;
    let c4_hdr_glyphs = glyphs_in(&rt, left_of_x(c4_hdr, c9_left));
    assert!(!c4_hdr_glyphs.is_empty(), "c4 header emits glyphs inside trailing frozen edge");
    for g in &c4_hdr_glyphs {
        assert!((g.clip[2] - c9_left).abs() < 0.5, "c4 header clip[2] matches c9 left {c9_left}: {:?}", g.clip);
        let [l, t, r, _] = unpack_fade(g.fade).0;
        assert!(l > 0.0 && r > 0.0, "c4 header fades both sides beside frozen groups: {:?}", unpack_fade(g.fade).0);
        assert_eq!(t, 0.0, "c4 header top fade stays 0.0: {:?}", unpack_fade(g.fade).0);
    }
}

#[test]
fn table_scroll_fade_fades_row_own_paint_beside_frozen_columns() {
    struct RowApp {
        table: TableState,
        trail: usize,
        custom_fill: bool,
    }
    fn row_view(s: &RowApp, _: &mut Cx<RowApp>) -> El {
        let k = Kit::neutral(false);
        let mut t = Table::new(
            |s: &RowApp| &s.table,
            |s: &mut RowApp| &mut s.table,
            |_: &RowApp| 20,
            |_: &RowApp, i| Cow::Owned(format!("r{i}")),
        )
        .scroll_wide(true)
        .frozen_columns(1)
        .frozen_trailing_columns(s.trail)
        .scroll_bar(true)
        .scroll_fade(ScrollFade::strength(24.0))
        .on_select(|_: &mut RowApp, _, _| {})
        .row(|s: &RowApp, _i, r| {
            if s.custom_fill {
                r.fill(rune::Color::srgb_u8(204, 217, 230))
            } else {
                r
            }
        });
        for c in 0..10 {
            t = t.column(TableColumn::new(format!("c{c}"), format!("Col {c}")).width(120.0));
        }
        col()
            .size(480.0, 300.0)
            .child(t.cell(|_: &RowApp, i, c| Cell::text(format!("{c}-{i}"))).build(s, &k).h(300.0))
    }

    for (trail, custom_fill) in [(1usize, true), (0, true), (1, false)] {
        let mut state = TableState::new().key("grid");
        state.select("r0");
        let mut rt = Runtime::new(
            RowApp { table: state, trail, custom_fill },
            row_view,
            (480.0, 300.0),
            Env::new(true, 1.0),
        );
        rt.set_system_scroll_bars(ScrollBars::Always);
        frames(&mut rt, 4);
        rt.update(|_, tx| tx.scroll_to_instant("grid/viewport-scroll-area/viewport", 132.0, 0.0));
        frames(&mut rt, 3);

        let c0_hdr = header_by_id(&rt, "c0").expect("c0 header").rect;
        let c0_right = c0_hdr[0] + c0_hdr[2];
        let c9_left = (trail > 0).then(|| header_by_id(&rt, "c9").expect("c9 header").rect[0]);
        let row_rects: Vec<&Instance> = rt
            .instances()
            .iter()
            .filter(|i| i.params[1] == KIND_RECT && i.rect[2] > 600.0 && i.rect[1] > c0_hdr[1] + c0_hdr[3] - 1.0 && i.fill[3] > 0.005)
            .collect();
        assert!(!row_rects.is_empty(), "trail={trail} custom={custom_fill}: expected wide row rects");
        for inst in row_rects {
            let (fw, fo) = unpack_fade(inst.fade);
            assert!(
                (inst.clip[0] - c0_right).abs() < 0.5 && fw[0] > 0.0 && fo[0] <= 0.02,
                "trail={trail} custom={custom_fill}: leading row paint {:?} clip {:?} fade {fw:?} off {fo:?}",
                inst.rect, inst.clip,
            );
            if let Some(right_edge) = c9_left {
                assert!(
                    (inst.clip[2] - right_edge).abs() < 0.5 && fw[2] > 0.0 && fo[2] <= 0.02,
                    "trail={trail} custom={custom_fill}: trailing row paint {:?} clip {:?} fade {fw:?} off {fo:?}",
                    inst.rect, inst.clip,
                );
            }
        }
    }
}
