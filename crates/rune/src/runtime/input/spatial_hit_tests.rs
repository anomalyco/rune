//! Parity and fast-path tests for gated `SpatialNode` inverse hit-testing, window-space geometry
//! helpers, and zero `shift_instances` / zero hit-grid rebuilds on pure scroll
//! (`RUNE_SPATIAL_NODES`, default `1`; opt-out `0`).

#![forbid(unsafe_code)]

use rune_runtime::runtime::input::hit::packed::HitEntry;
use super::grid::GRID_THRESHOLD;
use rune_runtime::runtime::paint::spatial::{spatial_nodes_enabled, with_spatial_nodes_enabled};
use rune_runtime_paint::runtime::paint::PaintSlotExt;
use rune_runtime_paint::runtime::paint::keep::shift::layers::{
    reset_shift_instances_calls, shift_instances_calls,
};

use crate::{Color, Cursor, Cx, El, Env, Pick, Runtime, ScrollSpec, col, el, row};

const EPS: f32 = 1e-4;

fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

fn palette(i: usize) -> Color {
    let k = (i % 7) as f32;
    rgb(
        0.15 + 0.11 * k,
        0.85 - 0.10 * k,
        0.25 + 0.09 * ((i % 5) as f32),
    )
}

fn new_rt<S: 'static>(
    state: S,
    view: fn(&S, &mut Cx<S>) -> El,
    size: (f32, f32),
    scale: f32,
) -> Runtime<S> {
    let mut rt = Runtime::new(state, view, size, Env::new(true, scale));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    rt
}

fn node_idx_by_key<S>(rt: &Runtime<S>, key: &str) -> usize {
    rt.core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node {key:?}"))
}

fn key_of_idx<S>(rt: &Runtime<S>, idx: Option<usize>) -> Option<String> {
    let i = idx?;
    rt.core()
        .tree
        .nodes
        .get(i)?
        .key
        .as_deref()
        .map(str::to_owned)
}

fn key_of_id<S>(rt: &Runtime<S>, id: rune_motion::NodeId) -> Option<String> {
    let i = *rt.core().tree.node_index.get(&id)?;
    key_of_idx(rt, Some(i))
}

fn set_scroll<S>(rt: &mut Runtime<S>, key: &str, x: Option<f64>, y: Option<f64>) {
    let i = node_idx_by_key(rt, key);
    let id = rt.core().tree.nodes[i].id;
    let st = rt
        .core_mut()
        .scroll
        .scrolls
        .get_mut(&id)
        .unwrap_or_else(|| panic!("missing scroll state {key:?}"));
    if let Some(vx) = x {
        st.x.offset = vx;
    }
    if let Some(vy) = y {
        st.offset = vy;
    }
}

fn assert_near_2(a: [f32; 2], b: [f32; 2], ctx: &str) {
    for k in 0..2 {
        assert!(
            (a[k] - b[k]).abs() <= EPS,
            "{ctx}: coord[{k}] off={a:?} on={b:?}"
        );
    }
}

fn assert_near_4(a: [f32; 4], b: [f32; 4], ctx: &str) {
    for k in 0..4 {
        assert!(
            (a[k] - b[k]).abs() <= EPS,
            "{ctx}: rect[{k}] off={a:?} on={b:?}"
        );
    }
}

