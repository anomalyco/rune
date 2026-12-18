use super::*;

const DELAY: [f32; 2] = [0.5, 0.25];

fn settle(state: &mut Option<Delayed>, inside: bool, now: f64) -> Vec<Effect> {
    step(state, Event::Settle { inside, may_enter: true, delay: DELAY, now }).into_iter().collect()
}

fn due(state: &mut Option<Delayed>, now: f64) -> Vec<Effect> {
    step(state, Event::Due { now }).into_iter().collect()
}

#[test]
fn an_enter_waits_out_its_delay_then_reports() {
    let mut s = None;
    assert_eq!(settle(&mut s, true, 1.0), [Effect::WakeAt(1.5)]);
    assert!(settle(&mut s, true, 1.2).is_empty(), "still inside: the wait runs on");
    assert!(due(&mut s, 1.4).is_empty());
    assert_eq!(due(&mut s, 1.5), [Effect::Report(true)]);
    assert_eq!(s, Some(Delayed::Shown));
}

#[test]
fn leaving_before_the_enter_is_due_reports_nothing_and_its_wake_is_stale() {
    let mut s = None;
    settle(&mut s, true, 1.0);
    assert!(settle(&mut s, false, 1.1).is_empty());
    assert_eq!(s, None);
    // Back in: a new wait, and the first one's wake finds nothing due.
    assert_eq!(settle(&mut s, true, 1.3), [Effect::WakeAt(1.8)]);
    assert!(due(&mut s, 1.5).is_empty());
    assert_eq!(s, Some(Delayed::EnterDue { due: 1.8 }));
}

#[test]
fn a_shown_hover_leaves_after_the_exit_delay_unless_the_pointer_comes_back() {
    let mut s = Some(Delayed::Shown);
    assert_eq!(settle(&mut s, false, 2.0), [Effect::WakeAt(2.25)]);
    assert!(settle(&mut s, true, 2.1).is_empty(), "back inside: still shown, no report");
    assert_eq!(s, Some(Delayed::Shown));
    assert!(due(&mut s, 2.25).is_empty());
    settle(&mut s, false, 3.0);
    assert_eq!(due(&mut s, 3.25), [Effect::Report(false)]);
    assert_eq!(s, None);
}

#[test]
fn zero_delays_report_at_once() {
    let mut s = None;
    let now = step(&mut s, Event::Settle { inside: true, may_enter: true, delay: [0.0, 0.0], now: 0.0 });
    assert_eq!(now.into_iter().collect::<Vec<_>>(), [Effect::Report(true)]);
    assert_eq!(s, Some(Delayed::Shown));
}

#[test]
fn a_press_or_blur_keeps_an_enter_from_starting_but_not_a_shown_hover_from_staying() {
    let mut s = None;
    assert_eq!(step(&mut s, Event::Settle { inside: true, may_enter: false, delay: DELAY, now: 0.0 }), Effects::none());
    assert_eq!(s, None);
    let mut shown = Some(Delayed::Shown);
    assert_eq!(step(&mut shown, Event::Settle { inside: true, may_enter: false, delay: DELAY, now: 0.0 }), Effects::none());
    assert_eq!(shown, Some(Delayed::Shown));
}

#[test]
fn a_press_stops_an_enter_wait_but_not_a_leave_wait() {
    let mut entering = Some(Delayed::EnterDue { due: 1.0 });
    step(&mut entering, Event::Pressed);
    assert_eq!(entering, None);
    let mut leaving = Some(Delayed::LeaveDue { due: 1.0 });
    step(&mut leaving, Event::Pressed);
    assert_eq!(leaving, Some(Delayed::LeaveDue { due: 1.0 }));
}

#[test]
fn ending_reports_a_leave_only_to_a_hover_that_heard_the_enter() {
    for (from, heard) in [(Some(Delayed::Shown), true), (Some(Delayed::LeaveDue { due: 1.0 }), true), (Some(Delayed::EnterDue { due: 1.0 }), false), (None, false)] {
        let mut s = from;
        let effects: Vec<_> = step(&mut s, Event::Ended).into_iter().collect();
        assert_eq!(effects, if heard { vec![Effect::Report(false)] } else { vec![] }, "from {from:?}");
        assert_eq!(s, None);
    }
}

