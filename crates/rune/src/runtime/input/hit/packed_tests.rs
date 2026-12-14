//! Edge-case parity tests for packed 24-byte `HitEntry`, division-free single-slice `SpatialGrid`,
//! lazy `PickGrid`, and zero-allocation `Picked`.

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
    for (count, modal_open) in [(16, false), (GRID_THRESHOLD + 32, false), (GRID_THRESHOLD + 32, true)] {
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
            let mut item = el()
                .key(format!("p-{idx}"))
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

    // Zero-alloc Picked: path() and key() point directly into Node's Rc<str> buffer.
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
    assert_eq!(
        p.key().unwrap().as_ptr(),
        node_0.key.as_deref().unwrap().as_ptr()
    );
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