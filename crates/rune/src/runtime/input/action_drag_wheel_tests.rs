//! Regression checks for `NodePath` pointer sharing across wheel, gesture, drag-repeat, edge-drag,
//! and `PressingChange` actions (plus the zero-alloc `has_gesture_in_chain` predicate).

use std::time::Duration;

use super::Action;
use crate::runtime::input::capture::GestureOwner;
use crate::{
    Cx, El, Env, GesturePhase, MagnifyEvent, Phase, Runtime, SwipeEdge, TouchPhase, Tx, WheelEvent,
    col, el,
};

fn node_ptr<S>(rt: &Runtime<S>, key: &str) -> *const u8 {
    rt.tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .expect("node with key")
        .path
        .as_str()
        .as_ptr()
}

#[test]
fn wheel_gesture_and_drag_repeat_actions_share_node_path() {
    #[cfg(target_pointer_width = "64")]
    {
        assert!(std::mem::size_of::<Action>() <= 208);
        assert!(std::mem::size_of::<GestureOwner>() <= 16);
    }

    #[derive(Default)]
    struct S {
        wheels: usize,
        magnifies: usize,
        repeats: usize,
        edges: Vec<Phase>,
    }

    fn view(_: &S, _: &mut Cx<S>) -> El {
        let canvas = el()
            .key("canvas")
            .size(200.0, 100.0)
            .on_wheel(|s: &mut S, _, _| {
                s.wheels += 1;
                true
            })
            .on_magnify(|s: &mut S, _, _| {
                s.magnifies += 1;
                true
            });
        let track = el()
            .key("track")
            .size(200.0, 60.0)
            .on_drag(|s: &mut S, d, tx| {
                if d.phase == Phase::Down {
                    tx.drag_repeat_after(Duration::from_millis(10));
                } else if tx.drag_repeat() {
                    s.repeats += 1;
                }
            });
        col()
            .key("root")
            .size(300.0, 240.0)
            .on_edge_drag(SwipeEdge::Left, 20.0, |s: &mut S, d, _| {
                s.edges.push(d.phase);
            })
            .child(canvas)
            .child(track)
    }

    let mut rt = Runtime::new(S::default(), view, (300.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let rptr = node_ptr(&rt, "root");
    let cptr = node_ptr(&rt, "canvas");
    let tptr = node_ptr(&rt, "track");
    let (cx, cy) = rt.find("canvas").unwrap();
    let (tx, ty) = rt.find("track").unwrap();

    // 1. `WheelAction::chain` shares `Node::path`.
    rt.wheel_event(WheelEvent::new(0.0, -12.0).at(cx, cy));
    let wp = rt.frame.queue.iter().find_map(|a| match a {
        Action::Wheel(w) => w.chain.as_deref()?.first().map(|p| p.as_str().as_ptr()),
        _ => None,
    });
    assert_eq!(wp, Some(cptr));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.wheels, 1);

    // 2. Phased `Magnify` chain and locked `GestureOwner::Owned` share `Node::path`.
    rt.magnify_event(MagnifyEvent::new(0.0).at(cx, cy).phase(GesturePhase::Began));
    let gp = rt.frame.queue.iter().find_map(|a| match a {
        Action::Gesture(chain, _) => chain.first().map(|p| p.as_str().as_ptr()),
        _ => None,
    });
    assert_eq!(gp, Some(cptr));
    rt.frame(1.0 / 60.0);
    let owner_ptr = match &rt.pointer.gesture_owners.magnify {
        GestureOwner::Owned(p) => Some(p.as_str().as_ptr()),
        _ => None,
    };
    assert_eq!(owner_ptr, Some(cptr));
    rt.magnify_event(MagnifyEvent::new(0.0).at(cx, cy).phase(GesturePhase::Ended));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.pointer.gesture_owners.magnify, GestureOwner::Idle);

    // 3. `has_gesture_in_chain` and `pinch_wheel` share `Node::path` when matched.
    assert!(
        rt.core()
            .has_gesture_in_chain(cx, cy, |g| g.magnify.is_some())
    );
    assert!(
        !rt.core()
            .has_gesture_in_chain(250.0, cy, |g| g.magnify.is_some())
    );
    assert!(!rt.pinch_wheel(250.0, cy, 20.0, None));
    assert!(rt.frame.queue.is_empty());
    assert!(rt.pinch_wheel(cx, cy, 20.0, None));
    let pp = rt.frame.queue.iter().find_map(|a| match a {
        Action::Gesture(chain, _) => chain.first().map(|p| p.as_str().as_ptr()),
        _ => None,
    });
    assert_eq!(pp, Some(cptr));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.magnifies, 3);

    // 4. `Action::DragRepeat` shares `Node::path` while the dragged node is live.
    rt.pointer_down(tx, ty);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.repeats, 0);
    rt.core_mut().clock += 0.5;
    rt.core_mut().fire_press_repeat();
    let rp = rt.frame.queue.iter().find_map(|a| match a {
        Action::DragRepeat(p, ..) => Some(p.as_str().as_ptr()),
        _ => None,
    });
    assert_eq!(rp, Some(tptr));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.repeats, 1);
    rt.pointer_up(tx, ty);
    rt.frame(1.0 / 60.0);

    // 5. `Action::EdgeDrag` shares `Node::path` across down and move.
    let t0 = rt.clock;
    rt.touch(1, TouchPhase::Started, 5.0, 200.0, t0);
    rt.touch(1, TouchPhase::Moved, 30.0, 200.0, t0 + 0.01);
    let ep: Vec<_> = rt
        .frame
        .queue
        .iter()
        .filter_map(|a| match a {
            Action::EdgeDrag(p, _) => Some(p.as_str().as_ptr()),
            _ => None,
        })
        .collect();
    assert!(!ep.is_empty());
    assert!(ep.iter().all(|&p| p == rptr));
    rt.touch(1, TouchPhase::Ended, 30.0, 200.0, t0 + 0.02);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.edges.first(), Some(&Phase::Down));
    assert_eq!(rt.state.edges.last(), Some(&Phase::Up));
}