fn assert_point_parity<S>(off: &Runtime<S>, on: &Runtime<S>, x: f32, y: f32, ctx: &str) {
    let co = off.core();
    let cn = on.core();

    let th_off = co.top_hit(x, y);
    let th_on = cn.top_hit(x, y);
    assert_eq!(
        key_of_idx(off, th_off),
        key_of_idx(on, th_on),
        "{ctx}: top_hit"
    );

    assert_eq!(
        key_of_idx(off, co.top_hover_hit(x, y)),
        key_of_idx(on, cn.top_hover_hit(x, y)),
        "{ctx}: top_hover_hit"
    );
    assert_eq!(
        key_of_idx(off, co.cursor_target(x, y)),
        key_of_idx(on, cn.cursor_target(x, y)),
        "{ctx}: cursor_target"
    );
    assert_eq!(
        key_of_idx(off, co.chain_start(x, y)),
        key_of_idx(on, cn.chain_start(x, y)),
        "{ctx}: chain_start (wheel)"
    );

    let help_off = co
        .top_help_at(x, y, |id, r, _| co.hit_contains(id, r, x, y))
        .and_then(|(id, _, _)| key_of_id(off, id));
    let help_on = cn
        .top_help_at(x, y, |id, r, _| cn.hit_contains(id, r, x, y))
        .and_then(|(id, _, _)| key_of_id(on, id));
    assert_eq!(help_off, help_on, "{ctx}: top_help_at");

    let p_off = off.element_at(x, y);
    let p_on = on.element_at(x, y);
    assert_eq!(
        p_off.as_ref().and_then(|p| p.key()),
        p_on.as_ref().and_then(|p| p.key()),
        "{ctx}: element_at"
    );
    if let (Some(a), Some(b)) = (&p_off, &p_on) {
        assert_near_4(a.rect(), b.rect(), &format!("{ctx}: element_at.rect"));
        assert_near_2(a.local(), b.local(), &format!("{ctx}: element_at.local"));
    }

    let pi_off = off.element_at_with(x, y, Pick::new().interactive(true));
    let pi_on = on.element_at_with(x, y, Pick::new().interactive(true));
    assert_eq!(
        pi_off.as_ref().and_then(|p| p.key()),
        pi_on.as_ref().and_then(|p| p.key()),
        "{ctx}: element_at(interactive)"
    );
    if let (Some(a), Some(b)) = (&pi_off, &pi_on) {
        assert_near_4(a.rect(), b.rect(), &format!("{ctx}: interactive.rect"));
        assert_near_2(a.local(), b.local(), &format!("{ctx}: interactive.local"));
    }

    let all_off: Vec<Option<String>> = off
        .elements_at(x, y)
        .into_iter()
        .map(|p| p.key().map(str::to_owned))
        .collect();
    let all_on: Vec<Option<String>> = on
        .elements_at(x, y)
        .into_iter()
        .map(|p| p.key().map(str::to_owned))
        .collect();
    assert_eq!(all_off, all_on, "{ctx}: elements_at");

    if let (Some(io), Some(in_)) = (th_off, th_on) {
        assert_near_4(
            co.drawn_edges(io),
            cn.drawn_edges(in_),
            &format!("{ctx}: drawn_edges"),
        );
        assert_near_2(
            co.to_local(io, x, y),
            cn.to_local(in_, x, y),
            &format!("{ctx}: to_local"),
        );
        let eo = co.pointer_event(io, x, y);
        let en = cn.pointer_event(in_, x, y);
        assert_near_2([eo.x, eo.y], [en.x, en.y], &format!("{ctx}: pointer_event"));
    }
}

fn vertical_interactive_view(_: &(), _: &mut Cx<()>) -> El {
    col()
        .key("vp")
        .size(160.0, 100.0)
        .scroll(ScrollSpec::default())
        .children((0..24).map(|i| {
            let mut row_el = el()
                .key(format!("r{i}"))
                .size(160.0, 20.0)
                .shrink_by(0.0)
                .fill(palette(i))
                .on_press(|_: &mut ()| {})
                .help(format!("Row {i}"));
            if i % 2 == 0 {
                row_el = row_el.cursor(Cursor::Pointer);
            }
            row_el
        }))
}

#[test]
fn hit_entry_is_24_bytes_and_disabled_allocates_zero_spatial_hit_heap() {
    assert_eq!(std::mem::size_of::<HitEntry>(), 24);
    with_spatial_nodes_enabled(false, || {
        assert!(!spatial_nodes_enabled());
        let rt = new_rt((), vertical_interactive_view, (160.0, 100.0), 1.0);
        let _ = rt.core().top_hit(40.0, 30.0);
        let _ = rt.element_at(40.0, 30.0);
        let hit = &rt.core().hit;
        assert_eq!(hit.spatial_runs.capacity(), 0);
        assert_eq!(hit.wheel_spatial_runs.capacity(), 0);
        assert_eq!(hit.help_spatial_runs.capacity(), 0);
        assert_eq!(hit.drop_spatial_runs.capacity(), 0);
        assert_eq!(hit.chunk_grid_rebuilds(), 0);
    });
}

#[test]
fn vertical_and_horizontal_scroll_hit_parity_across_scales() {
    for scale in [1.0f32, 1.25, 1.5, 2.0] {
        let mut off = with_spatial_nodes_enabled(false, || {
            new_rt((), vertical_interactive_view, (160.0, 100.0), scale)
        });
        let mut on = with_spatial_nodes_enabled(true, || {
            new_rt((), vertical_interactive_view, (160.0, 100.0), scale)
        });
        assert_eq!(on.spatial_nodes().len(), 2, "scale={scale}");
        for y in [0.0, 32.0, 120.0, 380.0] {
            with_spatial_nodes_enabled(false, || {
                set_scroll(&mut off, "vp", None, Some(y));
                let _ = off.build();
            });
            with_spatial_nodes_enabled(true, || {
                set_scroll(&mut on, "vp", None, Some(y));
                let _ = on.build();
            });
            for py in [10.0, 30.0, 50.0, 70.0, 90.0] {
                assert_point_parity(
                    &off,
                    &on,
                    40.0,
                    py,
                    &format!("v scale={scale} y={y} py={py}"),
                );
            }
        }

        fn h_view(_: &(), _: &mut Cx<()>) -> El {
            row()
                .key("vp")
                .size(120.0, 60.0)
                .scroll_x()
                .children((0..12).map(|i| {
                    el().key(format!("c{i}"))
                        .size(36.0, 60.0)
                        .shrink_by(0.0)
                        .fill(palette(i))
                        .on_press(|_: &mut ()| {})
                        .help(format!("Col {i}"))
                        .cursor(Cursor::Pointer)
                }))
        }
        let mut off_h =
            with_spatial_nodes_enabled(false, || new_rt((), h_view, (120.0, 60.0), scale));
        let mut on_h =
            with_spatial_nodes_enabled(true, || new_rt((), h_view, (120.0, 60.0), scale));
        assert_eq!(on_h.spatial_nodes().len(), 2, "h scale={scale}");
        for x in [0.0, 24.0, 140.0, 312.0] {
            with_spatial_nodes_enabled(false, || {
                set_scroll(&mut off_h, "vp", Some(x), None);
                let _ = off_h.build();
            });
            with_spatial_nodes_enabled(true, || {
                set_scroll(&mut on_h, "vp", Some(x), None);
                let _ = on_h.build();
            });
            for px in [18.0, 54.0, 90.0, 110.0] {
                assert_point_parity(
                    &off_h,
                    &on_h,
                    px,
                    30.0,
                    &format!("h scale={scale} x={x} px={px}"),
                );
            }
        }
    }
}

