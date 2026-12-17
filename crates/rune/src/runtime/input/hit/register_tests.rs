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
        .nodes
        .iter()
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
        .nodes
        .iter()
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