//! Regression tests for touch hover suppression and touch modality on [`PointerEvent`],
//! [`Drag`], and double presses (`Tx::touch_tap`).

use std::cell::RefCell;
use std::rc::Rc;

use super::*;
use crate::{Key, KeyEvent, Mods, Phase, PointerButton, PointerEvent, ScrollSpec, SwipeEdge, col, el};

#[test]
fn fullscreen_viewer_touch_tap_toggles_controls_without_hover_move() {
    #[derive(Default)]
    struct Viewer {
        controls_visible: bool,
        local_moves: Vec<PointerEvent>,
        window_moves: usize,
        any_moves: Rc<RefCell<Vec<PointerEvent>>>,
        hovers: usize,
        hover_changes: Vec<bool>,
        presses: Vec<(bool, Option<bool>)>,
    }

    fn view(s: &Viewer, _: &mut Cx<Viewer>) -> El {
        let any_sink = s.any_moves.clone();
        el().key("outer")
            .size(200.0, 200.0)
            .on_pointer_move(|s: &mut Viewer, _| s.window_moves += 1)
            .child(
                el().key("mid")
                    .size(200.0, 200.0)
                    .on_pointer_move_any(move |p, _| any_sink.borrow_mut().push(p))
                    .child(
                        el().key("stage")
                            .size(200.0, 200.0)
                            .on_hover(|s: &mut Viewer| s.hovers += 1)
                            .on_hover_change(|s: &mut Viewer, on, _| s.hover_changes.push(on))
                            .on_pointer_move_local(|s: &mut Viewer, p, _| {
                                s.local_moves.push(p);
                                s.controls_visible = true;
                            })
                            .on_press(|s: &mut Viewer, tx: &mut Tx| {
                                s.presses.push((tx.touch_tap(), tx.press_point().map(|p| p.touch())));
                                s.controls_visible = !s.controls_visible;
                            }),
                    ),
            )
    }

    let mut rt = Runtime::new(Viewer::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Stationary touch tap reveals controls rather than hover-revealing then tap-hiding.
    rt.touch(1, TouchPhase::Started, 100.0, 100.0, 0.0);
    rt.touch(1, TouchPhase::Ended, 100.0, 100.0, 0.05);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.controls_visible, "first touch tap must reveal controls");
    assert!(rt.state.local_moves.is_empty(), "on_pointer_move_local saw {:?}", rt.state.local_moves);
    assert_eq!(rt.state.window_moves, 0, "on_pointer_move must not fire on touch tap");
    assert!(rt.state.any_moves.borrow().is_empty(), "on_pointer_move_any must not fire on touch tap");
    assert_eq!(rt.state.hovers, 0, "on_hover must not fire on touch tap");
    assert!(rt.state.hover_changes.is_empty(), "on_hover_change saw {:?}", rt.state.hover_changes);
    assert_eq!(rt.state.presses, vec![(true, Some(true))]);

    // Second touch tap with slight finger wobble (within TOUCH_SLOP) hides controls cleanly.
    rt.touch(2, TouchPhase::Started, 100.0, 100.0, 0.4);
    rt.frame(1.0 / 60.0); // frame while finger is held must also not fire hover
    rt.touch(2, TouchPhase::Moved, 103.0, 102.0, 0.42);
    rt.touch(2, TouchPhase::Ended, 103.0, 102.0, 0.45);
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.controls_visible, "second touch tap must hide controls");
    assert!(rt.state.local_moves.is_empty());
    assert_eq!(rt.state.window_moves, 0);
    assert!(rt.state.any_moves.borrow().is_empty());
    assert_eq!(rt.state.hovers, 0);
    assert!(rt.state.hover_changes.is_empty());
    assert_eq!(rt.state.presses, vec![(true, Some(true)), (true, Some(true))]);

    // A subsequent real mouse move resumes normal hover with touch() == false.
    rt.pointer_move(80.0, 80.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.controls_visible);
    assert_eq!(rt.state.local_moves.len(), 1);
    assert!(!rt.state.local_moves[0].touch());
    assert_eq!(rt.state.window_moves, 1);
    assert_eq!(rt.state.any_moves.borrow().len(), 1);
    assert!(!rt.state.any_moves.borrow()[0].touch());
    assert_eq!(rt.state.hovers, 1);
    assert_eq!(rt.state.hover_changes, vec![true]);
}