#[test]
fn the_list_reports_waits_in_the_order_they_started() {
    let a = crate::runtime::types::NodePath::from("a");
    let b = crate::runtime::types::NodePath::from("b");
    let mut list = HoverDelays::default();
    list.step(&a, Event::Settle { inside: true, may_enter: true, delay: [0.0, 0.0], now: 0.0 });
    list.step(&b, Event::Settle { inside: true, may_enter: true, delay: DELAY, now: 0.0 });
    // `a` starts its leave after `b` started its enter.
    list.step(&a, Event::Settle { inside: false, may_enter: true, delay: [0.5, 0.5], now: 0.0 });
    assert_eq!(list.paths().collect::<Vec<_>>(), ["b", "a"]);
    assert!(list.waiting());
    assert!(list.forget("a"), "a had heard its enter");
    assert!(!list.forget("b"));
    assert!(list.is_empty() && !list.waiting());
}

#[test]
fn defer_enter_rearms_wait_and_leaving_cancels_without_leave_report() {
    let mut s = Some(Delayed::Shown);
    let effects: Vec<_> = step(&mut s, Event::DeferEnter { delay: 0.1, now: 1.0 }).into_iter().collect();
    assert_eq!(effects, [Effect::WakeAt(1.1)]);
    assert_eq!(s, Some(Delayed::EnterDue { due: 1.1 }));
    // Staying inside keeps the deferred wait intact.
    assert!(settle(&mut s, true, 1.05).is_empty());
    assert_eq!(s, Some(Delayed::EnterDue { due: 1.1 }));
    // Reaching due reports enter again.
    assert_eq!(due(&mut s, 1.1), [Effect::Report(true)]);
    assert_eq!(s, Some(Delayed::Shown));
    // Re-arming and then leaving cancels cleanly without firing a false leave.
    let effects: Vec<_> = step(&mut s, Event::DeferEnter { delay: 0.1, now: 2.0 }).into_iter().collect();
    assert_eq!(effects, [Effect::WakeAt(2.1)]);
    assert!(settle(&mut s, false, 2.05).is_empty());
    assert_eq!(s, None);
    assert!(due(&mut s, 2.2).is_empty());
}

#[test]
fn hover_delays_and_press_repeat_share_node_path_allocation() {
    use crate::machine::Seq;
    use crate::runtime::input::action::{Action, ActionQueue};
    use crate::runtime::input::capture::PointerState;
    use crate::runtime::input::press_repeat::{
        self, Effect as RepeatEffect, Event as RepeatEvent, Repeat,
    };
    use crate::runtime::types::NodePath;

    let path = NodePath::from("zone");
    let ptr = path.as_str().as_ptr();
    let mut pointer = PointerState::new();
    let mut queue = ActionQueue::default();

    let wake = pointer.step_hover_delay(
        &path,
        Event::Settle {
            inside: true,
            may_enter: true,
            delay: DELAY,
            now: 0.0,
        },
        &mut queue,
    );
    assert_eq!(wake, Some(0.5));
    assert_eq!(pointer.hover_delays.0.len(), 1);
    assert_eq!(pointer.hover_delays.0[0].0.as_str().as_ptr(), ptr);

    pointer.fire_hover_delays(0.5, &mut queue);
    let enter_ptr = queue.iter().find_map(|a| match a {
        Action::HoverChange(p, true) => Some(p.as_str().as_ptr()),
        _ => None,
    });
    assert_eq!(enter_ptr, Some(ptr));

    pointer.end_hover_delays(&mut queue);
    let leave_ptr = queue.iter().find_map(|a| match a {
        Action::HoverChange(p, false) => Some(p.as_str().as_ptr()),
        _ => None,
    });
    assert_eq!(leave_ptr, Some(ptr));

    let mut seq = Seq::default();
    let mut repeat = Repeat::default();
    press_repeat::step(
        &mut seq,
        &mut repeat,
        RepeatEvent::Arm {
            path: &path,
            due: 1.5,
        },
    );
    let Repeat::Armed {
        attempt,
        path: armed_path,
        ..
    } = &repeat
    else {
        panic!("expected armed repeat, got {repeat:?}");
    };
    let attempt = *attempt;
    assert_eq!(armed_path.as_str().as_ptr(), ptr);
    let fired = press_repeat::step(
        &mut seq,
        &mut repeat,
        RepeatEvent::Due { attempt, now: 1.5 },
    );
    let fired_ptr = fired.into_iter().find_map(|e| match e {
        RepeatEffect::Fire(p) => Some(p.as_str().as_ptr()),
        RepeatEffect::WakeAt(_) => None,
    });
    assert_eq!(fired_ptr, Some(ptr));
}

