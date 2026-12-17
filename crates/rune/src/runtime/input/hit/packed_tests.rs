//! Edge-case parity tests for packed 24-byte `HitEntry`, division-free single-slice `SpatialGrid`,
//! lazy `PickGrid`, and zero-allocation `Picked`.

#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
use super::grid::GRID_THRESHOLD;
use crate::{Color, Cx, El, Env, Pick, Runtime, Transition, col, el};

fn brute_top_hit<S>(rt: &Runtime<S>, x: f32, y: f32) -> Option<usize> {
    let core = rt.core();
    if core.modal_blocking_point(x, y).is_some() {
        return None;
    }
    core.hit.hits.iter().rev().find_map(|&(id, r)| {
        if !core.hit_contains(id, r, x, y) {
            return None;
        }
        let i = *core.tree.node_index.get(&id)?;
        (!core.subtree_exiting(i) && core.allowed(i)).then_some(i)
    })
}

fn brute_top_hover<S>(rt: &Runtime<S>, x: f32, y: f32) -> Option<usize> {
    let core = rt.core();
    if core.modal_blocking_point(x, y).is_some() {
        return None;
    }
    core.hit.hits.iter().rev().find_map(|&(id, r)| {
        if !core.hit_contains(id, r, x, y) {
            return None;
        }
        let i = *core.tree.node_index.get(&id)?;
        (!core.subtree_exiting(i) && core.allowed(i) && !core.tree.nodes[i].focus.hover_below)
            .then_some(i)
    })
}

fn brute_pick_top<S>(rt: &Runtime<S>, x: f32, y: f32, transparent: bool) -> Option<usize> {
    let core = rt.core();
    let n = core.tree.nodes.len();
    let order = core.paint.layer_paint_order();
    let count = if order.is_empty() { n } else { order.len() };
    (0..count)
        .rev()
        .map(|k| if order.is_empty() { k } else { order[k] as usize })
        .find(|&i| {
            core.paint.drawn.get(i).is_some()
                && core
                    .paint
                    .inh_scratch
                    .get(i)
                    .is_some_and(|h| transparent || h.opacity > 0.0)
                && !core.subtree_exiting(i)
                && core.node_contains(i, x, y)
        })
}

