use std::borrow::Cow;
use std::cell::Cell;

use crate::{Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, col, el, row, text};

fn scroll_x_of<S: 'static>(rt: &Runtime<S>, key: &str) -> (f64, f64) {
    let n = rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some(key)).expect("scroll node");
    let st = rt.core().semantic_view().scroll_state(n.id).expect("scroll state");
    (st.x.offset, st.x.max)
}

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    for _ in 0..32 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
}

/// Exact issue #1384 repro: `.virtualize(..)` on a horizontal `row()` inside `scroll_x()`
/// mounts only the visible horizontal slice and lays items out along X with zero diagonal
/// stacking (`y == 0.0` for every mounted tile).
#[test]
fn virtualize_in_scroll_x_lays_out_horizontally_without_diagonal_stacking() {
    const TILES: usize = 20_000;
    fn view(_: &(), _: &mut Cx<()>) -> El {
        row()
            .key("scroll")
            .size(800.0, 600.0)
            .scroll_x()
            .child(
                row()
                    .key("cols")
                    .h_full()
                    .growth(GrowthSpec::default())
                    .virtualize(96.0)
                    .children((0..TILES).map(|i| el().key(format!("t{i}")).size(96.0, 96.0))),
            )
    }

    let mut rt = Runtime::new((), view, (800.0, 600.0), Env::new(true, 1.0));
    settle(&mut rt);

    let mut tiles: Vec<_> = rt
        .elements()
        .into_iter()
        .filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with('t')))
        .collect();
    assert!(tiles.len() < 100, "must mount far fewer than {TILES} tiles, mounted {}", tiles.len());
    assert!(tiles.len() >= 9, "must cover the 800pt viewport, mounted {}", tiles.len());
    tiles.sort_by_key(|e| e.key.as_deref().unwrap()[1..].parse::<usize>().unwrap());

    for e in &tiles {
        let idx: usize = e.key.as_deref().unwrap()[1..].parse().unwrap();
        assert!((e.rect[0] - idx as f32 * 96.0).abs() < 0.05, "t{idx} x={}, expected {}", e.rect[0], idx as f32 * 96.0);
        assert!((e.rect[1] - 0.0).abs() < 0.05, "t{idx} stacked diagonally at y={}", e.rect[1]);
    }

    let (_, max_x) = scroll_x_of(&rt, "scroll");
    let expected_max = TILES as f64 * 96.0 - 800.0;
    assert!((max_x - expected_max).abs() < 1.0, "horizontal scroll max={max_x}, expected {expected_max}");
}