#[test]
fn lifecycle_actions_hover_delays_and_press_repeat_share_live_node_path() {
    use std::time::Duration;

    use crate::runtime::input::action::Action;
    use crate::runtime::input::press_repeat::Repeat;
    use crate::{
        AnimExt, Curve, Cx, Easing, El, Env, GrowthSpec, Phase, Runtime, ScrollSnapAlign,
        ScrollSnapType, ScrollSpec, TextStyle, col, el, text,
    };

    #[cfg(target_pointer_width = "64")]
    assert!(std::mem::size_of::<Action>() <= 192);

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

    #[derive(Default)]
    struct S {
        faded: bool,
        show_grow: bool,
        defer_once: bool,
        hovers: Vec<bool>,
        repeats: usize,
        sel_calls: usize,
        snaps: Vec<Option<String>>,
        growth_calls: usize,
        anims: Vec<(u64, bool)>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut stack = col()
            .key("stack")
            .w(200.0)
            .growth(GrowthSpec::default())
            .child(el().key("seed").w_full().h(16.0));
        if s.show_grow {
            stack = stack.child(
                el().key("grow")
                    .w_full()
                    .h(32.0)
                    .on_growth_settled(|s: &mut S| s.growth_calls += 1),
            );
        }
        let vp = col()
            .key("vp")
            .size(200.0, 40.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .scroll_snap_type(ScrollSnapType::y_mandatory())
            .on_scroll_snap(|s: &mut S, key| s.snaps.push(key.map(str::to_owned)))
            .child(
                col()
                    .w_full()
                    .child(
                        el().key("s0")
                            .w_full()
                            .h(40.0)
                            .scroll_snap_align(ScrollSnapAlign::Start),
                    )
                    .child(
                        el().key("s1")
                            .w_full()
                            .h(40.0)
                            .scroll_snap_align(ScrollSnapAlign::Start),
                    ),
            );
        col()
            .key("root")
            .size(240.0, 320.0)
            .child(
                el().key("zone")
                    .size(40.0, 40.0)
                    .hover_delays(Duration::from_millis(40), Duration::from_millis(100))
                    .on_hover_change(|s: &mut S, inside, tx| {
                        s.hovers.push(inside);
                        if inside && s.defer_once {
                            s.defer_once = false;
                            tx.defer_hover_enter(Duration::from_millis(50));
                        }
                    }),
            )
            .child(
                el().key("track")
                    .size(40.0, 40.0)
                    .on_drag(|s: &mut S, d, tx| {
                        if d.phase == Phase::Down {
                            tx.drag_repeat_after(Duration::from_millis(10));
                        } else if tx.drag_repeat() {
                            s.repeats += 1;
                        }
                    }),
            )
            .child(
                el().key("card")
                    .size(40.0, 20.0)
                    .opacity(if s.faded { 0.25 } else { 1.0 })
                    .opacity_motion(Curve::tween(0.12, Easing::LINEAR).completion(11))
                    .on_anim_complete(|s: &mut S, token, finished, _| {
                        s.anims.push((token, finished))
                    }),
            )
            .child(
                col()
                    .key("sel-wrap")
                    .size(200.0, 30.0)
                    .on_selection_change(|s: &mut S, _, _| s.sel_calls += 1)
                    .child(
                        text("hello world")
                            .key("sel-text")
                            .font(TextStyle::new(14.0, 400.0))
                            .w(200.0)
                            .selectable(true),
                    ),
            )
            .child(vp)
            .child(stack)
    }

    let mut rt = Runtime::new(
        S {
            defer_once: true,
            ..S::default()
        },
        view,
        (240.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let zptr = node_ptr(&rt, "zone");
    let tptr = node_ptr(&rt, "track");
    let cptr = node_ptr(&rt, "card");
    let sptr = node_ptr(&rt, "sel-wrap");
    let vptr = node_ptr(&rt, "vp");

    // 1. `Action::ScrollSnap` shares `Node::path`.
    let snap_ptr = rt.frame.queue.iter().find_map(|a| match a {
        Action::ScrollSnap(p, _) => Some(p.as_str().as_ptr()),
        _ => None,
    });
    assert_eq!(snap_ptr, Some(vptr));
    rt.frame(0.0);
    assert_eq!(rt.state.snaps, [Some("s0".to_owned())]);

    // 2. `Action::SelectionChange` shares `Node::path`.
    rt.update(|_, tx| tx.select_text("sel-text", 0..5));
    rt.frame(0.0);
    let sel_ptr = rt.frame.queue.iter().find_map(|a| match a {
        Action::SelectionChange(p, _) => Some(p.as_str().as_ptr()),
        _ => None,
    });
    assert_eq!(sel_ptr, Some(sptr));
    rt.frame(0.0);
    assert_eq!(rt.state.sel_calls, 1);

    // 3. `Action::AnimComplete` shares `Node::path`.
    rt.update(|s, _| s.faded = true);
    let mut anim_ptr = None;
    for _ in 0..30 {
        rt.frame(1.0 / 60.0);
        if let Some(ptr) = rt.frame.queue.iter().find_map(|a| match a {
            Action::AnimComplete {
                path: Some(p),
                token: 11,
                finished: true,
            } => Some(p.as_str().as_ptr()),
            _ => None,
        }) {
            anim_ptr = Some(ptr);
            break;
        }
    }
    assert_eq!(anim_ptr, Some(cptr));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.anims, [(11, true)]);

    // 4. `Action::GrowthSettled` shares `Node::path`.
    rt.update(|s, _| s.show_grow = true);
    rt.frame(0.0);
    let gptr = node_ptr(&rt, "grow");
    let mut growth_ptr = None;
    for _ in 0..300 {
        let moving = rt.core_mut().step_growth(1.0 / 60.0);
        if let Some(ptr) = rt.frame.queue.iter().find_map(|a| match a {
            Action::GrowthSettled(p) => Some(p.as_str().as_ptr()),
            _ => None,
        }) {
            growth_ptr = Some(ptr);
            break;
        }
        if !moving {
            break;
        }
    }
    assert_eq!(growth_ptr, Some(gptr));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.growth_calls, 1);

    // 5. `HoverDelays` (settle, fire, defer_hover_enter, end) shares `Node::path`.
    let (zx, zy) = rt.find("zone").unwrap();
    rt.pointer_move(220.0, 300.0);
    rt.frame(0.0);
    rt.pointer_move(zx, zy);
    rt.frame(0.01);
    assert_eq!(rt.pointer.hover_delays.0.len(), 1);
    assert_eq!(rt.pointer.hover_delays.0[0].0.as_str().as_ptr(), zptr);
    rt.core_mut().clock += 0.1;
    rt.core_mut().fire_hover_delays();
    let enter_ptr = rt.frame.queue.iter().find_map(|a| match a {
        Action::HoverChange(p, true) => Some(p.as_str().as_ptr()),
        _ => None,
    });
    assert_eq!(enter_ptr, Some(zptr));
    rt.frame(0.0);
    assert_eq!(rt.state.hovers, [true]);
    assert_eq!(rt.pointer.hover_delays.0.len(), 1);
    assert_eq!(rt.pointer.hover_delays.0[0].0.as_str().as_ptr(), zptr);
    rt.core_mut().clock += 0.1;
    rt.core_mut().fire_hover_delays();
    rt.frame(0.0);
    assert_eq!(rt.state.hovers, [true, true]);
    rt.core_mut().end_hover_delays();
    let leave_ptr = rt.frame.queue.iter().find_map(|a| match a {
        Action::HoverChange(p, false) => Some(p.as_str().as_ptr()),
        _ => None,
    });
    assert_eq!(leave_ptr, Some(zptr));
    rt.frame(0.0);
    assert_eq!(rt.state.hovers, [true, true, false]);

    // 6. `PressRepeat` (`Repeat::Armed` and `Action::DragRepeat`) shares `Node::path`.
    let (tx, ty) = rt.find("track").unwrap();
    rt.pointer_down(tx, ty);
    rt.frame(1.0 / 60.0);
    let armed_ptr = match &rt.pointer.press_repeat.state {
        Repeat::Armed { path, .. } => Some(path.as_str().as_ptr()),
        Repeat::Idle => None,
    };
    assert_eq!(armed_ptr, Some(tptr));
    rt.core_mut().clock += 0.5;
    rt.core_mut().fire_press_repeat();
    let repeat_ptr = rt.frame.queue.iter().find_map(|a| match a {
        Action::DragRepeat(p, ..) => Some(p.as_str().as_ptr()),
        _ => None,
    });
    assert_eq!(repeat_ptr, Some(tptr));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.repeats, 1);
    rt.pointer_up(tx, ty);
    rt.frame(1.0 / 60.0);
}