#[test]
fn packed_hit_entry_and_single_slice_grid_match_edge_cases() {
    struct State {
        modal_open: bool,
        count: usize,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col().size(640.0, 480.0);
        // Grid of small upright interactive cells (populates single-slice SpatialGrid cells).
        for idx in 0..s.count {
            let x = ((idx % 16) as f32) * 36.0 + 4.0;
            let y = ((idx / 16) as f32) * 32.0 + 4.0;
            root = root.child(
                el().key(format!("cell-{idx}"))
                    .absolute(x, y)
                    .size(30.0, 24.0)
                    .on_press(|_: &mut State| {}),
            );
        }
        // Nested clip cutting a child overflowing past the clip box.
        root = root.child(
            el().key("clip-outer")
                .absolute(10.0, 260.0)
                .size(90.0, 60.0)
                .clip_rounded(0.0)
                .child(
                    el().key("clip-inner")
                        .absolute(0.0, 0.0)
                        .size(160.0, 60.0)
                        .on_press(|_: &mut State| {}),
                ),
        );
        // Slanted hit target.
        root = root.child(
            el().key("slanted")
                .absolute(180.0, 260.0)
                .size(100.0, 60.0)
                .slant(0.45)
                .on_press(|_: &mut State| {}),
        );
        // Rotated hit target.
        root = root.child(
            el().key("rotated")
                .absolute(310.0, 260.0)
                .size(90.0, 40.0)
                .rotate(0.6)
                .on_press(|_: &mut State| {}),
        );
        // Inert subtree (must not receive hits).
        root = root.child(
            el().key("inert-box")
                .absolute(430.0, 260.0)
                .size(80.0, 40.0)
                .inert()
                .on_press(|_: &mut State| {}),
        );
        // `hover_passes_below` cover above a primary target.
        root = root.child(
            el().key("under-hover")
                .absolute(10.0, 340.0)
                .size(100.0, 50.0)
                .on_press(|_: &mut State| {}),
        );
        root = root.child(
            el().key("pass-hover")
                .absolute(10.0, 340.0)
                .size(100.0, 50.0)
                .hit()
                .hover_passes_below(),
        );
        // Optional modal blocking background hits while allowing modal hits.
        if s.modal_open {
            root = root.child(
                el().key("modal-dlg")
                    .absolute(200.0, 340.0)
                    .size(120.0, 60.0)
                    .fill(Color::BLACK)
                    .transition(Transition::none())
                    .on_press(|_: &mut State| {})
                    .modal(true, |s: &mut State| s.modal_open = false),
            );
        }
        root
    }

    // Exercise both below-threshold linear packed scan and above-threshold SpatialGrid.
    for (count, modal_open) in [(GRID_THRESHOLD / 2, false), (GRID_THRESHOLD + 32, false), (GRID_THRESHOLD + 32, true)] {
        let mut rt = Runtime::new(
            State { modal_open, count },
            view,
            (640.0, 480.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);

        let probes = [
            // Inside grid cells and cell edges
            (10.0, 10.0),
            (34.0, 28.0),
            (150.0, 70.0),
            // Nested clip: inside clip vs outside clip
            (50.0, 290.0),
            (130.0, 290.0),
            // Slanted: center (in) vs top-left corner (cut off by slant)
            (230.0, 290.0),
            (182.0, 262.0),
            // Rotated: center vs unrotated corner vs rotated arm
            (355.0, 280.0),
            (312.0, 262.0),
            (375.0, 300.0),
            // Inert box
            (460.0, 280.0),
            // hover_passes_below stack
            (50.0, 365.0),
            // Modal area
            (250.0, 370.0),
            // Outside viewport
            (-5.0, 10.0),
            (650.0, 10.0),
        ];

        for (x, y) in probes {
            assert_eq!(
                rt.core().top_hit(x, y),
                brute_top_hit(&rt, x, y),
                "count={count} modal={modal_open} top_hit mismatch at ({x}, {y})"
            );
            assert_eq!(
                rt.core().top_hover_hit(x, y),
                brute_top_hover(&rt, x, y),
                "count={count} modal={modal_open} top_hover_hit mismatch at ({x}, {y})"
            );
        }

        // Fresh paint bakes HitEntry flags directly in register_node_hits with zero fallback rebuilds.
        assert_eq!(rt.core().hit.packed_hits_rebuilds(), 0);
        // Verify hover_passes_below specifically lets hover pass through to under-hover when no modal.
        if !modal_open {
            let hit = rt.core().top_hit(50.0, 365.0).unwrap();
            let hover = rt.core().top_hover_hit(50.0, 365.0).unwrap();
            assert_eq!(rt.core().tree.nodes[hit].key.as_deref(), Some("pass-hover"));
            assert_eq!(rt.core().tree.nodes[hover].key.as_deref(), Some("under-hover"));
        }
    }
}

#[test]
fn pick_grid_matches_brute_force_and_picked_shares_node_rc_without_allocating() {
    #[derive(Clone, Copy)]
    struct Tag(&'static str);

    struct State {
        with_data: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col().size(640.0, 480.0);
        if s.with_data {
            root = root.data(Tag("root-tag"));
        }
        for idx in 0..(GRID_THRESHOLD + 40) {
            let x = ((idx % 16) as f32) * 36.0 + 4.0;
            let y = ((idx / 16) as f32) * 32.0 + 4.0;
            let key = if idx == 1 {
                "p-01-shared-rc-key-cell".to_owned()
            } else {
                format!("p-{idx}")
            };
            let mut item = el()
                .key(key)
                .absolute(x, y)
                .size(30.0, 24.0);
            if idx == 5 {
                item = item.opacity(0.0);
            }
            if idx == 12 {
                item = item.slant(0.4);
            }
            if idx == 20 {
                item = item.rotate(0.5);
            }
            root = root.child(item);
        }
        root
    }

    let mut rt = Runtime::new(
        State { with_data: false },
        view,
        (640.0, 480.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Zero-alloc Picked: short keys live inline on NodeKey (zero heap alloc), while > 15-byte
    // keys and paths share Node's Rc<str> buffer without reallocating.
    let p = rt.element_at(12.0, 12.0).expect("hit p-0");
    assert_eq!(p.key(), Some("p-0"));
    assert!(p.data::<Tag>().is_none());
    let node_0 = rt
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("p-0"))
        .unwrap();
    assert_eq!(p.path().as_ptr(), node_0.path.as_str().as_ptr());
    assert!(node_0.key.shared_heap_info().is_none(), "short key must stay inline");
    let p_long = rt.element_at(48.0, 12.0).expect("hit long key cell");
    assert_eq!(p_long.key(), Some("p-01-shared-rc-key-cell"));
    let node_1 = rt
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("p-01-shared-rc-key-cell"))
        .unwrap();
    assert!(node_1.key.shared_heap_info().is_some(), "long key must use shared Rc<str>");
    assert_eq!(p_long.key().unwrap().as_ptr(), node_1.key.as_deref().unwrap().as_ptr());
    assert_eq!(rt.core().hit.pick_grid_rebuilds(), 1);
    assert!(rt.core().hit.pick_grid_knows_no_data(rt.core().tree.nodes_gen()));

    // Query across transparent, slanted, rotated, and regular cells: PickGrid matches brute force
    // and never rebuilds on subsequent queries in the same frame.
    let points = [
        (12.0, 12.0),
        (5.0 * 36.0 + 14.0, 14.0),  // transparent p-5
        (12.0 * 36.0 + 18.0, 14.0), // slanted p-12 center
        (12.0 * 36.0 + 5.0, 5.0),   // slanted p-12 corner
        (4.0 * 36.0 + 18.0, 44.0),  // rotated p-20 center
        (300.0, 400.0),             // background root
    ];
    for (x, y) in points {
        for transparent in [false, true] {
            let pick = Pick::new().transparent(transparent);
            let got = rt.element_at_with(x, y, pick);
            let want = brute_pick_top(&rt, x, y, transparent);
            assert_eq!(
                got.as_ref().map(|v| v.path()),
                want.map(|i| rt.core().tree.nodes[i].path.as_str()),
                "pick_grid mismatch at ({x}, {y}) transparent={transparent}"
            );
        }
    }
    assert_eq!(rt.core().hit.pick_grid_rebuilds(), 1);

    // Enabling El::data invalidates `knows_no_data` on commit and surfaces ancestor data accurately.
    rt.update(|s, _| s.with_data = true);
    rt.frame(0.0);
    let p_with_data = rt.element_at(12.0, 12.0).expect("hit p-0 with data");
    assert_eq!(p_with_data.data::<Tag>().map(|t| t.0), Some("root-tag"));
    assert!(!rt.core().hit.pick_grid_knows_no_data(rt.core().tree.nodes_gen()));
}
#[test]
fn pick_grid_refreshes_when_live_hover_scale_changes_without_repaint() {
    use crate::runtime::motion::props::P_HOVER_SCALE;

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut root = col().size(640.0, 480.0);
        for idx in 0..(GRID_THRESHOLD + 16) {
            let x = ((idx % 16) as f32) * 36.0 + 4.0;
            let y = ((idx / 16) as f32) * 32.0 + 4.0;
            let mut item = el()
                .key(format!("hs-{idx}"))
                .absolute(x, y)
                .size(30.0, 24.0);
            if idx == 0 {
                item = item.hover_scale(1.5);
            }
            root = root.child(item);
        }
        root
    }

    let mut rt = Runtime::new((), view, (640.0, 480.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(rt.element_at(12.0, 12.0).and_then(|p| p.key().map(str::to_owned)).as_deref(), Some("hs-0"));
    assert_eq!(rt.core().hit.pick_grid_rebuilds(), 1);

    // Mutate P_HOVER_SCALE directly in `scene` without repainting: PickGrid must detect the live
    // scale change and refresh instead of serving stale cached bounds.
    let id0 = rt
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("hs-0"))
        .unwrap()
        .id;
    rt.core_mut().scene.set(id0, P_HOVER_SCALE, 1.5);
    let _ = rt.element_at(12.0, 12.0);
    assert_eq!(rt.core().hit.pick_grid_rebuilds(), 2);
}

#[test]
fn spatial_grid_floor_idx_fast_out_matches_linear_scan_across_overlapping_buckets() {
    use super::grid::{GridQuery, SpatialGrid, find_rev_query};

    // Build a synthetic SpatialGrid containing all four buckets simultaneously:
    // - full-viewport overflow roots (indices 0, 50)
    // - full-width horizontal rows in YBand (indices 1..=20, 60..=64)
    // - full-height vertical columns in XBand (indices 21..=26, 70)
    // - small 2D cell rects both below and strictly above max(y_band, x_band, overflow)
    //   (indices 27..=49, 80..=95)
    let vw = 640.0f32;
    let vh = 480.0f32;
    let mut rects: Vec<[f32; 4]> = Vec::new();
    // 0: full-viewport overflow root
    rects.push([0.0, 0.0, vw, vh]);
    // 1..=20: wide rows (YBand)
    for row in 0..20 {
        let y0 = (row as f32) * 24.0;
        rects.push([0.0, y0, vw, y0 + 22.0]);
    }
    // 21..=26: tall columns (XBand)
    for col_i in 0..6 {
        let x0 = (col_i as f32) * 100.0;
        rects.push([x0, 0.0, x0 + 30.0, vh]);
    }
    // 27..=49: lower 2D cell entries
    for idx in 0..23 {
        let x = ((idx % 8) as f32) * 76.0 + 6.0;
        let y = ((idx / 8) as f32) * 140.0 + 6.0;
        rects.push([x, y, x + 28.0, y + 20.0]);
    }
    // 50: mid-z overflow scrim
    rects.push([0.0, 0.0, vw, vh]);
    // 51..=55: upper YBand rows strictly above overflow 50
    for row in 0..5 {
        let y0 = (row as f32) * 80.0 + 10.0;
        rects.push([0.0, y0, vw, y0 + 26.0]);
    }
    // 56: upper XBand column
    rects.push([200.0, 0.0, 224.0, vh]);
    // 57..=72: topmost 2D cell entries strictly above YBand, XBand, and overflow
    for idx in 0..16 {
        let x = ((idx % 4) as f32) * 150.0 + 12.0;
        let y = ((idx / 4) as f32) * 110.0 + 12.0;
        rects.push([x, y, x + 24.0, y + 18.0]);
    }

    let mut grid = SpatialGrid::default();
    grid.rebuild_raw(vw, vh, rects.len(), |i| rects[i]);

    let mut saw_multi = false;
    let mut saw_cell_fast_hit = false;
    let mut saw_yband_fast_hit = false;
    let mut saw_fallthrough_hit = false;

    for iy in 0..24 {
        for ix in 0..32 {
            let x = (ix as f32) * 20.0 + 5.0;
            let y = (iy as f32) * 20.0 + 5.0;
            let query = grid.query_fast(x, y).expect("inside viewport");
            if let GridQuery::Multi([cell, y_band, x_band, overflow]) = query {
                saw_multi = true;
                let max_other_cell = [y_band.last(), x_band.last(), overflow.last()]
                    .into_iter()
                    .flatten()
                    .copied()
                    .max();
                if let Some(&ct) = cell.last()
                    && max_other_cell.is_none_or(|fl| ct > fl)
                    && rects[ct as usize][0] <= x
                    && x < rects[ct as usize][2]
                    && rects[ct as usize][1] <= y
                    && y < rects[ct as usize][3]
                {
                    saw_cell_fast_hit = true;
                }
                let max_other_y = [cell.last(), x_band.last(), overflow.last()]
                    .into_iter()
                    .flatten()
                    .copied()
                    .max();
                if let Some(&yt) = y_band.last()
                    && max_other_y.is_none_or(|fl| yt > fl)
                    && rects[yt as usize][0] <= x
                    && x < rects[yt as usize][2]
                    && rects[yt as usize][1] <= y
                    && y < rects[yt as usize][3]
                {
                    saw_yband_fast_hit = true;
                }
            }

            // 1. Collect complete reverse visit order and check exact sorted uniqueness (zero
            //    double-visits, strictly descending painter order).
            let mut visited = Vec::new();
            let _ = find_rev_query(grid.query_fast(x, y).unwrap(), |idx| {
                visited.push(idx);
                None::<()>
            });
            assert!(
                visited.windows(2).all(|w| w[0] > w[1]),
                "find_rev_query produced non-descending or duplicate indices at ({x}, {y}): {visited:?}"
            );

            // 2. Compare first hit against linear reverse scan.
            let linear_top = (0..rects.len()).rev().find(|&i| {
                let r = rects[i];
                x >= r[0] && x < r[2] && y >= r[1] && y < r[3]
            });
            let grid_top = find_rev_query(grid.query_fast(x, y).unwrap(), |idx| {
                let r = rects[idx];
                (x >= r[0] && x < r[2] && y >= r[1] && y < r[3]).then_some(idx)
            });
            assert_eq!(grid_top, linear_top, "top hit mismatch at ({x}, {y})");

            // 3. Reject every entry >= 57 so topmost cell fast-out misses and must fall through
            //    cleanly into RevCursor::Grid over the remaining sub-slice.
            let linear_filtered = (0..rects.len()).rev().find(|&i| {
                if i >= 57 {
                    return false;
                }
                let r = rects[i];
                x >= r[0] && x < r[2] && y >= r[1] && y < r[3]
            });
            let grid_filtered = find_rev_query(grid.query_fast(x, y).unwrap(), |idx| {
                if idx >= 57 {
                    return None;
                }
                let r = rects[idx];
                (x >= r[0] && x < r[2] && y >= r[1] && y < r[3]).then_some(idx)
            });
            assert_eq!(
                grid_filtered, linear_filtered,
                "filtered fallthrough mismatch at ({x}, {y})"
            );
            if linear_top.is_some_and(|t| t >= 57) && grid_filtered == linear_filtered {
                saw_fallthrough_hit = true;
            }
        }
    }

    assert!(saw_multi, "expected multi-bucket grid queries");
    assert!(saw_cell_fast_hit, "expected topmost cell fast-out hit");
    assert!(saw_yband_fast_hit, "expected topmost y_band fast-out hit");
    assert!(saw_fallthrough_hit, "expected topmost miss fallthrough to RevCursor::Grid");
}

#[test]
fn pick_interactive_via_packed_hits_and_sparse_el_data_match_brute_force() {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct Tag(&'static str);

    struct State {
        with_data: bool,
        modal_open: bool,
        show_exiting: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col().size(640.0, 480.0);
        if s.with_data {
            root = root.data(Tag("root"));
        }
        // 30-row list (strictly between 16 and 64 so lowered GRID_THRESHOLD=16 engages SpatialGrid).
        let mut list = col().key("list").absolute(0.0, 0.0).size(300.0, 420.0);
        for row in 0..30 {
            let mut item = el()
                .key(format!("row-{row}"))
                .size(300.0, 14.0)
                .on_press(|_: &mut State| {});
            if s.with_data && row == 5 {
                item = item.data(Tag("row-5"));
            }
            list = list.child(item);
        }
        root = root.child(list);

        // Scoped panel with inert, slanted, rotated, and exiting interactive children.
        let mut panel = el().key("panel").absolute(320.0, 0.0).size(300.0, 420.0);
        panel = panel
            .child(
                el().key("panel-inert")
                    .absolute(10.0, 10.0)
                    .size(100.0, 40.0)
                    .inert()
                    .on_press(|_: &mut State| {}),
            )
            .child(
                el().key("panel-slanted")
                    .absolute(10.0, 60.0)
                    .size(100.0, 50.0)
                    .slant(0.5)
                    .on_press(|_: &mut State| {}),
            )
            .child(
                el().key("panel-rotated")
                    .absolute(140.0, 60.0)
                    .size(90.0, 40.0)
                    .rotate(0.55)
                    .on_press(|_: &mut State| {}),
            );
        if s.show_exiting {
            panel = panel.child(
                el().key("panel-exiting")
                    .absolute(10.0, 140.0)
                    .size(100.0, 40.0)
                    .on_press(|_: &mut State| {})
                    .transition(Transition::opacity()),
            );
        }
        root = root.child(panel);

        if s.modal_open {
            root = root.child(
                el().key("modal-box")
                    .absolute(350.0, 220.0)
                    .size(140.0, 60.0)
                    .fill(Color::BLACK)
                    .transition(Transition::none())
                    .on_press(|_: &mut State| {})
                    .modal(true, |s: &mut State| s.modal_open = false),
            );
        }
        root
    }

    let mut rt = Runtime::new(
        State {
            with_data: false,
            modal_open: false,
            show_exiting: true,
        },
        view,
        (640.0, 480.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Lowered GRID_THRESHOLD (16) builds SpatialGrid for a 30-row list.
    assert!(rt.core().hit.hits.len() >= GRID_THRESHOLD && rt.core().hit.hits.len() < 64);
    assert!(rt.core().knows_no_el_data(), "FlagSummary must prove no El::data before PickGrid builds");

    let check_all = |rt: &Runtime<State>, label: &str| {
        let probes = [
            (20.0, 7.0),    // row-0
            (20.0, 77.0),   // row-5
            (20.0, 400.0),  // row-28
            (350.0, 30.0),  // inert
            (380.0, 85.0),  // slanted center
            (332.0, 62.0),  // slanted corner (cut off)
            (505.0, 80.0),  // rotated center
            (462.0, 62.0),  // rotated corner
            (370.0, 160.0), // exiting target
            (400.0, 250.0), // modal target
        ];
        for (x, y) in probes {
            for within in [None, Some("list"), Some("panel")] {
                let got = match within {
                    Some(w) => rt.element_at_in_with(w, x, y, Pick::new().interactive(true)),
                    None => rt.element_at_with(x, y, Pick::new().interactive(true)),
                };
                let core = rt.core();
                let scope = within.and_then(|k| core.tree.selects_index(k));
                let brute_idx = core.hit.hits.iter().rev().find_map(|&(id, r)| {
                    if !core.hit_contains(id, r, x, y) {
                        return None;
                    }
                    let i = *core.tree.node_index.get(&id)?;
                    (core.paint.drawn.get(i).is_some()
                        && !core.subtree_exiting(i)
                        && core.allowed(i)
                        && scope.is_none_or(|sc| core.tree.is_descendant(i, sc)))
                    .then_some(i)
                });
                assert_eq!(
                    got.as_ref().map(|p| p.path()),
                    brute_idx.map(|i| core.tree.nodes[i].path.as_str()),
                    "{label} within={within:?} mismatch at ({x}, {y})"
                );
            }
        }
    };

    check_all(&rt, "no-data-no-modal");
    assert_eq!(rt.core().hit.packed_hits_rebuilds(), 0);
    assert_eq!(rt.core().hit.hits_grid_rebuilds(), 1);
    assert_eq!(rt.core().hit.pick_grid_rebuilds(), 0, "interactive pick must not build PickGrid");

    // Start exit transition on panel-exiting: must be skipped by interactive packed pick.
    rt.update(|s, _| s.show_exiting = false);
    rt.frame(0.016);
    check_all(&rt, "exiting-active");

    // Enable El::data and modal simultaneously: knows_no_el_data flips false and data() resolves.
    rt.update(|s, _| {
        s.with_data = true;
        s.modal_open = true;
    });
    rt.frame(0.032);
    assert!(!rt.core().knows_no_el_data());
    check_all(&rt, "with-data-and-modal");
    let modal_hit = rt
        .element_at_with(400.0, 250.0, Pick::new().interactive(true))
        .expect("modal hit");
    assert_eq!(modal_hit.key(), Some("modal-box"));
    assert_eq!(modal_hit.data::<Tag>(), Some(&Tag("root")));

    // Close modal and verify row-5 surfaces nearest data ("row-5") while row-0 surfaces "root".
    rt.update(|s, _| s.modal_open = false);
    rt.frame(0.048);
    let r5 = rt
        .element_at_with(20.0, 77.0, Pick::new().interactive(true))
        .expect("row-5");
    assert_eq!(r5.key(), Some("row-5"));
    assert_eq!(r5.data::<Tag>(), Some(&Tag("row-5")));
    let r0 = rt
        .element_at_with(20.0, 7.0, Pick::new().interactive(true))
        .expect("row-0");
    assert_eq!(r0.key(), Some("row-0"));
    assert_eq!(r0.data::<Tag>(), Some(&Tag("root")));
}

#[test]
fn paint_keep_scroll_shift_preserves_packed_hits_without_rebuilding() {
    use crate::ScrollSpec;

    struct State {
        tick: u32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut list = col()
            .key("scroll-list")
            .size(320.0, 240.0)
            .scroll(ScrollSpec { stick_bottom: false });
        for idx in 0..40 {
            list = list.child(
                el().key(format!("item-{idx}"))
                    .size(320.0, 24.0)
                    .fill(Color::srgb_u8(26, 26, 26))
                    .on_press(|_: &mut State| {}),
            );
        }
        col()
            .size(320.0, 280.0)
            .child(el().key(format!("hdr-{}", s.tick)).size(320.0, 40.0).fill(Color::BLACK))
            .child(list)
    }

    let mut rt = Runtime::new(State { tick: 0 }, view, (320.0, 280.0), Env::new(true, 1.0));
    rt.set_paint_keep_copies(true);
    rt.frame(0.0);
    // Query once on frame 0 so PackedHits is stamped cleanly.
    let first = rt
        .element_at_with(40.0, 52.0, Pick::new().interactive(true))
        .expect("item-0");
    assert_eq!(first.key(), Some("item-0"));
    assert_eq!(rt.core().hit.packed_hits_rebuilds(), 0);

    // Scroll by exact integer pixels across several frames (exercising PaintKeep scroll-shift
    // copies) without changing tree topology: PackedHits must stay hot with 0 fallback rebuilds
    // and match linear scan at every probe.
    for step in 1..=5 {
        rt.wheel(40.0, 120.0, -48.0);
        rt.frame((step as f64) * (1.0 / 60.0));
        for iy in 0..10 {
            let y = 46.0 + (iy as f32) * 22.0;
            let got = rt.core().top_hit(40.0, y);
            let want = brute_top_hit(&rt, 40.0, y);
            assert_eq!(got, want, "step={step} top_hit mismatch at y={y}");
            let pick = rt.element_at_with(40.0, y, Pick::new().interactive(true));
            assert_eq!(
                pick.as_ref().map(|p| p.path()),
                want.map(|i| rt.core().tree.nodes[i].path.as_str()),
                "step={step} interactive pick mismatch at y={y}"
            );
        }
    }
    assert_eq!(
        rt.core().hit.packed_hits_rebuilds(),
        0,
        "PaintKeep scroll-shift frames must preserve PackedHits with zero fallback rebuilds"
    );
}
#[test]
fn packed_interactive_and_pick_grid_fast_picked_parity() {
    struct Tag(&'static str);
    let mut rt = Runtime::new(
        (),
        |_: &(), _| {
            col()
                .key("root")
                .size(400.0, 400.0)
                .child(
                    col()
                        .key("list")
                        .size(400.0, 200.0)
                        .scroll(crate::ScrollSpec::default())
                        .children((0..40).map(|i| {
                            let mut r = crate::row()
                                .key(format!("row-{i}"))
                                .size(380.0, 20.0)
                                .on_press(|_: &mut ()| {});
                            if i == 2 {
                                r = r.data(Tag("special"));
                            }
                            if i == 3 {
                                r = r.scale(1.5);
                            }
                            r
                        })),
                )
                .child(
                    el().key("turned")
                        .size(80.0, 40.0)
                        .rotate(15.0)
                        .on_press(|_: &mut ()| {}),
                )
        },
        (400.0, 400.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);

    // Unclipped unit-scale row (HIT_UNIT_AXIS_ALIGNED | HIT_RECT_IS_DRAWN).
    let p0 = rt
        .element_at_with(50.0, 10.0, crate::Pick::new().interactive(true))
        .expect("row-0 hit");
    assert_eq!(p0.key(), Some("row-0"));
    assert_eq!(p0.rect(), [0.0, 0.0, 380.0, 20.0]);
    assert_eq!(p0.local(), [50.0, 10.0]);
    assert!(p0.data::<Tag>().is_none());

    // Row carrying El::data preserves data payload through packed fast pick.
    let p2 = rt
        .element_at_with(50.0, 50.0, crate::Pick::new().interactive(true))
        .expect("row-2 hit");
    assert_eq!(p2.key(), Some("row-2"));
    assert_eq!(p2.data::<Tag>().map(|t| t.0), Some("special"));

    // Scaled row falls back to full `to_local` division by 1.5.
    let p3 = rt
        .element_at_with(190.0, 70.0, crate::Pick::new().interactive(true))
        .expect("row-3 hit");
    assert_eq!(p3.key(), Some("row-3"));
    let p3_all = rt.element_at(190.0, 70.0).expect("row-3 full pick");
    assert_eq!(p3.rect(), p3_all.rect());
    assert_eq!(p3.local(), p3_all.local());

    // Rotated element preserves exact unturned local coordinates.
    let pt = rt
        .element_at_with(40.0, 220.0, crate::Pick::new().interactive(true))
        .expect("turned hit");
    assert_eq!(pt.key(), Some("turned"));
    let pt_all = rt.element_at(40.0, 220.0).expect("turned full pick");
    assert_eq!(pt.rect(), pt_all.rect());
    assert_eq!(pt.local(), pt_all.local());

    assert_eq!(rt.core().hit.packed_hits_rebuilds(), 0);
}