#[test]
fn pressing_change_rebind_shares_node_path() {
    #[derive(Default)]
    struct S {
        insert_banner: bool,
        events: Vec<bool>,
        presses: usize,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col().size(200.0, 220.0);
        if s.insert_banner {
            root = root.child(el().h(40.0));
        }
        root.child(
            col().child(
                el().key("btn")
                    .size(100.0, 40.0)
                    .on_press(|s: &mut S| s.presses += 1)
                    .on_pressing_change(|s: &mut S, p, _| s.events.push(p)),
            ),
        )
    }

    let mut rt = Runtime::new(S::default(), view, (200.0, 220.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let old_ptr = node_ptr(&rt, "btn");
    let (bx, by) = rt.find("btn").unwrap();
    rt.pointer_down(bx, by);
    let queued_ptr = rt.frame.queue.iter().find_map(|a| match a {
        Action::PressingChange(p, true, _) => Some(p.as_str().as_ptr()),
        _ => None,
    });
    assert_eq!(queued_ptr, Some(old_ptr));

    rt.state.insert_banner = true;
    let mut tx = Tx::default();
    tx.instant();
    rt.commit(&tx);
    let new_ptr = node_ptr(&rt, "btn");
    assert_ne!(new_ptr, old_ptr);
    let rebound_ptr = rt.frame.queue.iter().find_map(|a| match a {
        Action::PressingChange(p, true, _) => Some(p.as_str().as_ptr()),
        _ => None,
    });
    assert_eq!(rebound_ptr, Some(new_ptr));

    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.events, [true]);

    let (nx, ny) = rt.find("btn").unwrap();
    rt.pointer_up(nx, ny);
    let up_ptr = rt.frame.queue.iter().find_map(|a| match a {
        Action::PressingChange(p, false, _) => Some(p.as_str().as_ptr()),
        _ => None,
    });
    assert_eq!(up_ptr, Some(new_ptr));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.events, [true, false]);
    assert_eq!(rt.state.presses, 1);
}
