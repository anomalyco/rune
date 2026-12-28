//! Regression tests for scoped pointer movement during `Tx::press_in` and `Tx::drag_in`.

use std::rc::Rc;

use rune::{Cx, Drag, El, Env, Runtime, Tx, el};

#[derive(Default)]
struct DragLog {
    events: Vec<String>,
}

fn drag_view(_: &DragLog, _: &mut Cx<DragLog>) -> El {
    el().key("tile")
        .size(200.0, 200.0)
        .on_pointer_move_local(|s: &mut DragLog, p, _| {
            s.events.push(format!("move {} {} {}", p.x, p.y, p.pressing));
        })
        .on_drag(|s: &mut DragLog, d: &mut Drag, _: &mut Tx| {
            s.events.push(format!("{:?}", d.phase));
        })
}

fn run_drag(real: bool) -> Vec<String> {
    let mut rt = Runtime::new(DragLog::default(), drag_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    if real {
        rt.pointer_move(10.0, 20.0);
        rt.pointer_down(10.0, 20.0);
        rt.pointer_move(40.0, 25.0);
        rt.pointer_up(40.0, 25.0);
    } else {
        rt.update(|_, tx| tx.drag_in("tile", [10.0, 20.0], [40.0, 25.0]));
    }
    rt.frame(1.0 / 60.0);
    rt.state.events
}

#[test]
fn drag_in_moves_pointer_in_the_same_order_as_a_real_drag() {
    assert_eq!(run_drag(false), run_drag(true));
}

#[derive(Default)]
struct CanvasState {
    moves: Vec<(f32, f32, bool, Option<String>)>,
    presses: Vec<Option<String>>,
    hovered_after: Option<String>,
    focused_after: Option<String>,
}

fn canvas_view(_: &CanvasState, _: &mut Cx<CanvasState>) -> El {
    el().key("root")
        .size(300.0, 200.0)
        .child(
            el().key("canvas")
                .size(160.0, 160.0)
                .absolute(0.0, 0.0)
                .on_pointer_move_local(|s: &mut CanvasState, p, tx| {
                    s.moves.push((p.x, p.y, p.pressing, tx.input_tag().map(str::to_owned)));
                })
                .child(
                    el().key("pad")
                        .size(40.0, 40.0)
                        .absolute(100.0, 100.0)
                        .on_press(|s: &mut CanvasState, tx: &mut Tx| {
                            s.presses.push(tx.input_tag().map(str::to_owned));
                        }),
                ),
        )
        .child(
            el().key("outside")
                .size(80.0, 80.0)
                .absolute(200.0, 0.0)
                .focusable(true)
                .on_press(|_: &mut CanvasState, _: &mut Tx| {}),
        )
}

#[test]
fn press_in_and_drag_in_drive_move_only_elements_with_tags_and_preserve_user_state() {
    let mut rt =
        Runtime::new(CanvasState::default(), canvas_view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Park the user's real pointer (with the primary button held) and focus on `outside`.
    rt.update(|_, tx| tx.focus("outside", false));
    rt.pointer_move(240.0, 40.0);
    rt.pointer_down(240.0, 40.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.pressing());

    rt.update(|_, tx| {
        tx.set_input_tag(Some(Rc::from("agent-1")));
        // Move-only point (no on_press / on_drag).
        tx.press_in("canvas", [15.0, 25.0]);
        tx.drag_in("canvas", [10.0, 10.0], [50.0, 60.0]);
        // Point over a pressable child moves `canvas` before firing `on_press`.
        tx.set_input_tag(Some(Rc::from("agent-2")));
        tx.press_in("canvas", [120.0, 120.0]);
    });
    rt.frame(1.0 / 60.0);

    assert_eq!(
        rt.state.moves,
        vec![
            (15.0, 25.0, false, Some("agent-1".to_owned())),
            (10.0, 10.0, false, Some("agent-1".to_owned())),
            (50.0, 60.0, true, Some("agent-1".to_owned())),
            (50.0, 60.0, false, Some("agent-1".to_owned())),
            (120.0, 120.0, false, Some("agent-2".to_owned())),
        ]
    );
    assert_eq!(rt.state.presses, vec![Some("agent-2".to_owned())]);

    // The user's held button, hover, and focus remain untouched on `outside`.
    assert!(rt.pressing());
    rt.update(|s, tx| {
        s.hovered_after = tx.hovered().map(str::to_owned);
        s.focused_after = tx.focused().map(str::to_owned);
    });
    assert_eq!(rt.state.hovered_after.as_deref(), Some("outside"));
    assert_eq!(rt.state.focused_after.as_deref(), Some("outside"));
}