/// `El::virtual_cols` windows horizontally along X with gaps, works without `.growth(..)`,
/// takes `CommitKind::Remount` with zero `view` runs while scrolling sideways, and supports
/// `Tx::scroll_into_view` to unmounted columns.
#[test]
fn virtual_cols_remounts_horizontally_and_reveals_unmounted_items() {
    const COLS: usize = 5_000;
    const W: f32 = 100.0;
    const GAP: f32 = 8.0;
    struct App {
        views: Cell<u32>,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        s.views.set(s.views.get() + 1);
        row().key("strip").size(800.0, 120.0).scroll_x().child(
            row()
                .key("cols")
                .h_full()
                .gap(GAP)
                .virtual_overscan(1.0, 0.5)
                .virtual_cols(
                    COLS,
                    W,
                    |_: &App, i| Cow::Owned(format!("c{i}")),
                    |_: &App, i| el().size(W, 80.0).child(text(format!("Col {i}"))),
                ),
        )
    }

    let mut rt = Runtime::new(App { views: Cell::new(0) }, view, (800.0, 120.0), Env::new(true, 1.0));
    settle(&mut rt);

    let initial_cols: Vec<_> = rt
        .elements()
        .into_iter()
        .filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with('c') && k != "cols"))
        .collect();
    assert!(initial_cols.len() < 40, "mounted {} of {COLS} cols", initial_cols.len());
    for e in &initial_cols {
        let i: usize = e.key.as_deref().unwrap()[1..].parse().unwrap();
        let want_x = i as f32 * (W + GAP);
        assert!((e.rect[0] - want_x).abs() < 0.05, "c{i} x={}, expected {want_x}", e.rect[0]);
        assert!((e.rect[1] - 0.0).abs() < 0.05, "c{i} y={}, expected 0", e.rect[1]);
    }

    // Scroll sideways far past the initial window: must use CommitKind::Remount with zero view runs.
    let views0 = rt.state.views.get();
    let rebuilds0 = rt.stats.rebuilds;
    let remounts0 = rt.stats.remounts;
    for _ in 0..25 {
        rt.wheel_xy(400.0, 60.0, -240.0, 0.0);
        rt.frame(1.0 / 60.0);
    }
    for _ in 0..30 {
        rt.frame(1.0 / 60.0);
    }
    let (ox, _) = scroll_x_of(&rt, "strip");
    assert!(ox > 3000.0, "expected horizontal scroll > 3000, got {ox}");
    assert_eq!(rt.state.views.get(), views0, "horizontal virtual_cols scroll must run 0 views");
    assert_eq!(rt.stats.rebuilds, rebuilds0, "horizontal virtual_cols scroll must record 0 rebuilds");
    assert!(rt.stats.remounts > remounts0, "horizontal virtual_cols scroll must record remounts");

    // c0 must be unmounted and items around ox must be mounted at exact shifted X coordinates.
    assert!(rt.find("c0").is_none(), "c0 should be unmounted far to the left");
    let mid_idx = (ox as f32 / (W + GAP)).floor() as usize + 2;
    let mid_key = format!("c{mid_idx}");
    let mid = rt.elements().into_iter().find(|e| e.key.as_deref() == Some(mid_key.as_str())).expect("mid col mounted");
    let want_drawn_x = mid_idx as f32 * (W + GAP) - ox as f32;
    assert!((mid.rect[0] - want_drawn_x).abs() < 1.0, "{mid_key} drawn x={}, expected {want_drawn_x}", mid.rect[0]);
    assert!((mid.rect[1] - 0.0).abs() < 0.05, "{mid_key} y={}, expected 0", mid.rect[1]);

    // Tx::scroll_into_view reaches an unmounted far column.
    rt.update(|_, tx| tx.scroll_into_view("c2000"));
    for _ in 0..10 {
        rt.frame(1.0 / 60.0);
    }
    let c2000 = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("c2000")).expect("c2000 mounted via reveal");
    assert!(c2000.visible[2] > 0.0 && c2000.visible[3] > 0.0, "c2000 must be visible after scroll_into_view: {:?}", c2000.visible);
}