#[test]
fn clipped_out_children_do_not_intercept_hits_outside_scrollport() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("root")
            .size(200.0, 200.0)
            .child(
                el().key("above")
                    .size(200.0, 40.0)
                    .shrink_by(0.0)
                    .fill(rgb(0.2, 0.2, 0.3))
                    .on_press(|_: &mut ()| {}),
            )
            .child(
                col()
                    .key("vp")
                    .size(200.0, 100.0)
                    .shrink_by(0.0)
                    .scroll(ScrollSpec::default())
                    .children((0..16).map(|i| {
                        el().key(format!("r{i}"))
                            .size(200.0, 24.0)
                            .shrink_by(0.0)
                            .fill(palette(i))
                            .on_press(|_: &mut ()| {})
                            .help(format!("Row {i}"))
                            .cursor(Cursor::Pointer)
                    })),
            )
            .child(
                el().key("below")
                    .size(200.0, 60.0)
                    .shrink_by(0.0)
                    .fill(rgb(0.2, 0.3, 0.2))
                    .on_press(|_: &mut ()| {}),
            )
    }

    let mut off = with_spatial_nodes_enabled(false, || new_rt((), view, (200.0, 200.0), 1.0));
    let mut on = with_spatial_nodes_enabled(true, || new_rt((), view, (200.0, 200.0), 1.0));
    assert_eq!(on.spatial_nodes().len(), 2);

    with_spatial_nodes_enabled(false, || {
        set_scroll(&mut off, "vp", None, Some(24.0));
        let _ = off.build();
    });
    with_spatial_nodes_enabled(true, || {
        set_scroll(&mut on, "vp", None, Some(24.0));
        let _ = on.build();
    });

    assert_eq!(
        key_of_idx(&on, on.core().top_hit(50.0, 28.0)).as_deref(),
        Some("above")
    );
    assert_eq!(
        key_of_idx(&on, on.core().top_hit(50.0, 150.0)).as_deref(),
        Some("below")
    );
    assert_eq!(
        key_of_idx(&on, on.core().top_hit(50.0, 50.0)).as_deref(),
        Some("r1")
    );
    for py in [10.0, 28.0, 42.0, 60.0, 130.0, 150.0, 180.0] {
        assert_point_parity(&off, &on, 50.0, py, &format!("clip py={py}"));
    }
}

