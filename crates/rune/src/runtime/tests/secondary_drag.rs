use std::cell::Cell;
use std::rc::Rc;

use super::*;
use crate::{PointerButton, Tx};
use crate::el::{Drag, Phase};

type DragRecord = (Phase, PointerButton, [f32; 2], [f32; 2], bool);

struct CanvasState {
    drags: Vec<DragRecord>,
    presses: Vec<PointerButton>,
    secondary_canvas: Vec<PointerPress>,
    secondary_child: Vec<PointerPress>,
    pan: crate::Live<[f32; 2]>,
    live_only: bool,
    modal_open: bool,
    modal_dismisses: u32,
    builds: Rc<Cell<u32>>,
}

impl Default for CanvasState {
    fn default() -> Self {
        Self {
            drags: Vec::new(),
            presses: Vec::new(),
            secondary_canvas: Vec::new(),
            secondary_child: Vec::new(),
            pan: crate::Live::new([0.0, 0.0]),
            live_only: false,
            modal_open: false,
            modal_dismisses: 0,
            builds: Rc::new(Cell::new(0)),
        }
    }
}

fn canvas_view(s: &CanvasState, _: &mut Cx<CanvasState>) -> El {
    s.builds.set(s.builds.get() + 1);
    let mut root = el().key("root").size(300.0, 200.0).child(
        el().key("canvas")
            .size(300.0, 200.0)
            .live_offset(&s.pan)
            .pointer_buttons([PointerButton::Secondary])
            .on_press(|s: &mut CanvasState, tx: &mut Tx| s.presses.push(tx.button()))
            .on_drag(|s: &mut CanvasState, d: &mut Drag, tx| {
                s.drags.push((d.phase, tx.button(), [d.x, d.y], [d.dx, d.dy], d.cancelled()));
                if s.live_only && tx.button() == PointerButton::Secondary {
                    s.pan.set([d.dx, d.dy]);
                    tx.live_only();
                }
            })
            .on_secondary_press(|s: &mut CanvasState, p, _| s.secondary_canvas.push(p))
            .focusable(true)
            .child(
                el().key("node")
                    .absolute(20.0, 20.0)
                    .size(80.0, 60.0)
                    .on_secondary_press(|s: &mut CanvasState, p, _| s.secondary_child.push(p)),
            ),
    );
    if s.modal_open {
        root = root.child(
            el().key("sheet")
                .absolute(180.0, 20.0)
                .size(100.0, 80.0)
                .modal(true, |s: &mut CanvasState| {
                    s.modal_open = false;
                    s.modal_dismisses += 1;
                }),
        );
    }
    root
}

#[test]
fn secondary_drag_delivers_down_move_up_with_secondary_button_and_live_only() {
    let builds = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        CanvasState { live_only: true, builds: builds.clone(), ..Default::default() },
        canvas_view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let builds_before = builds.get();

    rt.pointer_move(150.0, 100.0);
    rt.secondary_down(150.0, 100.0);
    assert!(rt.pressing(), "secondary drag holds pointer capture");
    assert_eq!(rt.secondary_claim(), "app", "web suppresses browser context menu during secondary drag");
    rt.frame(0.0);
    rt.pointer_move(190.0, 125.0);
    rt.frame(0.0);
    rt.secondary_up(210.0, 130.0);
    rt.frame(0.0);

    assert!(!rt.pressing());
    assert_eq!(builds.get(), builds_before, "live_only secondary drag rebuilds no view");
    assert_eq!(rt.state.pan.get(), [60.0, 30.0]);
    assert_eq!(rt.state.secondary_canvas.len(), 0, "right-drag suppresses on_secondary_press");
    assert_eq!(rt.state.presses.len(), 0, "right-drag never invokes on_press");
    assert!(rt.state.drags.len() >= 3, "expected Down, Move(s), Up: {:?}", rt.state.drags);
    assert_eq!(rt.state.drags[0].0, Phase::Down);
    assert_eq!(rt.state.drags[0].1, PointerButton::Secondary);
    assert_eq!(rt.state.drags[0].2, [150.0, 100.0]);
    assert_eq!(rt.state.drags[0].3, [0.0, 0.0]);
    assert!(rt.state.drags.iter().any(|d| d.0 == Phase::Move && d.1 == PointerButton::Secondary && d.3 == [40.0, 25.0]));
    let last = rt.state.drags.last().unwrap();
    assert_eq!(last.0, Phase::Up);
    assert_eq!(last.1, PointerButton::Secondary);
    assert_eq!(last.3, [60.0, 30.0]);
    assert!(!last.4);
}