/// `El::virtual_grid` mounts only the visible rows of a 20,000-tile wrapped grid, lays every
/// tile at exact `(x, y)` grid coordinates, remounts on scroll with zero `view` runs, reflows
/// column count automatically on resize without re-keying tiles, and supports `scroll_into_view`.
#[test]
fn virtual_grid_mounts_visible_rows_remounts_and_reflows_on_resize() {
    const TILES: usize = 20_000;
    const CELL: f32 = 96.0;
    const GAP: f32 = 8.0;
    struct App {
        views: Cell<u32>,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        s.views.set(s.views.get() + 1);
        col()
            .key("scroll")
            .w_full()
            .h_full()
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                col()
                    .key("grid")
                    .w_full()
                    .gap(GAP)
                    .virtual_overscan(1.0, 0.5)
                    .virtual_grid(
                        TILES,
                        (CELL, CELL),
                        |_: &App, i| Cow::Owned(format!("t{i}")),
                        |_: &App, i| el().size(CELL, CELL).child(text(format!("{i}"))),
                    ),
            )
    }

    // 800pt wide with 96pt cells and 8pt gap -> floor((800 + 8) / (96 + 8)) = 7 columns.
    let mut rt = Runtime::new(App { views: Cell::new(0) }, view, (800.0, 600.0), Env::new(true, 1.0));
    settle(&mut rt);

    let tiles: Vec<_> = rt
        .elements()
        .into_iter()
        .filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with('t')))
        .collect();
    assert!(tiles.len() < 200, "must mount only visible + overscan rows, got {} of {TILES}", tiles.len());
    assert!(tiles.len() >= 42, "must cover 600pt viewport (~6 rows * 7 cols), got {}", tiles.len());
    for e in &tiles {
        let i: usize = e.key.as_deref().unwrap()[1..].parse().unwrap();
        let (c, r) = (i % 7, i / 7);
        let want_x = c as f32 * (CELL + GAP);
        let want_y = r as f32 * (CELL + GAP);
        assert!((e.rect[0] - want_x).abs() < 0.05, "t{i} x={}, expected {want_x}", e.rect[0]);
        assert!((e.rect[1] - want_y).abs() < 0.05, "t{i} y={}, expected {want_y}", e.rect[1]);
    }

    // Scroll down far past the initial window -> CommitKind::Remount, zero view runs.
    let views0 = rt.state.views.get();
    let rebuilds0 = rt.stats.rebuilds;
    let remounts0 = rt.stats.remounts;
    for _ in 0..25 {
        rt.wheel(400.0, 300.0, -240.0);
        rt.frame(1.0 / 60.0);
    }
    for _ in 0..30 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.views.get(), views0, "scrolling virtual_grid must run 0 views");
    assert_eq!(rt.stats.rebuilds, rebuilds0, "scrolling virtual_grid must record 0 rebuilds");
    assert!(rt.stats.remounts > remounts0, "scrolling virtual_grid must record remounts");
    assert!(rt.find("t0").is_none(), "t0 must be unmounted after scrolling down");

    // Resize window to 420pt wide -> floor((420 + 8) / 104) = 4 columns; tiles reflow without re-keying.
    rt.set_viewport((420.0, 600.0), 1.0);
    for _ in 0..16 {
        rt.frame(1.0 / 60.0);
    }
    let scroll_node = rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some("scroll")).unwrap();
    let scroll_y = rt.core().semantic_view().scroll_state(scroll_node.id).unwrap().offset as f32;
    let reflowed: Vec<_> = rt
        .elements()
        .into_iter()
        .filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with('t')))
        .collect();
    assert!(!reflowed.is_empty() && reflowed.len() < 150);
    for e in &reflowed {
        let i: usize = e.key.as_deref().unwrap()[1..].parse().unwrap();
        let (c, r) = (i % 4, i / 4);
        let want_x = c as f32 * (CELL + GAP);
        let want_y = r as f32 * (CELL + GAP) - scroll_y;
        assert!((e.rect[0] - want_x).abs() < 0.5, "reflowed t{i} x={}, expected {want_x}", e.rect[0]);
        assert!((e.rect[1] - want_y).abs() < 0.5, "reflowed t{i} y={}, expected {want_y}", e.rect[1]);
    }

    // Tx::scroll_into_view mounts and reveals a far-offscreen grid tile.
    rt.update(|_, tx| tx.scroll_into_view("t10000"));
    for _ in 0..10 {
        rt.frame(1.0 / 60.0);
    }
    let t10k = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("t10000")).expect("t10000 mounted");
    assert!(t10k.visible[2] > 0.0 && t10k.visible[3] > 0.0, "t10000 must be visible: {:?}", t10k.visible);
}

/// `El::virtual_grid_cols` locks a fixed column count regardless of container width.
#[test]
fn virtual_grid_cols_locks_column_count() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("scroll")
            .size(800.0, 400.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                col()
                    .key("grid")
                    .w_full()
                    .gaps(10.0, 6.0)
                    .virtual_grid(
                        500,
                        (80.0, 50.0),
                        |_: &(), i| Cow::Owned(format!("g{i}")),
                        |_: &(), _| el().size(80.0, 50.0),
                    )
                    .virtual_grid_cols(3),
            )
    }

    let mut rt = Runtime::new((), view, (800.0, 400.0), Env::new(true, 1.0));
    settle(&mut rt);

    for i in 0..12 {
        let k = format!("g{i}");
        let e = rt.elements().into_iter().find(|e| e.key.as_deref() == Some(k.as_str())).expect("tile mounted");
        let (c, r) = (i % 3, i / 3);
        assert!((e.rect[0] - c as f32 * 86.0).abs() < 0.05, "{k} x={}", e.rect[0]);
        assert!((e.rect[1] - r as f32 * 60.0).abs() < 0.05, "{k} y={}", e.rect[1]);
    }
}