#[test]
fn nested_scrollports_and_drop_target_hit_parity() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("outer")
            .size(160.0, 120.0)
            .scroll(ScrollSpec::default())
            .child(
                el().key("lead")
                    .size(160.0, 20.0)
                    .shrink_by(0.0)
                    .fill(rgb(0.2, 0.2, 0.25))
                    .on_press(|_: &mut ()| {}),
            )
            .child(
                col()
                    .key("inner")
                    .size(140.0, 70.0)
                    .shrink_by(0.0)
                    .scroll(ScrollSpec::default())
                    .children((0..10).map(|i| {
                        el().key(format!("in{i}"))
                            .size(140.0, 20.0)
                            .shrink_by(0.0)
                            .fill(palette(i + 2))
                            .on_press(|_: &mut ()| {})
                            .on_drop_files(|_: &mut (), _, _| {})
                            .help(format!("Inner {i}"))
                    })),
            )
            .child(
                el().key("tail")
                    .size(160.0, 200.0)
                    .shrink_by(0.0)
                    .fill(rgb(0.15, 0.25, 0.2))
                    .on_press(|_: &mut ()| {}),
            )
    }

    let mut off = with_spatial_nodes_enabled(false, || new_rt((), view, (160.0, 120.0), 1.0));
    let mut on = with_spatial_nodes_enabled(true, || new_rt((), view, (160.0, 120.0), 1.0));
    assert_eq!(on.spatial_nodes().len(), 3);

    for (oy, iy) in [(0.0, 0.0), (16.0, 0.0), (16.0, 32.0), (40.0, 80.0)] {
        with_spatial_nodes_enabled(false, || {
            set_scroll(&mut off, "outer", None, Some(oy));
            set_scroll(&mut off, "inner", None, Some(iy));
            let _ = off.build();
        });
        with_spatial_nodes_enabled(true, || {
            set_scroll(&mut on, "outer", None, Some(oy));
            set_scroll(&mut on, "inner", None, Some(iy));
            let _ = on.build();
        });
        for py in [10.0, 30.0, 50.0, 70.0, 100.0] {
            let ctx = format!("nested oy={oy} iy={iy} py={py}");
            assert_point_parity(&off, &on, 40.0, py, &ctx);
            let dp_off = off.element_at_with(40.0, py, Pick::new().drop_targets(true));
            let dp_on = on.element_at_with(40.0, py, Pick::new().drop_targets(true));
            assert_eq!(
                dp_off.as_ref().and_then(|p| p.key()),
                dp_on.as_ref().and_then(|p| p.key()),
                "{ctx}: drop_targets"
            );
            let dc_off: Vec<Option<String>> = off
                .core()
                .drop_hit_chain(Some((40.0, py)))
                .into_iter()
                .map(|i| key_of_idx(&off, Some(i)))
                .collect();
            let dc_on: Vec<Option<String>> = on
                .core()
                .drop_hit_chain(Some((40.0, py)))
                .into_iter()
                .map(|i| key_of_idx(&on, Some(i)))
                .collect();
            assert_eq!(dc_off, dc_on, "{ctx}: drop_hit_chain");
        }
    }
}

#[test]
fn sticky_header_hit_parity_unstuck_clamped_and_pushed() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let section = col()
            .key("sec")
            .size(140.0, 160.0)
            .shrink_by(0.0)
            .child(
                el().key("hdr")
                    .size(140.0, 24.0)
                    .shrink_by(0.0)
                    .fill(rgb(0.95, 0.85, 0.15))
                    .sticky_top(0.0)
                    .on_press(|_: &mut ()| {})
                    .help("Sticky"),
            )
            .children((0..6).map(|i| {
                el().key(format!("r{i}"))
                    .size(140.0, 22.0)
                    .shrink_by(0.0)
                    .fill(palette(i))
            }));
        col()
            .key("vp")
            .size(140.0, 100.0)
            .scroll(ScrollSpec::default())
            .child(
                el().key("pre")
                    .size(140.0, 20.0)
                    .shrink_by(0.0)
                    .fill(rgb(0.1, 0.1, 0.3)),
            )
            .child(section)
            .child(
                el().key("post")
                    .size(140.0, 200.0)
                    .shrink_by(0.0)
                    .fill(rgb(0.1, 0.3, 0.1)),
            )
    }

    let mut off = with_spatial_nodes_enabled(false, || new_rt((), view, (140.0, 100.0), 1.0));
    let mut on = with_spatial_nodes_enabled(true, || new_rt((), view, (140.0, 100.0), 1.0));
    assert_eq!(on.spatial_nodes().len(), 3);

    for y in [0.0, 10.0, 40.0, 120.0, 166.0] {
        with_spatial_nodes_enabled(false, || {
            set_scroll(&mut off, "vp", None, Some(y));
            let _ = off.build();
        });
        with_spatial_nodes_enabled(true, || {
            set_scroll(&mut on, "vp", None, Some(y));
            let _ = on.build();
        });
        for py in [4.0, 12.0, 28.0, 40.0, 70.0] {
            assert_point_parity(&off, &on, 40.0, py, &format!("sticky y={y} py={py}"));
        }
    }
}