#[test]
fn secondary_drag_reports_unzoomed_local_points_and_window_deltas() {
    let mut rt = Runtime::new(
        Vec::<(Phase, PointerButton, [f32; 2], [f32; 2])>::new(),
        |_, _| {
            el().key("world")
                .size(200.0, 200.0)
                .origin(0.0, 0.0)
                .scale(2.0)
                .pointer_buttons([PointerButton::Secondary])
                .on_drag(|s: &mut Vec<(Phase, PointerButton, [f32; 2], [f32; 2])>, d, tx| {
                    s.push((d.phase, tx.button(), [d.x, d.y], [d.dx, d.dy]));
                })
        },
        (400.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.secondary_down(100.0, 100.0);
    rt.pointer_move(140.0, 120.0);
    rt.secondary_up(140.0, 120.0);
    rt.frame(0.0);
    assert_eq!(rt.state.len(), 3);
    assert_eq!(rt.state[0], (Phase::Down, PointerButton::Secondary, [50.0, 50.0], [0.0, 0.0]));
    assert_eq!(rt.state[1], (Phase::Move, PointerButton::Secondary, [70.0, 60.0], [40.0, 20.0]));
    assert_eq!(rt.state[2], (Phase::Up, PointerButton::Secondary, [70.0, 60.0], [40.0, 20.0]));
}

#[test]
fn secondary_click_within_slop_opens_secondary_press_on_canvas_and_child_without_on_press() {
    let mut rt = Runtime::new(CanvasState::default(), canvas_view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Stationary right-click on the canvas itself.
    rt.secondary_down(150.0, 100.0);
    rt.secondary_up(150.0, 100.0);
    rt.frame(0.0);
    assert_eq!(rt.state.secondary_canvas, [PointerPress { x: 150.0, y: 100.0 }]);
    assert!(rt.state.presses.is_empty(), "secondary click must never invoke on_press");
    assert_eq!(
        rt.state.drags.iter().map(|d| (d.0, d.1)).collect::<Vec<_>>(),
        [(Phase::Down, PointerButton::Secondary), (Phase::Up, PointerButton::Secondary)],
    );

    // Right-click with movement right at CLICK_SLOP (4 pt) on the child node still opens child's menu.
    rt.state.drags.clear();
    rt.secondary_down(50.0, 50.0);
    rt.pointer_move(54.0, 54.0);
    rt.secondary_up(54.0, 54.0);
    rt.frame(0.0);
    assert_eq!(rt.state.secondary_child, [PointerPress { x: 54.0, y: 54.0 }]);
    assert_eq!(rt.state.secondary_canvas.len(), 1, "child took its own secondary press");
    assert!(rt.state.presses.is_empty());
}

#[test]
fn secondary_drag_past_slop_suppresses_secondary_press_even_when_returning_to_start() {
    let mut rt = Runtime::new(CanvasState::default(), canvas_view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Drag starting on child, moving past 4 pt, then returning back over child before release.
    rt.secondary_down(50.0, 50.0);
    rt.pointer_move(55.0, 50.0);
    rt.pointer_move(50.0, 50.0);
    rt.secondary_up(50.0, 50.0);
    rt.frame(0.0);
    assert!(rt.state.secondary_child.is_empty(), "child context menu suppressed after drag past slop");
    assert!(rt.state.secondary_canvas.is_empty(), "canvas context menu suppressed after drag past slop");
    assert_eq!(rt.state.drags.last().map(|d| (d.0, d.1)), Some((Phase::Up, PointerButton::Secondary)));

    // Direct jump on secondary_up without intermediate pointer_move also suppresses context menu.
    rt.secondary_down(150.0, 100.0);
    rt.secondary_up(170.0, 100.0);
    rt.frame(0.0);
    assert!(rt.state.secondary_canvas.is_empty(), "jump past slop on release suppresses context menu");
}

#[test]
fn non_opted_in_elements_keep_primary_only_drag_and_existing_secondary_press() {
    #[derive(Default)]
    struct Plain {
        drags: Vec<(Phase, PointerButton)>,
        secondary: u32,
    }
    fn view(_: &Plain, _: &mut Cx<Plain>) -> El {
        col().size(200.0, 200.0)
            .child(
                el().key("primary-only")
                    .size(200.0, 100.0)
                    .on_drag(|s: &mut Plain, d, tx| s.drags.push((d.phase, tx.button())))
                    .on_secondary_press(|s: &mut Plain, _, _| s.secondary += 1),
            )
            .child(
                el().key("middle-only")
                    .size(200.0, 100.0)
                    .pointer_buttons([PointerButton::Middle])
                    .on_drag(|s: &mut Plain, d, tx| s.drags.push((d.phase, tx.button())))
                    .on_secondary_press(|s: &mut Plain, _, _| s.secondary += 1),
            )
    }
    let mut rt = Runtime::new(Plain::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Secondary drag across primary-only element: never hits on_drag; release inside fires on_secondary_press.
    rt.secondary_down(20.0, 20.0);
    assert!(!rt.pressing(), "non-opted-in element does not start a press/drag capture");
    rt.pointer_move(80.0, 20.0);
    rt.secondary_up(80.0, 20.0);
    rt.frame(0.0);
    assert!(rt.state.drags.is_empty());
    assert_eq!(rt.state.secondary, 1);

    // Secondary drag across middle-only element: still never hits on_drag.
    rt.secondary_down(20.0, 120.0);
    rt.pointer_move(80.0, 120.0);
    rt.secondary_up(80.0, 120.0);
    rt.frame(0.0);
    assert!(rt.state.drags.is_empty());
    assert_eq!(rt.state.secondary, 2);

    // Primary drag on primary-only still works as before.
    rt.pointer_down(20.0, 20.0);
    rt.pointer_move(60.0, 20.0);
    rt.pointer_up(60.0, 20.0);
    rt.frame(0.0);
    assert_eq!(
        rt.state.drags,
        [(Phase::Down, PointerButton::Primary), (Phase::Move, PointerButton::Primary), (Phase::Up, PointerButton::Primary)],
    );
}

#[test]
fn secondary_drag_escape_cancel_delivers_cancelled_up_and_suppresses_menu() {
    let mut rt = Runtime::new(CanvasState::default(), canvas_view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.secondary_down(150.0, 100.0);
    rt.pointer_move(175.0, 100.0);
    rt.frame(0.0);
    rt.physical_key_input(
        crate::PhysicalInput::Key {
            key: crate::PhysicalKeyCode::Escape,
            mods: crate::Mods::default(),
            pressed: true,
            repeat: false,
            text: None,
            consumed_mods: Default::default(),
        },
        KeyEvent { key: crate::Key::Escape, mods: crate::Mods::default() },
        None,
    );
    rt.frame(0.0);
    let last = rt.state.drags.last().unwrap();
    assert_eq!((last.0, last.1, last.4), (Phase::Up, PointerButton::Secondary, true));
    let ups = rt.state.drags.iter().filter(|d| d.0 == Phase::Up).count();
    rt.secondary_up(175.0, 100.0);
    rt.frame(0.0);
    assert_eq!(rt.state.drags.iter().filter(|d| d.0 == Phase::Up).count(), ups, "release after cancel sends no second Up");
    assert!(rt.state.secondary_canvas.is_empty(), "release after Escape cancel opens no context menu");
}

#[test]
fn secondary_drag_respects_modals_inert_and_keyboard_context_menu() {
    let mut rt = Runtime::new(CanvasState { modal_open: true, ..Default::default() }, canvas_view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Outside active modal: dismisses modal, does not start secondary drag on canvas behind it.
    rt.secondary_down(40.0, 40.0);
    rt.pointer_move(80.0, 40.0);
    rt.secondary_up(80.0, 40.0);
    rt.frame(0.0);
    assert_eq!(rt.state.modal_dismisses, 1);
    assert!(rt.state.drags.is_empty(), "outside-modal secondary press must not start secondary drag behind modal");

    // Keyboard context menu (Shift+F10) still triggers on_secondary_press on focused opted-in canvas.
    rt.pointer_down(150.0, 100.0);
    rt.pointer_up(150.0, 100.0);
    rt.frame(0.0);
    rt.key(KeyEvent {
        key: crate::Key::Function(10),
        mods: crate::Mods { shift: true, ..Default::default() },
    });
    rt.frame(0.0);
    assert_eq!(rt.state.secondary_canvas.len(), 1, "Shift+F10 opens on_secondary_press on focused canvas");

    // Inert element with pointer_buttons([Secondary]) receives no secondary drag or secondary press.
    #[derive(Default)]
    struct InertState { drags: u32, secondary: u32 }
    let mut inert_rt = Runtime::new(
        InertState::default(),
        |_, _| {
            el().key("inert-canvas")
                .size(200.0, 200.0)
                .inert()
                .pointer_buttons([PointerButton::Secondary])
                .on_drag(|s: &mut InertState, _, _| s.drags += 1)
                .on_secondary_press(|s: &mut InertState, _, _| s.secondary += 1)
        },
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    inert_rt.frame(0.0);
    inert_rt.secondary_down(50.0, 50.0);
    inert_rt.pointer_move(90.0, 50.0);
    inert_rt.secondary_up(90.0, 50.0);
    inert_rt.frame(0.0);
    assert_eq!((inert_rt.state.drags, inert_rt.state.secondary), (0, 0));
}

#[test]
fn scripted_secondary_drag_reaches_on_drag_and_suppresses_secondary_press() {
    let mut rt = Runtime::new(CanvasState::default(), canvas_view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let script = crate::tooling::load_script(&serde_json::json!([
        {"t": 0.0, "type": "drag", "button": "secondary", "key": "canvas", "dx": 80, "dy": 20, "dur": 0.05}
    ]));
    let mut last_down = (0.0, 0.0);
    let mut drag_target = None;
    for ev in &script {
        let pt = crate::tooling::script_point(rt.core(), ev, last_down, &mut drag_target).unwrap();
        if matches!(ev.kind, crate::tooling::Kind::Down | crate::tooling::Kind::SecondaryDown | crate::tooling::Kind::ButtonDown(_)) {
            last_down = pt;
        }
        let (core, mut app) = rt.split_mut();
        crate::tooling::script_input(core, &mut app, &ev.kind, pt);
        rt.frame(1.0 / 120.0);
    }
    assert_eq!(rt.state.drags.first().map(|d| (d.0, d.1)), Some((Phase::Down, PointerButton::Secondary)));
    assert!(rt.state.drags.iter().any(|d| d.0 == Phase::Move && d.1 == PointerButton::Secondary));
    let last = rt.state.drags.last().unwrap();
    assert_eq!((last.0, last.1), (Phase::Up, PointerButton::Secondary));
    assert!((last.3[0] - 80.0).abs() < 1e-3 && (last.3[1] - 20.0).abs() < 1e-3, "got {:?}", last.3);
    assert!(rt.state.secondary_canvas.is_empty());
}

#[derive(Default)]
struct MultiClickState {
    drags: Vec<(Phase, PointerButton, u32, bool)>,
    double_presses: u32,
    secondary_presses: u32,
    presses: Vec<PointerButton>,
}

fn multi_click_view(_: &MultiClickState, _: &mut Cx<MultiClickState>) -> El {
    el().key("root")
        .size(300.0, 200.0)
        .child(
            el().key("canvas")
                .absolute(0.0, 0.0)
                .size(120.0, 100.0)
                .pointer_buttons([PointerButton::Secondary, PointerButton::Middle, PointerButton::Back])
                .on_press(|s: &mut MultiClickState, tx: &mut Tx| s.presses.push(tx.button()))
                .on_double_press(|s: &mut MultiClickState| s.double_presses += 1)
                .on_secondary_press(|s: &mut MultiClickState, _, _| s.secondary_presses += 1)
                .on_drag(|s: &mut MultiClickState, d: &mut Drag, tx| {
                    s.drags.push((d.phase, tx.button(), d.clicks, d.cancelled()));
                }),
        )
        .child(
            el().key("other")
                .absolute(140.0, 0.0)
                .size(120.0, 100.0)
                .pointer_buttons([PointerButton::Secondary, PointerButton::Middle])
                .on_drag(|s: &mut MultiClickState, d: &mut Drag, tx| {
                    s.drags.push((d.phase, tx.button(), d.clicks, d.cancelled()));
                }),
        )
        .child(
            el().key("primary-only")
                .absolute(0.0, 110.0)
                .size(120.0, 80.0)
                .on_secondary_press(|s: &mut MultiClickState, _, _| s.secondary_presses += 1)
                .on_drag(|s: &mut MultiClickState, d: &mut Drag, tx| {
                    s.drags.push((d.phase, tx.button(), d.clicks, d.cancelled()));
                }),
        )
}

fn click_button(rt: &mut Runtime<MultiClickState>, button: PointerButton, x: f32, y: f32, dt: f64) -> (u32, u32) {
    rt.state.drags.clear();
    match button {
        PointerButton::Primary => {
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
        }
        PointerButton::Secondary => {
            rt.secondary_down(x, y);
            rt.secondary_up(x, y);
        }
        other => {
            rt.button_down(x, y, other);
            rt.button_up(x, y, other);
        }
    }
    rt.frame(dt);
    assert_eq!(rt.state.drags.len(), 2, "expected Down + Up for {button:?}, got {:?}", rt.state.drags);
    assert_eq!(rt.state.drags[0].0, Phase::Down);
    assert_eq!(rt.state.drags[0].1, button);
    assert_eq!(rt.state.drags[1].0, Phase::Up);
    assert_eq!(rt.state.drags[1].1, button);
    (rt.state.drags[0].2, rt.state.drags[1].2)
}

#[test]
fn drag_clicks_counts_runs_for_primary_secondary_middle_and_back_with_expiry() {
    let mut rt = Runtime::new(MultiClickState::default(), multi_click_view, (300.0, 200.0), Env::new(true, 1.0));
    rt.double_click_interval = 0.3;
    rt.frame(0.0);

    for button in [
        PointerButton::Primary,
        PointerButton::Secondary,
        PointerButton::Middle,
        PointerButton::Back,
    ] {
        // Wait past interval so each button starts from a clean clock gap.
        rt.frame(1.0);
        // Single, double, triple, quadruple click chained within interval and <= 4 pt of prior press.
        assert_eq!(click_button(&mut rt, button, 20.0, 20.0, 0.2), (1, 1), "{button:?} click 1");
        assert_eq!(click_button(&mut rt, button, 24.0, 20.0, 0.2), (2, 2), "{button:?} click 2 at exact slop");
        assert_eq!(click_button(&mut rt, button, 28.0, 24.0, 0.2), (3, 3), "{button:?} click 3 chains from last");
        assert_eq!(click_button(&mut rt, button, 28.0, 24.0, 0.05), (4, 4), "{button:?} click 4");

        // Time expiry resets to 1.
        rt.frame(0.35);
        assert_eq!(click_button(&mut rt, button, 28.0, 24.0, 0.05), (1, 1), "{button:?} time expiry");

        // Distance expiry (> 4 pt on an axis) resets to 1.
        assert_eq!(click_button(&mut rt, button, 32.5, 24.0, 0.05), (1, 1), "{button:?} x slop expiry");
        assert_eq!(click_button(&mut rt, button, 32.5, 28.5, 0.05), (1, 1), "{button:?} y slop expiry");

        // Moving to another element resets to 1.
        assert_eq!(click_button(&mut rt, button, 32.5, 28.5, 0.05), (2, 2), "{button:?} double before switch");
        if button != PointerButton::Back {
            assert_eq!(click_button(&mut rt, button, 180.0, 20.0, 0.05), (1, 1), "{button:?} other element");
            assert_eq!(click_button(&mut rt, button, 32.5, 28.5, 0.05), (1, 1), "{button:?} back to canvas");
        }
    }

    // `on_double_press` stays strictly primary-only.
    assert!(rt.state.double_presses >= 1, "primary double press must still fire");
    rt.state.double_presses = 0;
    rt.frame(1.0);
    assert_eq!(click_button(&mut rt, PointerButton::Middle, 20.0, 20.0, 0.05), (1, 1));
    assert_eq!(click_button(&mut rt, PointerButton::Middle, 20.0, 20.0, 0.05), (2, 2));
    assert_eq!(click_button(&mut rt, PointerButton::Secondary, 20.0, 20.0, 0.05), (1, 1));
    assert_eq!(click_button(&mut rt, PointerButton::Secondary, 20.0, 20.0, 0.05), (2, 2));
    assert_eq!(rt.state.double_presses, 0, "non-primary double clicks must not fire on_double_press");
    assert!(rt.state.secondary_presses >= 2, "stationary secondary double-clicks keep firing on_secondary_press");
    assert!(!rt.state.presses.contains(&PointerButton::Secondary), "secondary clicks never invoke on_press");
}

#[test]
fn drag_clicks_resets_when_alternating_buttons_or_hitting_non_drag_targets() {
    let mut rt = Runtime::new(MultiClickState::default(), multi_click_view, (300.0, 200.0), Env::new(true, 1.0));
    rt.double_click_interval = 0.5;
    rt.frame(0.0);

    // Direct alternation on the same element always reports 1.
    assert_eq!(click_button(&mut rt, PointerButton::Primary, 30.0, 30.0, 0.05), (1, 1));
    assert_eq!(click_button(&mut rt, PointerButton::Secondary, 30.0, 30.0, 0.05), (1, 1));
    assert_eq!(click_button(&mut rt, PointerButton::Primary, 30.0, 30.0, 0.05), (1, 1));
    assert_eq!(click_button(&mut rt, PointerButton::Middle, 30.0, 30.0, 0.05), (1, 1));
    assert_eq!(click_button(&mut rt, PointerButton::Secondary, 30.0, 30.0, 0.05), (1, 1));
    assert_eq!(click_button(&mut rt, PointerButton::Middle, 30.0, 30.0, 0.05), (1, 1));
    assert_eq!(rt.state.double_presses, 0, "alternating buttons breaks pending primary double-press");

    // Multi-click run on one button resets cleanly when switching to another.
    assert_eq!(click_button(&mut rt, PointerButton::Middle, 30.0, 30.0, 0.05), (2, 2));
    assert_eq!(click_button(&mut rt, PointerButton::Secondary, 30.0, 30.0, 0.05), (1, 1));
    assert_eq!(click_button(&mut rt, PointerButton::Secondary, 30.0, 30.0, 0.05), (2, 2));
    assert_eq!(click_button(&mut rt, PointerButton::Primary, 30.0, 30.0, 0.05), (1, 1));
    assert_eq!(click_button(&mut rt, PointerButton::Primary, 30.0, 30.0, 0.05), (2, 2));

    // Intervening click on empty viewport space resets middle and secondary runs.
    rt.frame(1.0);
    assert_eq!(click_button(&mut rt, PointerButton::Middle, 30.0, 30.0, 0.05), (1, 1));
    rt.pointer_down(290.0, 190.0);
    rt.pointer_up(290.0, 190.0);
    rt.frame(0.05);
    assert_eq!(click_button(&mut rt, PointerButton::Middle, 30.0, 30.0, 0.05), (1, 1));

    // Intervening non-drag secondary/middle press on a primary-only element resets primary run.
    rt.frame(1.0);
    assert_eq!(click_button(&mut rt, PointerButton::Primary, 30.0, 140.0, 0.05), (1, 1));
    rt.secondary_down(30.0, 140.0);
    rt.secondary_up(30.0, 140.0);
    rt.frame(0.05);
    assert_eq!(click_button(&mut rt, PointerButton::Primary, 30.0, 140.0, 0.05), (1, 1));
    rt.button_down(30.0, 140.0, PointerButton::Middle);
    rt.button_up(30.0, 140.0, PointerButton::Middle);
    rt.frame(0.05);
    assert_eq!(click_button(&mut rt, PointerButton::Primary, 30.0, 140.0, 0.05), (1, 1));

    // Chorded press of another button while holding middle breaks the click run.
    rt.frame(1.0);
    rt.button_down(30.0, 30.0, PointerButton::Middle);
    rt.pointer_down(30.0, 30.0);
    rt.pointer_up(30.0, 30.0);
    rt.button_up(30.0, 30.0, PointerButton::Middle);
    rt.frame(0.05);
    assert_eq!(click_button(&mut rt, PointerButton::Middle, 30.0, 30.0, 0.05), (1, 1));

    // Touch long-press secondary reports clicks == 1 and breaks any prior mouse secondary run.
    rt.frame(1.0);
    assert_eq!(click_button(&mut rt, PointerButton::Secondary, 30.0, 30.0, 0.05), (1, 1));
    rt.state.drags.clear();
    rt.core_mut().secondary_down_touch(30.0, 30.0);
    rt.secondary_up(30.0, 30.0);
    rt.frame(0.05);
    assert!(rt.state.drags.iter().all(|d| d.2 == 1), "touch long-press secondary must report clicks == 1: {:?}", rt.state.drags);
    assert_eq!(click_button(&mut rt, PointerButton::Secondary, 30.0, 30.0, 0.05), (1, 1));
}

#[test]
fn drag_clicks_persists_across_down_move_up_and_resets_after_dragging_past_slop() {
    let mut rt = Runtime::new(MultiClickState::default(), multi_click_view, (300.0, 200.0), Env::new(true, 1.0));
    rt.double_click_interval = 0.5;
    rt.frame(0.0);

    for button in [PointerButton::Primary, PointerButton::Secondary, PointerButton::Middle] {
        rt.frame(1.0);
        // Click 1: stationary.
        assert_eq!(click_button(&mut rt, button, 20.0, 20.0, 0.05), (1, 1), "{button:?}");

        // Click 2: small jitter within CLICK_SLOP keeps clicks == 2 on Down/Move/Up AND keeps run alive.
        rt.state.drags.clear();
        rt.button_down(20.0, 20.0, button);
        rt.pointer_move(23.0, 22.0);
        rt.button_up(23.0, 22.0, button);
        rt.frame(0.05);
        assert_eq!(
            rt.state.drags,
            [
                (Phase::Down, button, 2, false),
                (Phase::Move, button, 2, false),
                (Phase::Up, button, 2, false),
            ],
            "{button:?} click 2 within slop"
        );

        // Click 3: drags past CLICK_SLOP — Down/Move/Up all report 3, secondary menu suppressed, next click resets to 1.
        rt.state.drags.clear();
        let sec_before = rt.state.secondary_presses;
        rt.button_down(23.0, 22.0, button);
        rt.pointer_move(40.0, 22.0);
        rt.pointer_move(60.0, 35.0);
        rt.button_up(60.0, 35.0, button);
        rt.frame(0.05);
        assert_eq!(
            rt.state.drags,
            [
                (Phase::Down, button, 3, false),
                (Phase::Move, button, 3, false),
                (Phase::Move, button, 3, false),
                (Phase::Up, button, 3, false),
            ],
            "{button:?} triple-click drag"
        );
        if button == PointerButton::Secondary {
            assert_eq!(rt.state.secondary_presses, sec_before, "secondary triple-click drag suppresses menu");
        }
        assert_eq!(click_button(&mut rt, button, 23.0, 22.0, 0.05), (1, 1), "{button:?} reset after drag past slop");

        // Escape cancel on a double-click drag preserves clicks == 2 on cancelled Phase::Up.
        rt.state.drags.clear();
        rt.button_down(23.0, 22.0, button);
        rt.pointer_move(50.0, 22.0);
        rt.frame(0.05);
        rt.physical_key_input(
            crate::PhysicalInput::Key {
                key: crate::PhysicalKeyCode::Escape,
                mods: crate::Mods::default(),
                pressed: true,
                repeat: false,
                text: None,
                consumed_mods: Default::default(),
            },
            KeyEvent { key: crate::Key::Escape, mods: crate::Mods::default() },
            None,
        );
        rt.frame(0.05);
        assert_eq!(rt.state.drags.first(), Some(&(Phase::Down, button, 2, false)));
        assert_eq!(rt.state.drags.last(), Some(&(Phase::Up, button, 2, true)));
        rt.button_up(50.0, 22.0, button);
        rt.frame(0.05);
    }
}
