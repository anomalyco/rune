use super::*;
use crate::color::Color;
use crate::el::{Drag, El, Phase, col, el, row};
use crate::runtime::{Env, Runtime};
use crate::{Key, KeyEvent};

#[test]
fn mouse_orthogonal_claims_drag_axis_descendant_hands_off_and_preserves_same_axis() {
    #[derive(Default)]
    struct State {
        order: Vec<(&'static str, Phase, bool)>,
        row_drags: Vec<(Phase, f32, f32, bool, bool)>,
        list_drags: Vec<(Phase, f32, f32, bool, bool)>,
        row_up_data: Option<f32>,
        list_down_data: Option<f32>,
        row_pressing: Vec<bool>,
        list_pressing: Vec<bool>,
        row_taps: u32,
        list_taps: u32,
    }

    fn view(_: &State, _: &mut crate::Cx<State>) -> El {
        col().key("list")
            .size(200.0, 200.0)
            .drag_threshold(4.0)
            .on_press(|s: &mut State| s.list_taps += 1)
            .on_pressing_change(|s: &mut State, p, _| s.list_pressing.push(p))
            .on_drag(|s: &mut State, d: &mut Drag, _| {
                if d.phase == Phase::Down {
                    s.list_down_data = Some(d.data);
                }
                s.order.push(("list", d.phase, d.cancelled()));
                s.list_drags.push((d.phase, d.dx, d.dy, d.cancelled(), d.escaped()));
            })
            .claims_drag_axis(false)
            .child(
                el().key("row")
                    .size(200.0, 80.0)
                    .focusable(true)
                    .press(Color::WHITE)
                    .on_press(|s: &mut State| s.row_taps += 1)
                    .on_pressing_change(|s: &mut State, p, _| s.row_pressing.push(p))
                    .on_drag(|s: &mut State, d: &mut Drag, _| {
                        if d.phase == Phase::Down {
                            d.data = 42.0;
                        } else if d.phase == Phase::Up {
                            s.row_up_data = Some(d.data);
                        }
                        s.order.push(("row", d.phase, d.cancelled()));
                        s.row_drags.push((d.phase, d.dx, d.dy, d.cancelled(), d.escaped()));
                    })
                    .claims_drag_axis(true),
            )
    }

    let mut rt = Runtime::new(State::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let row_id = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("row")).unwrap().id;

    // 1. Vertical mouse drag on horizontal row background hands off cleanly to vertical list.
    rt.pointer_move(100.0, 40.0);
    rt.pointer_down(100.0, 40.0);
    rt.frame(0.0);
    assert_eq!(rt.focused_key().as_deref(), Some("row"));
    assert_eq!(rt.scene.store().target(row_id, crate::runtime::P_PRESS), Some(1.0));

    // Sub-threshold vertical wobble stays with row before handoff.
    rt.pointer_move(100.0, 42.0);
    rt.frame(0.0);
    assert!(rt.state.list_drags.is_empty(), "move within threshold must not hand off");

    // Cross vertical threshold -> cancels row drag, hands off to list at original press origin.
    rt.pointer_move(101.0, 60.0);
    rt.frame(0.0);
    assert_eq!(rt.scene.store().target(row_id, crate::runtime::P_PRESS), Some(0.0));
    assert_eq!(rt.focused_key().as_deref(), Some("row"), "row must keep focus across handoff");

    rt.pointer_move(101.0, 90.0);
    rt.pointer_up(101.0, 90.0);
    rt.frame(0.0);
    assert!(rt.pointer.press.held().is_none(), "release must leave no held press");
    assert_eq!((rt.state.row_taps, rt.state.list_taps), (0, 0));
    assert_eq!(rt.state.row_up_data, Some(42.0), "row cancelled Up must preserve row d.data");
    assert_eq!(rt.state.list_down_data, Some(0.0), "list Down must start with fresh d.data");
    assert_eq!(rt.state.row_pressing, vec![true, false]);
    assert_eq!(rt.state.list_pressing, vec![true, false]);
    let row_ups: Vec<_> = rt.state.row_drags.iter().filter(|&&(p, ..)| p == Phase::Up).copied().collect();
    assert_eq!(row_ups, vec![(Phase::Up, 1.0, 20.0, true, false)]);
    assert_eq!(
        rt.state.list_drags,
        vec![
            (Phase::Down, 0.0, 0.0, false, false),
            (Phase::Move, 1.0, 20.0, false, false),
            (Phase::Move, 1.0, 50.0, false, false),
            (Phase::Up, 1.0, 50.0, false, false),
        ]
    );
    let cancel_pos = rt.state.order.iter().position(|&e| e == ("row", Phase::Up, true)).unwrap();
    let list_down_pos = rt.state.order.iter().position(|&e| e == ("list", Phase::Down, false)).unwrap();
    assert!(cancel_pos < list_down_pos, "row cancelled Up must precede list Down: {:?}", rt.state.order);

    // 2. Horizontal mouse drag stays with row even if pointer later moves vertically.
    rt.state = State::default();
    rt.pointer_move(60.0, 40.0);
    rt.pointer_down(60.0, 40.0);
    rt.pointer_move(85.0, 41.0);
    rt.pointer_move(85.0, 120.0);
    rt.pointer_up(85.0, 120.0);
    rt.frame(0.0);
    assert!(rt.pointer.press.held().is_none());
    assert!(rt.state.list_drags.is_empty(), "horizontal-first drag must not hand off to vertical list");
    assert_eq!(rt.state.row_pressing, vec![true, false]);
    assert!(rt.state.list_pressing.is_empty());
    assert_eq!(rt.state.row_drags.first(), Some(&(Phase::Down, 0.0, 0.0, false, false)));
    assert_eq!(rt.state.row_drags.last(), Some(&(Phase::Up, 25.0, 80.0, false, false)));

    // 3. Escape mid-claimed-drag cancels list without duplicate Up on row or stuck state.
    rt.state = State::default();
    rt.pointer_move(100.0, 40.0);
    rt.pointer_down(100.0, 40.0);
    rt.pointer_move(100.0, 70.0);
    rt.key(KeyEvent::from(Key::Escape));
    rt.pointer_up(100.0, 70.0);
    rt.frame(0.0);
    assert!(rt.pointer.press.held().is_none());
    assert_eq!(rt.scene.store().target(row_id, crate::runtime::P_PRESS), Some(0.0));
    assert_eq!(rt.state.row_drags.iter().filter(|&&(p, ..)| p == Phase::Up).count(), 1);
    assert_eq!(
        rt.state.list_drags,
        vec![
            (Phase::Down, 0.0, 0.0, false, false),
            (Phase::Move, 0.0, 30.0, false, false),
            (Phase::Up, 0.0, 30.0, true, true),
        ]
    );
    assert_eq!(rt.state.row_pressing, vec![true, false]);
    assert_eq!(rt.state.list_pressing, vec![true, false]);

    // 4. cancel_pointer() mid-claimed-drag leaves zero stuck state and no duplicate row Up.
    rt.state = State::default();
    rt.pointer_move(100.0, 40.0);
    rt.pointer_down(100.0, 40.0);
    rt.pointer_move(100.0, 70.0);
    rt.cancel_pointer();
    rt.pointer_up(100.0, 70.0);
    rt.frame(0.0);
    assert!(rt.pointer.press.held().is_none());
    assert_eq!(rt.state.row_drags.iter().filter(|&&(p, ..)| p == Phase::Up).count(), 1);
    assert_eq!(rt.state.list_drags.last(), Some(&(Phase::Up, 0.0, 30.0, true, false)));

    // 5. Click within threshold stays with row and still fires row on_press.
    rt.state = State::default();
    rt.pointer_move(100.0, 40.0);
    rt.pointer_down(100.0, 40.0);
    rt.pointer_move(101.0, 41.0);
    rt.pointer_up(101.0, 41.0);
    rt.frame(0.0);
    assert!(rt.state.list_drags.is_empty());
    assert_eq!((rt.state.row_taps, rt.state.list_taps), (1, 0));
    assert_eq!(rt.state.row_drags.last(), Some(&(Phase::Up, 1.0, 1.0, false, false)));
}

#[test]
fn mouse_vertical_descendant_hands_off_horizontally_while_same_axis_and_plain_drag_keep_press() {
    #[derive(Default)]
    struct Arb {
        outer_h: Vec<(Phase, bool)>,
        mid_v: Vec<(Phase, bool)>,
        inner_h: Vec<(Phase, bool)>,
        pager: Vec<(Phase, bool)>,
        vchild: Vec<(Phase, bool)>,
        plain_anc: Vec<(Phase, bool)>,
        plain_child: Vec<(Phase, bool)>,
    }

    fn view(_: &Arb, _: &mut crate::Cx<Arb>) -> El {
        col().key("root")
            .size(200.0, 300.0)
            // [0..100]: outer horizontal -> mid vertical -> inner horizontal.
            .child(
                row().key("outer-h")
                    .size(200.0, 100.0)
                    .drag_threshold(4.0)
                    .on_drag(|s: &mut Arb, d: &mut Drag, _| s.outer_h.push((d.phase, d.cancelled())))
                    .claims_drag_axis(true)
                    .child(
                        col().key("mid-v")
                            .size(200.0, 100.0)
                            .drag_threshold(4.0)
                            .on_drag(|s: &mut Arb, d: &mut Drag, _| s.mid_v.push((d.phase, d.cancelled())))
                            .claims_drag_axis(false)
                            .child(
                                el().key("inner-h")
                                    .size(200.0, 100.0)
                                    .on_drag(|s: &mut Arb, d: &mut Drag, _| s.inner_h.push((d.phase, d.cancelled())))
                                    .claims_drag_axis(true),
                            ),
                    ),
            )
            // [100..200]: horizontal pager -> vertical claiming child.
            .child(
                row().key("pager")
                    .size(200.0, 100.0)
                    .drag_threshold(4.0)
                    .on_drag(|s: &mut Arb, d: &mut Drag, _| s.pager.push((d.phase, d.cancelled())))
                    .claims_drag_axis(true)
                    .child(
                        el().key("vchild")
                            .size(200.0, 100.0)
                            .on_drag(|s: &mut Arb, d: &mut Drag, _| s.vchild.push((d.phase, d.cancelled())))
                            .claims_drag_axis(false),
                    ),
            )
            // [200..300]: vertical claimer -> plain unconstrained on_drag child.
            .child(
                col().key("plain-anc")
                    .size(200.0, 100.0)
                    .drag_threshold(4.0)
                    .on_drag(|s: &mut Arb, d: &mut Drag, _| s.plain_anc.push((d.phase, d.cancelled())))
                    .claims_drag_axis(false)
                    .child(
                        el().key("plain-child")
                            .size(200.0, 100.0)
                            .on_drag(|s: &mut Arb, d: &mut Drag, _| s.plain_child.push((d.phase, d.cancelled()))),
                    ),
            )
    }

    let mut rt = Runtime::new(Arb::default(), view, (200.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 1a. Same-axis outer horizontal ancestor must NOT steal horizontal drag from inner-h.
    rt.pointer_move(40.0, 50.0);
    rt.pointer_down(40.0, 50.0);
    rt.pointer_move(100.0, 50.0);
    rt.pointer_up(100.0, 50.0);
    rt.frame(0.0);
    assert!(rt.state.outer_h.is_empty(), "same-axis outer ancestor must not steal from inner-h");
    assert!(rt.state.mid_v.is_empty());
    assert_eq!(rt.state.inner_h, vec![(Phase::Down, false), (Phase::Move, false), (Phase::Up, false)]);

    // 1b. Vertical drag on inner-h hands off to orthogonal mid-v (not outer-h).
    rt.state = Arb::default();
    rt.pointer_move(40.0, 20.0);
    rt.pointer_down(40.0, 20.0);
    rt.pointer_move(40.0, 70.0);
    rt.pointer_up(40.0, 70.0);
    rt.frame(0.0);
    assert!(rt.state.outer_h.is_empty());
    assert_eq!(rt.state.inner_h, vec![(Phase::Down, false), (Phase::Up, true)]);
    assert_eq!(rt.state.mid_v, vec![(Phase::Down, false), (Phase::Move, false), (Phase::Up, false)]);

    // 2a. Vertical drag on vchild stays with vchild.
    rt.state = Arb::default();
    rt.pointer_move(60.0, 120.0);
    rt.pointer_down(60.0, 120.0);
    rt.pointer_move(60.0, 175.0);
    rt.pointer_up(60.0, 175.0);
    rt.frame(0.0);
    assert!(rt.state.pager.is_empty());
    assert_eq!(rt.state.vchild, vec![(Phase::Down, false), (Phase::Move, false), (Phase::Up, false)]);

    // 2b. Horizontal drag on vchild hands off to horizontal pager.
    rt.state = Arb::default();
    rt.pointer_move(60.0, 150.0);
    rt.pointer_down(60.0, 150.0);
    rt.pointer_move(120.0, 150.0);
    rt.pointer_up(120.0, 150.0);
    rt.frame(0.0);
    assert_eq!(rt.state.vchild, vec![(Phase::Down, false), (Phase::Up, true)]);
    assert_eq!(rt.state.pager, vec![(Phase::Down, false), (Phase::Move, false), (Phase::Up, false)]);

    // 3. Plain unconstrained on_drag child keeps vertical drag inside vertical claimer.
    rt.state = Arb::default();
    rt.pointer_move(60.0, 220.0);
    rt.pointer_down(60.0, 220.0);
    rt.pointer_move(60.0, 280.0);
    rt.pointer_up(60.0, 280.0);
    rt.frame(0.0);
    assert!(rt.state.plain_anc.is_empty(), "unconstrained on_drag child must keep vertical drag");
    assert_eq!(rt.state.plain_child, vec![(Phase::Down, false), (Phase::Move, false), (Phase::Up, false)]);
}

#[test]
fn mouse_mid_slop_rebuild_to_same_axis_or_unconstrained_aborts_handoff() {
    #[derive(Default)]
    struct MidRebuild {
        child_axis: Option<bool>,
        row_drags: Vec<(Phase, f32, bool)>,
        list_drags: Vec<(Phase, f32, bool)>,
    }

    fn view(s: &MidRebuild, _: &mut crate::Cx<MidRebuild>) -> El {
        let mut row_el = el()
            .key("row")
            .size(200.0, 80.0)
            .on_drag(|s: &mut MidRebuild, d: &mut Drag, _| {
                s.row_drags.push((d.phase, d.dy, d.cancelled()));
            });
        if let Some(axis) = s.child_axis {
            row_el = row_el.claims_drag_axis(axis);
        }
        col().key("list")
            .size(200.0, 200.0)
            .drag_threshold(8.0)
            .on_drag(|s: &mut MidRebuild, d: &mut Drag, _| {
                s.list_drags.push((d.phase, d.dy, d.cancelled()));
            })
            .claims_drag_axis(false)
            .child(row_el)
    }

    let mut rt = Runtime::new(
        MidRebuild { child_axis: Some(true), ..Default::default() },
        view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // 1. Mid-slop rebuild switches child from orthogonal (horizontal) to same-axis (vertical):
    //    crossing threshold must abort handoff and let child keep its drag.
    rt.pointer_move(100.0, 40.0);
    rt.pointer_down(100.0, 40.0);
    rt.pointer_move(100.0, 42.0); // below 8.0: discovers and caches vertical `list`
    rt.frame(0.0);
    rt.update(|s, _| s.child_axis = Some(false));
    rt.frame(0.0);
    rt.pointer_move(100.0, 70.0); // crosses 8.0 after rebuild
    rt.pointer_up(100.0, 70.0);
    rt.frame(0.0);
    assert!(rt.pointer.press.held().is_none());
    assert!(
        rt.state.list_drags.is_empty(),
        "same-axis child after mid-slop rebuild must not hand off: {:?}",
        rt.state.list_drags
    );
    assert_eq!(
        rt.state.row_drags,
        vec![
            (Phase::Down, 0.0, false),
            (Phase::Move, 2.0, false),
            (Phase::Move, 30.0, false),
            (Phase::Up, 30.0, false),
        ]
    );

    // 2. Mid-slop rebuild switches child from orthogonal (horizontal) to unconstrained (None):
    //    crossing threshold must abort handoff and let child keep its drag.
    rt.update(|s, _| {
        s.child_axis = Some(true);
        s.row_drags.clear();
        s.list_drags.clear();
    });
    rt.frame(0.0);
    rt.pointer_move(100.0, 40.0);
    rt.pointer_down(100.0, 40.0);
    rt.pointer_move(100.0, 42.0); // below 8.0: discovers and caches vertical `list`
    rt.frame(0.0);
    rt.update(|s, _| s.child_axis = None);
    rt.frame(0.0);
    rt.pointer_move(100.0, 70.0); // crosses 8.0 after rebuild
    rt.pointer_up(100.0, 70.0);
    rt.frame(0.0);
    assert!(rt.pointer.press.held().is_none());
    assert!(
        rt.state.list_drags.is_empty(),
        "unconstrained child after mid-slop rebuild must not hand off: {:?}",
        rt.state.list_drags
    );
    assert_eq!(
        rt.state.row_drags,
        vec![
            (Phase::Down, 0.0, false),
            (Phase::Move, 2.0, false),
            (Phase::Move, 30.0, false),
            (Phase::Up, 30.0, false),
        ]
    );

    // 3. Control: when child stays orthogonal across a mid-slop frame, handoff still succeeds.
    rt.update(|s, _| {
        s.child_axis = Some(true);
        s.row_drags.clear();
        s.list_drags.clear();
    });
    rt.frame(0.0);
    rt.pointer_move(100.0, 40.0);
    rt.pointer_down(100.0, 40.0);
    rt.pointer_move(100.0, 42.0);
    rt.frame(0.0);
    rt.pointer_move(100.0, 70.0);
    rt.pointer_up(100.0, 70.0);
    rt.frame(0.0);
    assert!(rt.pointer.press.held().is_none());
    assert_eq!(
        rt.state.row_drags,
        vec![
            (Phase::Down, 0.0, false),
            (Phase::Move, 2.0, false),
            (Phase::Up, 30.0, true),
        ]
    );
    assert_eq!(
        rt.state.list_drags,
        vec![
            (Phase::Down, 0.0, false),
            (Phase::Move, 30.0, false),
            (Phase::Up, 30.0, false),
        ]
    );
}