#[test]
fn pure_scroll_fast_path_rebuilds_zero_grids_and_calls_zero_shift_instances() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("vp")
            .size(160.0, 200.0)
            .scroll(ScrollSpec::default())
            .children((0..40).map(|i| {
                el().key(format!("r{i}"))
                    .size(160.0, 10.0)
                    .shrink_by(0.0)
                    .fill(palette(i))
                    .on_press(|_: &mut ()| {})
                    .help(format!("Row {i}"))
            }))
    }

    let mut off = with_spatial_nodes_enabled(false, || new_rt((), view, (160.0, 200.0), 1.0));
    let mut on = with_spatial_nodes_enabled(true, || new_rt((), view, (160.0, 200.0), 1.0));
    assert_eq!(on.spatial_nodes().len(), 2);

    // Warm lazy chunk grids on the initial frame (30+ painted rows >= GRID_THRESHOLD).
    assert_point_parity(&off, &on, 40.0, 15.0, "pure_scroll warm");
    assert!(
        on.core().hit.chunk_grid_rebuilds() >= 1,
        "expected initial query to build a lazy content-local chunk grid"
    );

    let full0 = on.core().paint.spatial.full_builds;
    let fast0 = on.core().paint.spatial.fast_scroll_hits;
    let hits_rb0 = on.core().hit.hits_grid_rebuilds();
    let chunk_rb0 = on.core().hit.chunk_grid_rebuilds();
    let packed_rb0 = on.core().hit.packed_hits_rebuilds();
    let pick_rb0 = on.core().hit.pick_grid_rebuilds();
    assert_eq!(pick_rb0, 1, "expected initial query to build lazy PickGrid");
    let mut prev_geom_gen = on.core().tree.hit_geom_gen;
    reset_shift_instances_calls();

    for (step, y) in [10.0, 20.0, 40.0].into_iter().enumerate() {
        let pick_before = on.core().hit.pick_grid_rebuilds();
        with_spatial_nodes_enabled(false, || {
            set_scroll(&mut off, "vp", None, Some(y));
            let _ = off.build();
        });
        with_spatial_nodes_enabled(true, || {
            set_scroll(&mut on, "vp", None, Some(y));
            let _ = on.build();
        });
        assert_eq!(
            on.core().hit.pick_grid_rebuilds(),
            pick_before,
            "step={step}: pure scroll build must not eagerly rebuild PickGrid"
        );
        let cur_geom_gen = on.core().tree.hit_geom_gen;
        assert_ne!(
            cur_geom_gen, prev_geom_gen,
            "step={step}: hit_geom_gen must advance on pure scroll"
        );
        prev_geom_gen = cur_geom_gen;

        for py in [5.0, 35.0, 95.0, 185.0] {
            assert_point_parity(&off, &on, 40.0, py, &format!("pure_scroll y={y} py={py}"));
        }
        assert_eq!(
            on.core().hit.pick_grid_rebuilds(),
            pick_before + 1,
            "step={step}: PickGrid must rebuild once per queried scroll offset"
        );
    }

    assert_eq!(
        on.core().paint.spatial.full_builds,
        full0,
        "pure scroll must not full-rebuild"
    );
    assert_eq!(on.core().paint.spatial.fast_scroll_hits, fast0 + 3);
    assert_eq!(
        shift_instances_calls(),
        0,
        "pure scroll must not call shift_instances"
    );
    assert_eq!(
        on.core().hit.hits_grid_rebuilds(),
        hits_rb0,
        "HitGrid must not rebuild on pure scroll"
    );
    assert_eq!(
        on.core().hit.chunk_grid_rebuilds(),
        chunk_rb0,
        "chunk grids must not rebuild on pure scroll"
    );
    assert_eq!(
        on.core().hit.packed_hits_rebuilds(),
        packed_rb0,
        "packed hits must not rebuild on pure scroll"
    );
    assert_eq!(
        on.core().hit.pick_grid_rebuilds(),
        pick_rb0 + 3,
        "PickGrid must rebuild lazily once per distinct queried scroll offset"
    );
}

#[test]
fn sibling_dirty_outside_scrollport_reuses_kept_hits_with_zero_shift_instances() {
    fn view(active: &bool, _: &mut Cx<bool>) -> El {
        col()
            .key("root")
            .size(160.0, 120.0)
            .child(
                el().key("badge")
                    .size(160.0, 20.0)
                    .shrink_by(0.0)
                    .fill(if *active {
                        rgb(0.9, 0.2, 0.2)
                    } else {
                        rgb(0.2, 0.2, 0.9)
                    })
                    .on_press(|_: &mut bool| {}),
            )
            .child(
                col()
                    .key("vp")
                    .size(160.0, 100.0)
                    .shrink_by(0.0)
                    .scroll(ScrollSpec::default())
                    .children((0..20).map(|i| {
                        el().key(format!("r{i}"))
                            .size(160.0, 20.0)
                            .shrink_by(0.0)
                            .fill(palette(i))
                            .on_press(|_: &mut bool| {})
                            .help(format!("Row {i}"))
                    })),
            )
    }

    let mut off = with_spatial_nodes_enabled(false, || new_rt(false, view, (160.0, 120.0), 1.0));
    let mut on = with_spatial_nodes_enabled(true, || new_rt(false, view, (160.0, 120.0), 1.0));

    // Scroll past the 50 pt overscan pad so `on` performs a full spatial build at y=120 and
    // records matching `prev_scopes` for the subsequent sibling-dirty `PaintKeep` frame.
    let full_before_scroll = on.core().paint.spatial.full_builds;
    with_spatial_nodes_enabled(false, || {
        set_scroll(&mut off, "vp", None, Some(120.0));
        let _ = off.build();
    });
    with_spatial_nodes_enabled(true, || {
        set_scroll(&mut on, "vp", None, Some(120.0));
        let _ = on.build();
    });
    assert_eq!(on.core().paint.spatial.full_builds, full_before_scroll + 1);

    // Mutate only the sibling outside the scrollport with `force_copy = true`.
    on.core_mut().paint.keep.or_insert().force_copy = true;
    reset_shift_instances_calls();
    with_spatial_nodes_enabled(false, || {
        off.update(|s, tx| {
            *s = true;
            tx.instant();
        });
        off.frame(1.0 / 60.0);
    });
    with_spatial_nodes_enabled(true, || {
        on.update(|s, tx| {
            *s = true;
            tx.instant();
        });
        on.frame(1.0 / 60.0);
    });

    assert!(
        on.core().paint.keep.or_init().unshifted_kept > 0,
        "clean spatial rows must reuse kept PaintKeep slices via keep_copy"
    );
    assert_eq!(
        shift_instances_calls(),
        0,
        "sibling-dirty spatial reuse must not call shift_instances"
    );
    assert_eq!(on.spatial_nodes().len(), 2);
    for py in [10.0, 30.0, 50.0, 70.0, 90.0, 110.0] {
        assert_point_parity(&off, &on, 40.0, py, &format!("keep_copy py={py}"));
    }
}