/// Wide unwrapped rows inside vertical `El::virtual_rows` + `scroll_xy()` must NOT be cut at
/// the viewport width (covering `.w_full()`, `.grow(1.0)`, multi-child `scroll_xy`, and
/// wrapper columns): the list takes the widest mounted row's natural width and scrolls sideways.
#[test]
fn wide_virtual_rows_in_scroll_xy_are_not_clipped_horizontally() {
    let long_line = "x".repeat(2_000);
    for mode in [0u8, 1, 2, 3] {
        let line = long_line.clone();
        let mut rt = Runtime::new(
            (mode, line),
            |(mode, _line): &(u8, String), _: &mut Cx<(u8, String)>| {
                let make_rows = || {
                    let base = match *mode {
                        0 => col().key("rows").w_full().growth(GrowthSpec::default()),
                        1 => col().key("rows").grow(1.0).growth(GrowthSpec::default()),
                        2 => col().key("rows").w_full().growth(GrowthSpec::default()),
                        _ => col().key("rows").w_full().growth(GrowthSpec::default()),
                    };
                    base.virtual_rows(
                        200,
                        24.0,
                        |_: &(u8, String), i| Cow::Owned(format!("r{i}")),
                        |(_, line): &(u8, String), i| {
                            if i == 0 {
                                row().w_full().h(24.0).child(text(line.clone()).key("wide_txt"))
                            } else {
                                row().w_full().h(24.0).child(text(format!("short {i}")))
                            }
                        },
                    )
                };
                match *mode {
                    0 | 1 => col().key("vp").size(800.0, 600.0).scroll_xy().child(make_rows()),
                    2 => col()
                        .key("vp")
                        .size(800.0, 600.0)
                        .scroll_xy()
                        .children([el().key("hdr").w_full().h(30.0), make_rows()]),
                    _ => col()
                        .key("vp")
                        .size(800.0, 600.0)
                        .scroll_xy()
                        .child(col().key("wrap").w_full().child(make_rows())),
                }
            },
            (800.0, 600.0),
            Env::new(true, 1.0),
        );
        settle(&mut rt);

        let wide_txt = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("wide_txt"))
            .expect("wide text mounted");
        let r0 = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("r0"))
            .expect("r0 mounted");
        assert!(
            wide_txt.rect[2] > 4_000.0,
            "mode {mode}: 2000-char unwrapped text width {} was cut",
            wide_txt.rect[2]
        );
        assert!(
            r0.rect[2] >= wide_txt.rect[2] - 1.0,
            "mode {mode}: row width {} cut shorter than text width {}",
            r0.rect[2],
            wide_txt.rect[2]
        );
        let (_, max_x) = scroll_x_of(&rt, "vp");
        assert!(
            max_x >= wide_txt.rect[2] as f64 - 801.0,
            "mode {mode}: scroll_xy max_x {max_x} did not reach wide row {}",
            wide_txt.rect[2]
        );

        // Verify sideways scrolling actually moves the viewport to the far right edge of r0.
        rt.update(|_, tx| tx.scroll_to_instant("vp", 99_999.0, 0.0));
        rt.frame(1.0 / 60.0);
        let (ox, _) = scroll_x_of(&rt, "vp");
        assert!(
            ox > 4_000.0 && (ox - max_x).abs() < 1.0,
            "mode {mode}: sideways offset {ox} failed to scroll to max_x {max_x}"
        );
    }
}