#[test]
fn touch_tap_ends_existing_mouse_hover_without_spurious_reenter_or_move() {
    #[derive(Default)]
    struct S {
        moves: Vec<bool>,
        hovers: usize,
        hover_changes: Vec<bool>,
        taps: usize,
    }

    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().key("card")
            .size(160.0, 80.0)
            .on_hover(|s: &mut S| s.hovers += 1)
            .on_hover_change(|s: &mut S, on, _| s.hover_changes.push(on))
            .on_pointer_move_local(|s: &mut S, p, _| s.moves.push(p.touch()))
            .on_press(|s: &mut S| s.taps += 1)
    }

    let mut rt = Runtime::new(S::default(), view, (200.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);

    rt.pointer_move(40.0, 40.0);
    rt.frame(0.0);
    assert_eq!(rt.state.moves, vec![false]);
    assert_eq!(rt.state.hovers, 1);
    assert_eq!(rt.state.hover_changes, vec![true]);

    // Tapping the hovered element at the exact same point ends the mouse hover cleanly.
    rt.state.moves.clear();
    rt.state.hover_changes.clear();
    rt.touch(1, TouchPhase::Started, 40.0, 40.0, 0.1);
    rt.touch(1, TouchPhase::Ended, 40.0, 40.0, 0.15);
    rt.frame(0.0);
    assert_eq!(rt.state.taps, 1);
    assert!(rt.state.moves.is_empty(), "touch tap must not emit pointer move: {:?}", rt.state.moves);
    assert_eq!(rt.state.hovers, 1, "touch tap must not re-fire on_hover");
    assert_eq!(rt.state.hover_changes, vec![false], "open mouse hover must leave once");

    // Moving the mouse afterward re-enters hover normally.
    rt.state.hover_changes.clear();
    rt.pointer_move(40.0, 40.0);
    rt.frame(0.0);
    assert_eq!(rt.state.moves, vec![false]);
    assert_eq!(rt.state.hovers, 2);
    assert_eq!(rt.state.hover_changes, vec![true]);
}