#[cfg(feature = "a11y-tree")]
#[test]
fn a11y_bounds_match_disabled_across_scroll() {
    use std::collections::HashMap;

    use rune_runtime::runtime::semantic::hooks::element_id;

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("vp")
            .size(160.0, 100.0)
            .scroll(ScrollSpec::default())
            .children((0..12).map(|i| {
                el().key(format!("r{i}"))
                    .role("button")
                    .size(160.0, 20.0)
                    .shrink_by(0.0)
                    .fill(palette(i))
            }))
    }

    for scale in [1.0f32, 2.0] {
        let mut off = with_spatial_nodes_enabled(false, || new_rt((), view, (160.0, 100.0), scale));
        let mut on = with_spatial_nodes_enabled(true, || new_rt((), view, (160.0, 100.0), scale));
        off.a11y_activate("SpatialA11y");
        on.a11y_activate("SpatialA11y");

        let mut nodes_off = HashMap::new();
        let mut nodes_on = HashMap::new();

        for y in [0.0, 20.0, 40.0] {
            with_spatial_nodes_enabled(false, || {
                set_scroll(&mut off, "vp", None, Some(y));
                let _ = off.build();
                if let Some(u) = off.a11y_update() {
                    for (id, node) in u.nodes {
                        nodes_off.insert(id, node);
                    }
                }
            });
            with_spatial_nodes_enabled(true, || {
                set_scroll(&mut on, "vp", None, Some(y));
                let _ = on.build();
                if let Some(u) = on.a11y_update() {
                    for (id, node) in u.nodes {
                        nodes_on.insert(id, node);
                    }
                }
            });

            let vp_off = element_id(off.core().tree.nodes[node_idx_by_key(&off, "vp")].id);
            let vp_on = element_id(on.core().tree.nodes[node_idx_by_key(&on, "vp")].id);
            assert_eq!(
                nodes_off.get(&vp_off).and_then(|n| n.bounds()),
                nodes_on.get(&vp_on).and_then(|n| n.bounds()),
                "scale={scale} y={y}: vp bounds"
            );
            assert_eq!(
                nodes_off.get(&vp_off).and_then(|n| n.transform().copied()),
                nodes_on.get(&vp_on).and_then(|n| n.transform().copied()),
                "scale={scale} y={y}: vp transform"
            );

            // Check every row currently visible inside the 100 pt viewport.
            let first = (y as usize) / 20;
            for r in first..(first + 5).min(12) {
                let key = format!("r{r}");
                let id_off = element_id(off.core().tree.nodes[node_idx_by_key(&off, &key)].id);
                let id_on = element_id(on.core().tree.nodes[node_idx_by_key(&on, &key)].id);
                let bo = nodes_off.get(&id_off).and_then(|n| n.bounds());
                let bn = nodes_on.get(&id_on).and_then(|n| n.bounds());
                assert!(
                    bo.is_some(),
                    "scale={scale} y={y} {key}: missing off bounds"
                );
                assert_eq!(bo, bn, "scale={scale} y={y} {key}: a11y bounds");
            }
        }
    }
}

fn brute_pick_all<S>(rt: &Runtime<S>, x: f32, y: f32, transparent: bool) -> Vec<usize> {
    let core = rt.core();
    let order = core.paint.layer_paint_order();
    let count = if order.is_empty() { core.tree.nodes.len() } else { order.len() };
    (0..count)
        .rev()
        .map(|k| if order.is_empty() { k } else { order[k] as usize })
        .filter(|&i| {
            core.paint.drawn.get(i).is_some()
                && core.paint.inh_scratch.get(i).is_some_and(|h| transparent || h.opacity > 0.0)
                && !core.subtree_exiting(i)
                && core.node_contains(i, x, y)
        })
        .collect()
}

