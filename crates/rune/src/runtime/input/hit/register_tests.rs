//! Regression tests for overlay native input region collection in `register_node_hits`.

#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use crate::{Color, Cx, El, Env, Runtime, TextStyle, Transition, col, el, memo, text};

#[test]
fn whole_window_modal_keeps_overlay_hit_region_and_in_window_isolation() {
    struct State {
        open: bool,
        panel_clicks: u32,
        dlg_clicks: u32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .key("panel")
            .w_full()
            .h_full()
            .hit()
            .on_press(|s: &mut State| s.panel_clicks += 1)
            .children(s.open.then(|| {
                el().key("dlg")
                    .w(100.0)
                    .h(50.0)
                    .fill(Color::BLACK)
                    .transition(Transition::none())
                    .on_press(|s: &mut State| s.dlg_clicks += 1)
                    .modal(true, |s: &mut State| s.open = false)
            }))
    }

    let mut rt = Runtime::new(
        State { open: false, panel_clicks: 0, dlg_clicks: 0 },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.host.native_overlay = true;
    rt.frame(0.0);

    let panel_id = rt
        .core()
        .tree
        .iter_nodes()
        .find(|n| n.key.as_deref() == Some("panel"))
        .unwrap()
        .id;
    assert_eq!(rt.hit_regions(), &[[0.0, 0.0, 400.0, 300.0]]);
    assert!(rt.core().hit.hits.iter().any(|(id, _)| *id == panel_id));

    // Opening a whole-window modal blocks in-window hits on the background panel,
    // but keeps the panel's native overlay `.hit()` region intact so the compositor
    // still routes clicks to the modal and to click-outside dismissal.
    rt.update(|s, tx| {
        s.open = true;
        tx.instant();
    });
    rt.frame(0.0);

    let dlg_id = rt
        .core()
        .tree
        .iter_nodes()
        .find(|n| n.key.as_deref() == Some("dlg"))
        .unwrap()
        .id;
    assert_eq!(
        rt.hit_regions(),
        &[[0.0, 0.0, 400.0, 300.0]],
        "whole-window modal must not empty the overlay's native input region",
    );
    assert!(
        !rt.core().hit.hits.iter().any(|(id, _)| *id == panel_id),
        "modal-blocked background panel must still be excluded from in-window hits",
    );
    assert!(
        rt.core().hit.hits.iter().any(|(id, _)| *id == dlg_id),
        "modal controls remain in-window hit targets",
    );

    // Clicking inside the modal hits the dialog without touching the background panel.
    rt.pointer_move(50.0, 25.0);
    rt.pointer_down(50.0, 25.0);
    rt.pointer_up(50.0, 25.0);
    rt.frame(0.0);
    assert!(rt.state.open);
    assert_eq!(rt.state.dlg_clicks, 1);
    assert_eq!(rt.state.panel_clicks, 0);

    // Clicking outside the modal (inside the `.hit()` panel) dismisses the modal and
    // swallows the press so the background panel's `on_press` does not fire.
    rt.pointer_move(250.0, 150.0);
    rt.pointer_down(250.0, 150.0);
    rt.pointer_up(250.0, 150.0);
    rt.frame(0.0);
    assert!(!rt.state.open, "click-outside over the panel must dismiss the modal");
    assert_eq!(rt.state.panel_clicks, 0, "dismiss click must not leak to background panel");
    assert_eq!(rt.hit_regions(), &[[0.0, 0.0, 400.0, 300.0]]);

    // Once dismissed, clicks reach the background panel again.
    rt.pointer_down(250.0, 150.0);
    rt.pointer_up(250.0, 150.0);
    rt.frame(0.0);
    assert_eq!(rt.state.panel_clicks, 1);
}

#[test]
fn modal_keeps_exact_widget_hit_rects_and_honors_inert_opacity_and_exit_gates() {
    struct State {
        modal_open: bool,
        show_chip: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = el()
            .key("root")
            .w_full()
            .h_full()
            .child(el().key("dock").absolute(10.0, 20.0).size(120.0, 40.0).hit())
            .child(el().key("inert-self").absolute(150.0, 20.0).size(60.0, 40.0).hit().inert())
            .child(
                el().key("inert-wrap")
                    .absolute(220.0, 20.0)
                    .size(60.0, 40.0)
                    .inert()
                    .child(el().key("inert-child").size(60.0, 40.0).hit()),
            )
            .child(el().key("hidden-alpha").absolute(10.0, 80.0).size(80.0, 30.0).opacity(0.0).hit());
        if s.show_chip {
            root = root.child(
                el().key("chip")
                    .absolute(200.0, 100.0)
                    .size(50.0, 25.0)
                    .transition(Transition::opacity())
                    .hit(),
            );
        }
        if s.modal_open {
            root = root.child(
                el().key("dlg")
                    .absolute(20.0, 25.0)
                    .size(80.0, 30.0)
                    .fill(Color::BLACK)
                    .transition(Transition::none())
                    .on_press(|_: &mut State| {})
                    .modal(true, |s: &mut State| s.modal_open = false),
            );
        }
        root
    }

    let mut rt = Runtime::new(
        State { modal_open: false, show_chip: true },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.host.native_overlay = true;
    rt.frame(0.0);

    // Without a modal, only live non-inert visible `.hit()` widgets emit native rects.
    assert_eq!(
        rt.hit_regions(),
        &[[10.0, 20.0, 130.0, 60.0], [200.0, 100.0, 250.0, 125.0]],
    );

    // With a whole-window modal open, exact per-widget `.hit()` rects stay unchanged,
    // while `El::inert()` and transparent `.hit()` nodes stay excluded.
    rt.update(|s, tx| {
        s.modal_open = true;
        tx.instant();
    });
    rt.frame(0.0);
    assert_eq!(
        rt.hit_regions(),
        &[[10.0, 20.0, 130.0, 60.0], [200.0, 100.0, 250.0, 125.0]],
    );

    // Removing a `.hit()` widget while the modal is open makes it exit and immediately
    // releases its native input rect while keeping the remaining live widget's rect.
    rt.update(|s, _| s.show_chip = false);
    rt.frame(0.0);
    assert_eq!(rt.hit_regions(), &[[10.0, 20.0, 130.0, 60.0]]);
}

#[test]
fn paint_keep_matches_fresh_for_hit_panel_across_modal_lifecycle() {
    struct State {
        open: bool,
        tick: u32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let panel = memo("panel", 0u32, || {
            col()
                .key("panel")
                .w_full()
                .h_full()
                .hit()
                .on_press(|_: &mut State| {})
                .child(el().key("bg-box").size(120.0, 40.0).fill(Color::BLACK))
        });
        let mut root = col().key("root").w_full().h_full().child(panel);
        if s.open {
            root = root.child(
                col()
                    .key("dlg")
                    .absolute(30.0, 20.0)
                    .size(160.0, 90.0)
                    .fill(Color::BLACK)
                    .transition(Transition::none())
                    .modal(true, |s: &mut State| s.open = false)
                    .child(
                        text(format!("tick {}", s.tick))
                            .key("lbl")
                            .font(TextStyle::new(12.0, 400.0)),
                    ),
            );
        }
        root
    }

    let make = || {
        let mut rt = Runtime::new(
            State { open: false, tick: 0 },
            view,
            (360.0, 240.0),
            Env::new(true, 1.0),
        );
        rt.host.native_overlay = true;
        rt
    };
    let mut rt_dbg = make();
    let mut rt_copy = make();
    let mut rt_fresh = make();
    rt_dbg.set_paint_keep_strict(true);
    rt_copy.core_mut().paint.keep.or_insert().force_copy = true;

    let step = |dbg: &mut Runtime<State>,
                copy: &mut Runtime<State>,
                fresh: &mut Runtime<State>,
                label: &str| {
        dbg.frame(1.0 / 60.0);
        copy.frame(1.0 / 60.0);
        fresh.core_mut().paint.keep.or_insert().off_once = true;
        fresh.frame(1.0 / 60.0);
        assert_eq!(dbg.paint_keep_mismatches(), 0, "{label}: strict keep_check mismatch");
        assert_eq!(copy.core().hit.hits, fresh.core().hit.hits, "{label}: hits differ");
        assert_eq!(
            copy.core().hit.overlay_hits,
            fresh.core().hit.overlay_hits,
            "{label}: overlay_hits differ",
        );
    };

    step(&mut rt_dbg, &mut rt_copy, &mut rt_fresh, "closed-0");
    assert_eq!(rt_copy.hit_regions(), &[[0.0, 0.0, 360.0, 240.0]]);

    for rt in [&mut rt_dbg, &mut rt_copy, &mut rt_fresh] {
        rt.update(|s, tx| {
            s.open = true;
            tx.instant();
        });
    }
    step(&mut rt_dbg, &mut rt_copy, &mut rt_fresh, "modal-open");
    assert_eq!(rt_copy.hit_regions(), &[[0.0, 0.0, 360.0, 240.0]]);

    for k in 1..=3 {
        for rt in [&mut rt_dbg, &mut rt_copy, &mut rt_fresh] {
            rt.update(|s, tx| {
                s.tick = k;
                tx.instant();
            });
        }
        step(&mut rt_dbg, &mut rt_copy, &mut rt_fresh, "modal-edit");
        assert_eq!(rt_copy.hit_regions(), &[[0.0, 0.0, 360.0, 240.0]]);
        assert!(
            rt_copy.core().paint.keep.or_init().last_kept >= 2,
            "unchanged memoized .hit() panel should be copied while modal updates",
        );
    }

    for rt in [&mut rt_dbg, &mut rt_copy, &mut rt_fresh] {
        rt.update(|s, tx| {
            s.open = false;
            tx.instant();
        });
    }
    step(&mut rt_dbg, &mut rt_copy, &mut rt_fresh, "modal-close");
    assert_eq!(rt_copy.hit_regions(), &[[0.0, 0.0, 360.0, 240.0]]);
}

#[test]
fn virtual_rows_drag_and_pick_stay_aligned_past_scene_origin_and_rebase() {
    use crate::{Drag, GrowthSpec, Phase, Pick, ScrollSpec, Tx, row};

    #[derive(Default)]
    struct State {
        count: usize,
        with_growth: bool,
        events: Vec<(Phase, f32, f32)>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut rows = col().key("rows").w_full();
        if s.with_growth {
            rows = rows.growth(GrowthSpec::default());
        }
        let rows = rows
            .virtual_rows_key_with(
                s.count,
                32.0,
                |_: &State, i, emit| {
                    let k = format!("r{i}");
                    emit(&k);
                },
                |_: &State, i| row().h(32.0).w_full().child(text(format!("row {i}"))),
            )
            .on_drag(|s: &mut State, d: &mut Drag, _: &mut Tx| {
                s.events.push((d.phase, d.start_y, d.y));
            });
        col()
            .key("scroll")
            .w_full()
            .h_full()
            .scroll(ScrollSpec { stick_bottom: false })
            .child(rows)
    }

    for with_growth in [false, true] {
        for (count, depths) in [
            (500usize, &[0.0f64, 4_500.0, 8_000.0, 12_500.0][..]),
            (10_000usize, &[8_000.0, 200_000.0][..]),
            (20_000usize, &[200_000.0][..]),
        ] {
            let mut rt = Runtime::new(
                State { count, with_growth, events: Vec::new() },
                view,
                (400.0, 400.0),
                Env::new(true, 1.0),
            );
            rt.frame(0.0);
            for &depth in depths {
                rt.update(move |s, tx| {
                    s.events.clear();
                    tx.scroll_to_instant_f64("scroll", 0.0, depth);
                });
                for _ in 0..4 {
                    rt.frame(1.0 / 60.0);
                }
                let idx = rt.core().tree.selects_index("rows").expect("rows mounted");
                if depth >= 8_000.0 {
                    assert!(
                        rt.core().virtual_growth_origin(idx) >= 4_096.0,
                        "growth={with_growth} count={count} depth={depth}: expected stepped scene origin",
                    );
                }
                if count == 20_000 && depth == 200_000.0 {
                    let v = &rt.core().commit.virtuals["scroll/rows"];
                    assert!(
                        v.layout_origin > 0.0 && v.tail_omitted > 0.0,
                        "growth={with_growth}: expected both ends rebased at {depth}",
                    );
                }

                let picked = rt
                    .element_at_with(200.0, 100.0, Pick::new().interactive(true))
                    .unwrap_or_else(|| {
                        panic!("growth={with_growth} count={count} depth={depth}: expected rows pick")
                    });
                assert_eq!(picked.key(), Some("rows"));
                let want_start = (depth + 100.0) as f32;
                let want_end = (depth + 160.0) as f32;
                assert!(
                    (picked.local()[1] - want_start).abs() < 1.0,
                    "growth={with_growth} count={count} depth={depth}: picked local y {}, want {want_start}",
                    picked.local()[1],
                );

                rt.pointer_move(200.0, 100.0);
                rt.pointer_down(200.0, 100.0);
                rt.frame(1.0 / 60.0);
                rt.pointer_move(200.0, 160.0);
                rt.frame(1.0 / 60.0);
                rt.pointer_up(200.0, 160.0);
                rt.frame(1.0 / 60.0);

                let evs = &rt.state.events;
                assert_eq!(
                    evs.len(),
                    3,
                    "growth={with_growth} count={count} depth={depth}: expected Down/Move/Up, got {evs:?}",
                );
                assert_eq!((evs[0].0, evs[1].0, evs[2].0), (Phase::Down, Phase::Move, Phase::Up));
                for &(phase, sy, y) in evs {
                    let want_y = if phase == Phase::Down { want_start } else { want_end };
                    assert!(
                        (sy - want_start).abs() < 1.0 && (y - want_y).abs() < 1.0,
                        "growth={with_growth} count={count} depth={depth} {phase:?}: got ({sy}, {y}), want ({want_start}, {want_y})",
                    );
                }
            }
        }
    }
}

#[test]
fn virtual_rows_drag_coords_follow_mid_drag_scene_origin_step() {
    use crate::{Drag, Phase, ScrollSpec, Tx, row};

    fn view(_: &Vec<(Phase, f32, f32)>, _: &mut Cx<Vec<(Phase, f32, f32)>>) -> El {
        let rows = col()
            .key("rows")
            .w_full()
            .virtual_rows_key_with(
                1_000,
                32.0,
                |_: &Vec<(Phase, f32, f32)>, i, emit| {
                    let k = format!("r{i}");
                    emit(&k);
                },
                |_: &Vec<(Phase, f32, f32)>, i| row().h(32.0).w_full().child(text(format!("row {i}"))),
            )
            .on_drag(|evs: &mut Vec<(Phase, f32, f32)>, d: &mut Drag, _: &mut Tx| {
                evs.push((d.phase, d.start_y, d.y));
            });
        col()
            .key("scroll")
            .w_full()
            .h_full()
            .scroll(ScrollSpec { stick_bottom: false })
            .child(rows)
    }

    let mut rt = Runtime::new(Vec::new(), view, (400.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_to_instant_f64("scroll", 0.0, 3_900.0));
    for _ in 0..4 {
        rt.frame(1.0 / 60.0);
    }
    rt.pointer_move(200.0, 100.0);
    rt.pointer_down(200.0, 100.0);
    rt.frame(1.0 / 60.0);

    rt.update(|_, tx| tx.scroll_to_instant_f64("scroll", 0.0, 8_500.0));
    for _ in 0..4 {
        rt.frame(1.0 / 60.0);
    }
    rt.pointer_move(200.0, 150.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(200.0, 150.0);
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.len(), 3, "unexpected events: {:?}", rt.state);
    assert!((rt.state[0].1 - 4_000.0).abs() < 1.0 && (rt.state[0].2 - 4_000.0).abs() < 1.0);
    for &(_, sy, y) in &rt.state[1..] {
        assert!(
            (sy - 4_000.0).abs() < 1.0 && (y - 8_650.0).abs() < 1.0,
            "expected (4000, 8650), got ({sy}, {y})",
        );
    }
}

#[test]
fn virtual_rows_hit_rect_does_not_overshoot_trailing_footer() {
    use crate::{Drag, GrowthSpec, Pick, ScrollSpec, Tx, row};

    fn view(with_growth: &bool, _: &mut Cx<bool>) -> El {
        let mut rows = col().key("rows").w_full();
        if *with_growth {
            rows = rows.growth(GrowthSpec::default());
        }
        let rows = rows
            .virtual_rows_key_with(
                300,
                32.0,
                |_: &bool, i, emit| {
                    let k = format!("r{i}");
                    emit(&k);
                },
                |_: &bool, i| row().h(32.0).w_full().child(text(format!("row {i}"))),
            )
            .on_drag(|_: &mut bool, _: &mut Drag, _: &mut Tx| {});
        col()
            .key("scroll")
            .w_full()
            .h_full()
            .scroll(ScrollSpec { stick_bottom: false })
            .child(rows)
            .child(el().key("footer").w_full().h(400.0))
    }

    for with_growth in [false, true] {
        let mut rt = Runtime::new(with_growth, view, (400.0, 400.0), Env::new(true, 1.0));
        rt.frame(0.0);
        // 300 * 32 = 9,600 pt list, so at scroll_y = 9,400 the list ends at y = 200 and the
        // non-interactive footer fills y = 200..400.
        rt.update(|_, tx| tx.scroll_to_instant_f64("scroll", 0.0, 9_400.0));
        for _ in 0..4 {
            rt.frame(1.0 / 60.0);
        }
        assert_eq!(
            rt.element_at_with(200.0, 100.0, Pick::new().interactive(true))
                .as_ref()
                .and_then(|p| p.key()),
            Some("rows"),
            "growth={with_growth}: expected rows hit above footer",
        );
        assert_ne!(
            rt.element_at_with(200.0, 300.0, Pick::new().interactive(true))
                .as_ref()
                .and_then(|p| p.key()),
            Some("rows"),
            "growth={with_growth}: virtual list hit rect must not overshoot past its bottom edge by scene_origin",
        );
    }
}