#[test]
fn touch_pan_cancel_modal_dismiss_and_hold_emit_no_hover_moves() {
    #[derive(Default)]
    struct S {
        show_modal: bool,
        moves: usize,
        hovers: usize,
        hover_changes: Vec<bool>,
        secondary_touch: Vec<bool>,
        dismisses: usize,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = el()
            .key("root")
            .size(200.0, 200.0)
            .on_pointer_move_local(|s: &mut S, _, _| s.moves += 1)
            .on_hover(|s: &mut S| s.hovers += 1)
            .on_hover_change(|s: &mut S, on, _| s.hover_changes.push(on))
            .child(
                col().key("list")
                    .size(200.0, 200.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .children((0..20).map(|i| {
                        el().key(format!("r{i}"))
                            .w_full()
                            .h(40.0)
                            .focusable(true)
                            .on_secondary_press_local(|s: &mut S, p, _| s.secondary_touch.push(p.touch()))
                    })),
            );
        if s.show_modal {
            root = root.child(
                el().key("modal")
                    .absolute(10.0, 10.0)
                    .size(60.0, 60.0)
                    .modal(true, |s: &mut S| {
                        s.dismisses += 1;
                        s.show_modal = false;
                    }),
            );
        }
        root
    }

    let mut rt = Runtime::new(S::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 1. Touch scroll pan emits no hover moves.
    rt.touch(1, TouchPhase::Started, 100.0, 150.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 100.0, 80.0, 0.02);
    rt.touch(1, TouchPhase::Ended, 100.0, 80.0, 0.05);
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.moves, rt.state.hovers), (0, 0));
    assert!(rt.state.hover_changes.is_empty());

    // 2. Cancelled touch emits no hover moves.
    rt.touch(2, TouchPhase::Started, 100.0, 100.0, 0.2);
    rt.touch(2, TouchPhase::Cancelled, 100.0, 100.0, 0.22);
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.moves, rt.state.hovers), (0, 0));
    assert!(rt.state.hover_changes.is_empty());

    // 3. Touch tap outside a modal (tap_focus == false) with slight wobble emits no hover moves.
    rt.update(|s, _| s.show_modal = true);
    rt.frame(0.0);
    rt.touch(3, TouchPhase::Started, 150.0, 150.0, 0.4);
    rt.touch(3, TouchPhase::Moved, 152.0, 151.0, 0.42);
    rt.touch(3, TouchPhase::Ended, 152.0, 151.0, 0.45);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.dismisses, 1);
    assert_eq!((rt.state.moves, rt.state.hovers), (0, 0));
    assert!(rt.state.hover_changes.is_empty());

    // 4. Touch long-press reports touch() == true on secondary press and emits no hover moves.
    rt.touch(4, TouchPhase::Started, 100.0, 20.0, 1.0);
    rt.frame(0.0);
    rt.frame(0.6);
    rt.touch(4, TouchPhase::Ended, 100.0, 20.0, 1.65);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.secondary_touch, vec![true]);
    assert_eq!((rt.state.moves, rt.state.hovers), (0, 0));
    assert!(rt.state.hover_changes.is_empty());

    // 5. Mouse secondary press and keyboard ContextMenu report touch() == false.
    rt.secondary_down(100.0, 20.0);
    rt.secondary_up(100.0, 20.0);
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("r0", true));
    rt.frame(0.0);
    rt.key(KeyEvent { key: Key::ContextMenu, mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!(rt.state.secondary_touch, vec![true, false, false]);
}

#[test]
fn double_press_sets_touch_tap_and_press_point_modality() {
    #[derive(Default)]
    struct S {
        events: Vec<(&'static str, bool, Option<bool>)>,
        moves: usize,
    }

    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().key("btn")
            .size(160.0, 80.0)
            .on_pointer_move_local(|s: &mut S, _, _| s.moves += 1)
            .on_press(|s: &mut S, tx: &mut Tx| {
                s.events.push(("press", tx.touch_tap(), tx.press_point().map(|p| p.touch())));
            })
            .on_double_press(|s: &mut S, tx: &mut crate::Tx| {
                s.events.push(("double", tx.touch_tap(), tx.press_point().map(|p| p.touch())));
            })
    }

    let mut rt = Runtime::new(S::default(), view, (200.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Two rapid touch taps -> touch_tap() == true and press_point().touch() == true on both press and double press.
    rt.touch(1, TouchPhase::Started, 50.0, 40.0, 0.0);
    rt.touch(1, TouchPhase::Ended, 50.0, 40.0, 0.02);
    rt.frame(0.05);
    rt.touch(2, TouchPhase::Started, 50.0, 40.0, 0.08);
    rt.touch(2, TouchPhase::Ended, 50.0, 40.0, 0.10);
    rt.frame(0.05);
    assert_eq!(rt.state.moves, 0, "touch double tap must not emit pointer moves");
    assert_eq!(
        rt.state.events,
        vec![
            ("press", true, Some(true)),
            ("press", true, Some(true)),
            ("double", true, Some(true)),
        ],
    );

    // Wait past double-click interval, then mouse double click -> touch_tap() == false and press_point().touch() == false.
    rt.frame(1.0);
    rt.state.events.clear();
    rt.pointer_down(50.0, 40.0);
    rt.pointer_up(50.0, 40.0);
    rt.frame(0.05);
    rt.pointer_down(50.0, 40.0);
    rt.pointer_up(50.0, 40.0);
    rt.frame(0.05);
    assert_eq!(
        rt.state.events,
        vec![
            ("press", false, Some(false)),
            ("press", false, Some(false)),
            ("double", false, Some(false)),
        ],
    );
}

#[test]
fn drag_and_drag_moves_report_touch_modality_including_cancel_and_escape() {
    #[derive(Default)]
    struct S {
        drags: Vec<(Phase, bool, bool, bool)>, // (phase, touch, cancelled, escaped)
        moves: Vec<(bool, bool)>,              // (touch, pressing)
        any_press: Vec<(PointerButton, bool)>,
        hovers: usize,
        hover_changes: Vec<bool>,
    }

    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().key("pad")
            .size(200.0, 120.0)
            .on_any_press(|s: &mut S, btn, p, _| s.any_press.push((btn, p.touch())))
            .on_hover(|s: &mut S| s.hovers += 1)
            .on_hover_change(|s: &mut S, on, _| s.hover_changes.push(on))
            .on_pointer_move_local(|s: &mut S, p, _| s.moves.push((p.touch(), p.pressing)))
            .on_drag(|s: &mut S, d: &mut Drag, _| {
                s.drags.push((d.phase, d.touch(), d.cancelled(), d.escaped()));
            })
    }

    let mut rt = Runtime::new(S::default(), view, (200.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 1. Completed touch drag: Down, Move, Up all have touch() == true; no move on Started.
    rt.touch(1, TouchPhase::Started, 20.0, 40.0, 0.0);
    rt.frame(0.0);
    assert_eq!(rt.state.drags, vec![(Phase::Down, true, false, false)]);
    assert!(rt.state.moves.is_empty(), "Started must not emit synthetic move");
    assert_eq!(rt.state.any_press, vec![(PointerButton::Primary, true)]);

    rt.touch(1, TouchPhase::Moved, 70.0, 40.0, 0.02);
    rt.touch(1, TouchPhase::Ended, 90.0, 40.0, 0.04);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.drags.len() >= 3);
    assert!(rt.state.drags.iter().all(|&(_, touch, _, _)| touch), "all touch drag phases must report touch: {:?}", rt.state.drags);
    assert_eq!(rt.state.drags.last(), Some(&(Phase::Up, true, false, false)));
    assert!(!rt.state.moves.is_empty(), "active touch drag moves still reach on_pointer_move_local");
    assert!(rt.state.moves.iter().all(|&(touch, pressing)| touch && pressing), "touch drag moves: {:?}", rt.state.moves);
    assert_eq!(rt.state.hovers, 0);
    assert!(rt.state.hover_changes.is_empty());

    // 2. Cancelled touch drag (TouchPhase::Cancelled) preserves touch() == true.
    rt.state.drags.clear();
    rt.touch(2, TouchPhase::Started, 20.0, 40.0, 0.2);
    rt.touch(2, TouchPhase::Moved, 60.0, 40.0, 0.22);
    rt.touch(2, TouchPhase::Cancelled, 60.0, 40.0, 0.24);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.drags.last(), Some(&(Phase::Up, true, true, false)));

    // 3. Escape-cancelled touch drag preserves touch() == true alongside escaped() == true.
    rt.state.drags.clear();
    rt.touch(3, TouchPhase::Started, 20.0, 40.0, 0.4);
    rt.touch(3, TouchPhase::Moved, 60.0, 40.0, 0.42);
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.drags.last(), Some(&(Phase::Up, true, true, true)));
    rt.touch(3, TouchPhase::Ended, 60.0, 40.0, 0.45);
    rt.frame(1.0 / 60.0);

    // 4. Mouse drag on the same element reports touch() == false on every phase and move.
    rt.state.drags.clear();
    rt.state.moves.clear();
    rt.state.any_press.clear();
    rt.pointer_move(20.0, 40.0);
    rt.pointer_down(20.0, 40.0);
    rt.pointer_move(70.0, 40.0);
    rt.pointer_up(70.0, 40.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.drags.len() >= 3);
    assert!(rt.state.drags.iter().all(|&(_, touch, _, _)| !touch), "mouse drag phases: {:?}", rt.state.drags);
    assert!(rt.state.moves.iter().all(|&(touch, _)| !touch), "mouse moves: {:?}", rt.state.moves);
    assert_eq!(rt.state.any_press, vec![(PointerButton::Primary, false)]);
}

#[test]
fn edge_drag_and_claimed_drag_axis_report_correct_touch_modality() {
    #[derive(Default)]
    struct S {
        edge: Vec<(Phase, bool, bool)>,    // (phase, touch, cancelled)
        claimed: Vec<(Phase, bool)>,       // (phase, touch)
    }

    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().key("root")
            .size(200.0, 200.0)
            .on_edge_drag(SwipeEdge::Left, 20.0, |s: &mut S, d: &mut Drag, _| {
                s.edge.push((d.phase, d.touch(), d.cancelled()));
            })
            .child(
                el().key("strip")
                    .absolute(40.0, 0.0)
                    .size(160.0, 200.0)
                    .claims_drag_axis(true)
                    .on_drag(|s: &mut S, d: &mut Drag, _| {
                        s.claimed.push((d.phase, d.touch()));
                    })
                    .child(el().key("item").size(160.0, 200.0).on_press(|_: &mut S| {})),
            )
    }

    let mut rt = Runtime::new(S::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Edge drag (always touch) reports touch() == true across Down, Move, Up.
    rt.touch(1, TouchPhase::Started, 5.0, 100.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 40.0, 100.0, 0.02);
    rt.touch(1, TouchPhase::Ended, 60.0, 100.0, 0.04);
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.edge,
        vec![
            (Phase::Down, true, false),
            (Phase::Move, true, false),
            (Phase::Up, true, false),
        ],
    );

    // Cancelled edge drag also reports touch() == true.
    rt.state.edge.clear();
    rt.touch(2, TouchPhase::Started, 5.0, 100.0, 0.1);
    rt.touch(2, TouchPhase::Moved, 40.0, 100.0, 0.12);
    rt.touch(2, TouchPhase::Cancelled, 40.0, 100.0, 0.14);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.edge.last(), Some(&(Phase::Up, true, true)));

    // Touch press claimed by ancestor claims_drag_axis reports touch() == true.
    rt.touch(3, TouchPhase::Started, 80.0, 100.0, 0.2);
    rt.touch(3, TouchPhase::Moved, 130.0, 100.0, 0.22);
    rt.touch(3, TouchPhase::Ended, 130.0, 100.0, 0.24);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.claimed.len() >= 3);
    assert!(rt.state.claimed.iter().all(|&(_, touch)| touch), "touch claimed drag: {:?}", rt.state.claimed);

    // Mouse press claimed by ancestor claims_drag_axis reports touch() == false.
    rt.state.claimed.clear();
    rt.pointer_move(80.0, 100.0);
    rt.pointer_down(80.0, 100.0);
    rt.pointer_move(130.0, 100.0);
    rt.pointer_up(130.0, 100.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.claimed.len() >= 3);
    assert!(rt.state.claimed.iter().all(|&(_, touch)| !touch), "mouse claimed drag: {:?}", rt.state.claimed);
}

#[test]
fn pointer_event_default_is_non_touch_and_sizes_stay_within_budget() {
    assert!(!PointerEvent::default().touch());
    assert_eq!(std::mem::size_of::<El>(), 192);
    assert!(std::mem::size_of::<Tx>() <= 400);
}