#[test]
fn pick_grid_spatial_parity_and_invalidation() {
    fn view(rotated: &bool, _: &mut Cx<bool>) -> El {
        let mut root = col()
            .key("root")
            .size(200.0, 200.0)
            .child(el().key("hdr").size(200.0, 20.0).shrink_by(0.0).fill(rgb(0.2, 0.2, 0.3)))
            .child(
                col()
                    .key("vp")
                    .size(200.0, 120.0)
                    .shrink_by(0.0)
                    .scroll(ScrollSpec::default())
                    .children((0..(GRID_THRESHOLD + 24)).map(|i| {
                        let mut item = col()
                            .key(format!("r{i}"))
                            .size(160.0, 20.0)
                            .shrink_by(0.0)
                            .fill(palette(i));
                        if i % 2 == 0 {
                            item = item.on_press(|_: &mut bool| {});
                        }
                        if i == 2 {
                            item = item
                                .child(
                                    el().key("r2-passive")
                                        .absolute(10.0, 2.0)
                                        .size(60.0, 16.0)
                                        .fill(rgb(0.9, 0.1, 0.1)),
                                )
                                .child(
                                    el().key("r2-ghost")
                                        .absolute(10.0, 2.0)
                                        .size(30.0, 16.0)
                                        .opacity(0.0),
                                )
                                .child(
                                    el().key("r2-slant")
                                        .absolute(80.0, 2.0)
                                        .size(40.0, 16.0)
                                        .slant(0.35)
                                        .fill(rgb(0.1, 0.9, 0.2)),
                                );
                        }
                        if i == 3 {
                            item = item.scale(1.25);
                        }
                        if i == 4 {
                            item = item.clip_x().child(
                                el().key("r4-clip-child")
                                    .absolute(140.0, 0.0)
                                    .size(40.0, 20.0)
                                    .fill(rgb(0.1, 0.3, 0.9)),
                            );
                        }
                        item
                    })),
            )
            .child(el().key("ftr").size(200.0, 60.0).shrink_by(0.0).fill(rgb(0.2, 0.3, 0.2)));
        if *rotated {
            root = root.child(
                el().key("rot")
                    .absolute(20.0, 150.0)
                    .size(40.0, 30.0)
                    .rotate(0.4)
                    .fill(rgb(0.8, 0.6, 0.1)),
            );
        }
        root
    }

    let probes = [
        (150.0, 10.0),  // hdr above scrollport
        (150.0, 25.0),  // clipped top row after scroll
        (15.0, 45.0),   // overlapping ghost + passive over interactive r2 (after scroll)
        (100.0, 45.0),  // slanted r2-slant center (after scroll)
        (81.0, 38.0),   // slanted r2-slant corner (after scroll)
        (150.0, 45.0),  // plain r2 (after scroll)
        (15.0, 70.0),   // overlapping layers before scroll (y=0)
        (100.0, 70.0),  // slanted center before scroll (y=0)
        (150.0, 70.0),  // plain r2 before scroll (y=0)
        (80.0, 65.0),   // scaled r3 (after scroll)
        (150.0, 85.0),  // r4-clip-child inside clip_x (after scroll)
        (170.0, 85.0),  // r4-clip-child clipped outside clip_x (after scroll)
        (150.0, 100.0), // r5 (after scroll, clipped by direct spatial clip mutation)
        (150.0, 160.0), // ftr below scrollport
        (40.0, 165.0),  // rotated node center when enabled
        (22.0, 152.0),  // rotated node corner when enabled
    ];

    let check_bit_exact = |rt: &Runtime<bool>, ctx: &str| {
        let core = rt.core();
        for transparent in [false, true] {
            let pick = Pick::new().transparent(transparent);
            for &(x, y) in &probes {
                let want_all = brute_pick_all(rt, x, y, transparent);
                let got_all = rt.elements_at_with(x, y, pick);
                let got_keys: Vec<_> = got_all.iter().map(|p| p.key()).collect();
                let want_keys: Vec<_> = want_all.iter().map(|&i| core.tree.nodes[i].key.as_deref()).collect();
                assert_eq!(got_keys, want_keys, "{ctx} t={transparent} ({x},{y}): elements_at");
                let got_top = rt.element_at_with(x, y, pick);
                assert_eq!(got_top.as_ref().map(|p| p.key()), want_keys.first().copied(), "{ctx} t={transparent} ({x},{y}): element_at");
                if let (Some(g), Some(&wi)) = (&got_top, want_all.first()) {
                    let wr = core.offset_xywh_for_presented(wi, core.paint.drawn[wi]);
                    let wl = core.to_local(wi, x, y);
                    assert_eq!(g.rect().map(f32::to_bits), wr.map(f32::to_bits), "{ctx} t={transparent} ({x},{y}): rect bits");
                    assert_eq!(g.local().map(f32::to_bits), wl.map(f32::to_bits), "{ctx} t={transparent} ({x},{y}): local bits");
                }
            }
        }
    };

    let mut off = with_spatial_nodes_enabled(false, || new_rt(false, view, (200.0, 200.0), 1.0));
    let mut on = with_spatial_nodes_enabled(true, || new_rt(false, view, (200.0, 200.0), 1.0));
    assert!(on.core().paint.spatial.is_active());
    assert_eq!(on.spatial_nodes().len(), 2);

    // (a) Before scroll: builds once and stays cached across repeated queries.
    check_bit_exact(&on, "pre-scroll");
    for &(x, y) in &probes {
        assert_point_parity(&off, &on, x, y, &format!("pre-scroll ({x},{y})"));
    }
    assert_eq!(on.core().hit.pick_grid_rebuilds(), 1);

    // (b) Immediately after a pure scroll frame: lazy rebuild on next query, zero double-offset.
    let full0 = on.core().paint.spatial.full_builds;
    let fast0 = on.core().paint.spatial.fast_scroll_hits;
    with_spatial_nodes_enabled(false, || {
        set_scroll(&mut off, "vp", None, Some(25.0));
        let _ = off.build();
    });
    with_spatial_nodes_enabled(true, || {
        set_scroll(&mut on, "vp", None, Some(25.0));
        let _ = on.build();
    });
    assert_eq!(on.core().paint.spatial.full_builds, full0);
    assert_eq!(on.core().paint.spatial.fast_scroll_hits, fast0 + 1);
    assert_eq!(on.core().hit.pick_grid_rebuilds(), 1);

    check_bit_exact(&on, "post-scroll");
    for &(x, y) in &probes {
        assert_point_parity(&off, &on, x, y, &format!("post-scroll ({x},{y})"));
    }
    assert_eq!(on.core().hit.pick_grid_rebuilds(), 2);

    // Verify exact single-offset Picked::rect and local (no PICK_RECT_IS_DRAWN double-offset),
    // partially clipped row, clipped child, and overlapping passive vs interactive targeting.
    let r2 = on.element_at(150.0, 45.0).expect("r2 hit");
    assert_eq!(r2.key(), Some("r2"));
    assert_eq!(r2.rect(), [0.0, 35.0, 160.0, 20.0]);
    assert_eq!(r2.local(), [150.0, 10.0]);
    let r1 = on.element_at(150.0, 25.0).expect("r1 clipped hit");
    assert_eq!(r1.key(), Some("r1"));
    assert_eq!(r1.rect(), [0.0, 15.0, 160.0, 20.0]);
    assert_eq!(r1.local(), [150.0, 10.0]);
    assert_eq!(on.element_at(150.0, 85.0).as_ref().and_then(|p| p.key()), Some("r4-clip-child"));
    assert_eq!(on.element_at(170.0, 85.0).as_ref().and_then(|p| p.key()), Some("vp"));
    assert_eq!(on.element_at(15.0, 45.0).as_ref().and_then(|p| p.key()), Some("r2-passive"));
    assert_eq!(on.element_at_with(15.0, 45.0, Pick::new().interactive(true)).as_ref().and_then(|p| p.key()), Some("r2"));
    assert_eq!(on.element_at(150.0, 100.0).as_ref().and_then(|p| p.key()), Some("r5"));

    // (c) Direct SpatialNode clip mutation without bumping hit_geom_gen/grid_seq refreshes PickGrid.
    on.core_mut().paint.spatial.nodes[1].clip[3] = 80.0;
    assert_eq!(on.element_at(150.0, 100.0).as_ref().and_then(|p| p.key()), Some("vp"));
    assert_eq!(on.core().hit.pick_grid_rebuilds(), 3);
    check_bit_exact(&on, "post-clip-mutation");
    assert_eq!(on.core().hit.pick_grid_rebuilds(), 3);

    // (d) Rotated node under active SpatialTree fails closed to linear scan without rebuilding PickGrid.
    with_spatial_nodes_enabled(false, || {
        off.update(|r, tx| {
            *r = true;
            tx.instant();
        });
        off.frame(1.0 / 60.0);
    });
    with_spatial_nodes_enabled(true, || {
        on.update(|r, tx| {
            *r = true;
            tx.instant();
        });
        on.frame(1.0 / 60.0);
    });
    assert!(on.core().paint.spatial.is_active());
    assert!(!on.core().paint.turn_scratch.is_empty());
    let rb_rot = on.core().hit.pick_grid_rebuilds();
    check_bit_exact(&on, "rotated-fail-closed");
    for &(x, y) in &probes {
        assert_point_parity(&off, &on, x, y, &format!("rotated ({x},{y})"));
    }
    assert_eq!(on.core().hit.pick_grid_rebuilds(), rb_rot);
}