#[test]
fn max_mounted_born_and_has_quiet_mounts_at_track_birth_and_replaced_view() {
    use crate::el::virtual_list::{RowKey, VirtualList};

    let mut v = VirtualList { viewport: 120.0, ..Default::default() };
    v.set_estimate(24.0);
    v.set_keys_deduping((0..30).map(|i| RowKey::from(format!("r{i:02}"))).collect(), 1, None, false);
    v.range = 0..10;
    assert_eq!(v.max_mounted_born(), Some(1));
    assert!(!v.has_quiet_mounts_at(1), "rows born on commit 1 are not quiet on commit 1");
    // keys_fresh && !held => replaced_view() is true until frame_begins().
    assert!(!v.has_quiet_mounts_at(2), "replaced_view() must disable quiet-mount fast path");

    v.frame_begins();
    assert!(v.has_quiet_mounts_at(2), "steady commit 2 has all mounted rows born < 2");

    // Replacing a key at commit 3 bumps max_mounted_born to 3.
    let mut keys: Vec<RowKey> = (0..30).map(|i| RowKey::from(format!("r{i:02}"))).collect();
    keys[2] = RowKey::from("new02");
    v.set_keys_deduping(keys, 3, Some(0.0), false);
    v.frame_begins();
    v.range = 0..10;
    assert_eq!(v.max_mounted_born(), Some(3));
    assert!(!v.has_quiet_mounts_at(3), "mounted row born at commit 3 is not quiet on commit 3");
    assert!(v.has_quiet_mounts_at(4), "commit 4 is strictly past max_mounted_born");
}

#[test]
fn update_first_visible_anchor_reuses_existing_string_buffer() {
    use crate::el::virtual_list::{RowKey, VirtualList};

    // Short keys stay inline in RowKey with zero heap allocations across updates.
    let mut v = VirtualList { viewport: 120.0, ..Default::default() };
    v.set_estimate(24.0);
    v.set_keys_deduping((0..50).map(|i| RowKey::from(format!("row-{i:02}"))).collect(), 1, None, false);

    let before = crate::tooling::test_alloc::allocs();
    v.update_first_visible_anchor(50.0);
    v.update_first_visible_anchor(50.0);
    v.update_first_visible_anchor(250.0);
    assert_eq!(
        crate::tooling::test_alloc::allocs() - before,
        0,
        "inline RowKey anchor updates must perform zero heap allocations"
    );
    assert_eq!(v.anchor, v.first_visible(250.0, |_| true));

    // Spilled keys (> 22 B) share Rc<str> with self.keys in O(1) with zero heap allocations.
    let mut long_v = VirtualList { viewport: 120.0, ..Default::default() };
    long_v.set_estimate(24.0);
    long_v.set_keys_deduping(
        (0..50)
            .map(|i| RowKey::from(format!("very-long-spilled-virtual-row-key-{i:02}")))
            .collect(),
        1,
        None,
        false,
    );
    let before_long = crate::tooling::test_alloc::allocs();
    long_v.update_first_visible_anchor(50.0);
    let ptr0 = long_v.anchor.as_ref().expect("initial spilled anchor").0.as_ptr();
    long_v.update_first_visible_anchor(50.0);
    let (k1, p1) = long_v.anchor.as_ref().expect("same-offset spilled anchor");
    assert_eq!(k1.as_ptr(), ptr0, "spilled anchor shares Rc<str> pointer");
    assert_eq!(Some((k1.clone(), *p1)), long_v.first_visible(50.0, |_| true));
    long_v.update_first_visible_anchor(250.0);
    assert_eq!(
        crate::tooling::test_alloc::allocs() - before_long,
        0,
        "spilled RowKey anchor updates must clone Rc<str> with zero heap allocations"
    );
    let (k2, p2) = long_v.anchor.as_ref().expect("moved-offset spilled anchor");
    let expected_idx = long_v.index_of(k2.as_str()).unwrap();
    assert_eq!(k2.as_ptr(), long_v.keys[expected_idx].as_ptr());
    assert_eq!(Some((k2.clone(), *p2)), long_v.first_visible(250.0, |_| true));
}
