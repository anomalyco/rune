//! `Tx::set_input_tag` and `Tx::input_tag` distinguish synthetic subtree-scoped pointer input
//! from the user's own input and keep each queued request's tag separate.

use std::rc::Rc;

use rune::{Cx, Drag, El, Env, Phase, Runtime, Tx, el};

#[derive(Default)]
struct State {
    log: Vec<(String, Option<String>)>,
}

fn record(s: &mut State, kind: &str, tx: &Tx) {
    s.log.push((kind.to_owned(), tx.input_tag().map(str::to_owned)));
}

fn phase_name(phase: Phase) -> &'static str {
    match phase {
        Phase::Down => "down",
        Phase::Move => "move",
        Phase::Up => "up",
    }
}

fn view(_: &State, _: &mut Cx<State>) -> El {
    el().key("root")
        .size(300.0, 200.0)
        .on_pointer_move_local(|s: &mut State, _, tx| record(s, "root:move", tx))
        .child(
            el().key("tile")
                .size(200.0, 150.0)
                .absolute(0.0, 0.0)
                .on_pointer_move_local(|s: &mut State, _, tx| record(s, "tile:move", tx))
                .child(
                    el().key("btn")
                        .size(80.0, 40.0)
                        .absolute(0.0, 0.0)
                        .on_pointer_move_local(|s: &mut State, _, tx| record(s, "btn:move", tx))
                        .on_press(|s: &mut State, tx: &mut Tx| record(s, "btn:press", tx)),
                )
                .child(
                    el().key("combo")
                        .size(80.0, 40.0)
                        .absolute(100.0, 0.0)
                        .on_drag(|s: &mut State, d: &mut Drag, tx| {
                            let label = format!("combo:drag:{}", phase_name(d.phase));
                            record(s, &label, tx);
                        })
                        .on_press(|s: &mut State, tx: &mut Tx| record(s, "combo:press", tx)),
                )
                .child(
                    el().key("slider")
                        .size(160.0, 40.0)
                        .absolute(0.0, 60.0)
                        .on_drag(|s: &mut State, d: &mut Drag, tx| {
                            let label = format!("slider:drag:{}", phase_name(d.phase));
                            record(s, &label, tx);
                        }),
                ),
        )
        .child(
            el().key("trigger")
                .size(60.0, 40.0)
                .absolute(220.0, 0.0)
                .on_press(|s: &mut State, tx: &mut Tx| {
                    record(s, "trigger:before", tx);
                    tx.set_input_tag(Some(Rc::from("agent-c")));
                    // Setting the outgoing tag must not change the tag of the running handler.
                    record(s, "trigger:after", tx);
                    tx.press_in("tile", [20.0, 20.0]);
                }),
        )
}

fn runtime() -> Runtime<State> {
    let mut rt = Runtime::new(State::default(), view, (300.0, 200.0), Env::default());
    rt.frame(0.0);
    rt
}

fn tag(name: &str, value: Option<&str>) -> (String, Option<String>) {
    (name.to_owned(), value.map(str::to_owned))
}

#[test]
fn scoped_pointer_tags_reach_every_handler_of_their_request() {
    let mut rt = runtime();

    rt.update(|_, tx| {
        tx.set_input_tag(Some(Rc::from("agent-a")));
        tx.point_in("tile", [20.0, 20.0]);
        tx.press_in("tile", [120.0, 20.0]);
        tx.set_input_tag(Some(Rc::from("agent-b")));
        tx.drag_in("tile", [10.0, 80.0], [90.0, 80.0]);
        tx.press_in("tile", [20.0, 20.0]);
        tx.set_input_tag(None);
        tx.press_in("tile", [20.0, 20.0]);
    });
    rt.frame(1.0 / 60.0);

    assert_eq!(
        rt.state.log,
        vec![
            tag("btn:move", Some("agent-a")),
            tag("tile:move", Some("agent-a")),
            tag("tile:move", Some("agent-a")),
            tag("combo:drag:down", Some("agent-a")),
            tag("combo:drag:up", Some("agent-a")),
            tag("combo:press", Some("agent-a")),
            tag("tile:move", Some("agent-b")),
            tag("slider:drag:down", Some("agent-b")),
            tag("tile:move", Some("agent-b")),
            tag("slider:drag:move", Some("agent-b")),
            tag("tile:move", Some("agent-b")),
            tag("slider:drag:up", Some("agent-b")),
            tag("btn:move", Some("agent-b")),
            tag("tile:move", Some("agent-b")),
            tag("btn:press", Some("agent-b")),
            tag("btn:move", None),
            tag("tile:move", None),
            tag("btn:press", None),
        ]
    );
}

#[test]
fn user_input_never_inherits_a_tag_in_the_same_frame() {
    let mut rt = runtime();

    // Real press on `trigger` queues a tagged synthetic press on `btn` in the same frame as a
    // real user press on `btn`.
    rt.pointer_down(240.0, 20.0);
    rt.pointer_up(240.0, 20.0);
    rt.pointer_down(20.0, 20.0);
    rt.pointer_up(20.0, 20.0);
    rt.frame(1.0 / 60.0);

    assert!(rt.state.log.contains(&tag("trigger:before", None)));
    assert!(rt.state.log.contains(&tag("trigger:after", None)));
    assert!(rt.state.log.contains(&tag("btn:press", Some("agent-c"))));
    assert!(rt.state.log.contains(&tag("btn:press", None)));
    assert_eq!(
        rt.state.log.iter().filter(|(k, _)| k == "btn:press").count(),
        2,
        "expected one tagged synthetic press and one untagged user press, got {:?}",
        rt.state.log
    );

    // A later untagged update and user press also see `None`.
    rt.state.log.clear();
    rt.update(|s, tx| {
        record(s, "update", tx);
        tx.press_in("tile", [20.0, 20.0]);
    });
    rt.pointer_down(20.0, 20.0);
    rt.pointer_up(20.0, 20.0);
    rt.frame(1.0 / 60.0);

    assert!(rt.state.log.iter().all(|(_, t)| t.is_none()), "got {:?}", rt.state.log);
}

#[test]
fn clearing_input_tag_on_fresh_tx_stays_untagged() {
    let mut tx = Tx::default();
    assert_eq!(tx.input_tag(), None);
    tx.set_input_tag(None);
    assert_eq!(tx.input_tag(), None);
    tx.set_input_tag(Some(Rc::from("agent-x")));
    assert_eq!(tx.input_tag(), None);
}
