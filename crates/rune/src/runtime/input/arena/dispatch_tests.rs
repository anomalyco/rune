use std::cell::{Cell, RefCell};
use std::mem::size_of;
use std::rc::Rc;
use std::time::Duration;

use crate::states::{StateAccess, States};
use crate::{
    ArenaOutput, Cx, Drag, El, Env, GestureArenaHandler, GesturePhase, Phase, RecognizerOutput,
    Runtime, ScrollSpec, TouchPhase, Tx, col, el,
};

use super::{
    ArenaMemberId, DEFAULT_DOUBLE_TAP_INTERVAL, DEFAULT_LONG_PRESS_DELAY, DoubleTapRecognizer,
    LongPressRecognizer, PanRecognizer, PinchRotateRecognizer, TapRecognizer,
};

fn approx(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.05
}

fn scroll_offset<S: 'static>(rt: &Runtime<S>, key: &str) -> f64 {
    let id = rt
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .expect("scroll node exists")
        .id;
    rt.scroll.scrolls[&id].offset
}

#[test]
fn sizes_stay_within_budget_and_gesture_arena_handler_api_works() {
    assert_eq!(size_of::<El>(), 160, "El must remain strictly 160 bytes");
    assert!(size_of::<Tx>() <= 400, "Tx must remain <= 400 bytes");

    #[derive(Default)]
    struct S {
        hits: Vec<&'static str>,
    }

    let h_new = GestureArenaHandler::new(|s: &mut S, out: ArenaOutput, _| {
        if matches!(out.output, RecognizerOutput::Tap { .. }) {
            s.hits.push("new");
        }
    });
    let h_clone = h_new.clone();
    assert!(h_new.ptr_eq(&h_clone));
    assert!(format!("{h_new:?}").contains("GestureArenaHandler"));

    let any_count = Rc::new(Cell::new(0usize));
    let any_ref = Rc::clone(&any_count);
    let h_any = GestureArenaHandler::any(move |_, tx| {
        any_ref.set(any_ref.get() + 1);
        tx.live_only();
    });
    assert!(!h_new.ptr_eq(&h_any));

    let h_erased = GestureArenaHandler::from_erased(|state: StateAccess<'_>, out, _| {
        if matches!(out.output, RecognizerOutput::Tap { .. }) {
            state.downcast::<S>().hits.push("erased");
        }
    });

    let sample = ArenaOutput {
        member: ArenaMemberId(0),
        output: RecognizerOutput::Tap { pos: (10.0, 20.0), time: 0.1 },
    };
    let mut s = S::default();
    let mut tx = Tx::default();
    h_new.call(StateAccess::new(States::one(&mut s)), sample, &mut tx);
    h_any.call(StateAccess::new(States::one(&mut s)), sample, &mut tx);
    h_erased.call(StateAccess::new(States::one(&mut s)), sample, &mut tx);
    assert_eq!(s.hits, vec!["new", "erased"]);
    assert_eq!(any_count.get(), 1);
    assert!(tx.live_only);

    // Runtime dispatch through El::on_gesture_arena_handler and El::on_gesture_arena_any.
    let any_seen = Rc::new(RefCell::new(Vec::new()));
    #[derive(Clone)]
    struct AnyState {
        log: Rc<RefCell<Vec<RecognizerOutput>>>,
        erased_count: usize,
    }
    fn view(s: &AnyState, _: &mut Cx<AnyState>) -> El {
        let log = Rc::clone(&s.log);
        let h = GestureArenaHandler::from_erased(|state: StateAccess<'_>, out, _| {
            if matches!(out.output, RecognizerOutput::Tap { .. }) {
                state.downcast::<AnyState>().erased_count += 1;
            }
        });
        col()
            .size(200.0, 200.0)
            .child(el().key("any").size(200.0, 100.0).on_gesture_arena_any(
                |arena| {
                    arena.add(TapRecognizer::new());
                },
                move |out, _| log.borrow_mut().push(out.output),
            ))
            .child(el().key("erased").size(200.0, 100.0).on_gesture_arena_handler(
                |arena| {
                    arena.add(TapRecognizer::new());
                },
                h,
            ))
    }

    let mut rt = Runtime::new(
        AnyState { log: Rc::clone(&any_seen), erased_count: 0 },
        view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.pointer_down(40.0, 30.0);
    rt.pointer_up(40.0, 30.0);
    rt.frame(0.0);
    assert_eq!(any_seen.borrow().len(), 1);
    assert!(matches!(any_seen.borrow()[0], RecognizerOutput::Tap { .. }));

    rt.pointer_down(40.0, 130.0);
    rt.pointer_up(40.0, 130.0);
    rt.frame(0.0);
    assert_eq!(rt.state.erased_count, 1);
}

#[test]
fn exclusive_tap_vs_double_tap_uses_next_wake_and_disambiguates_cleanly() {
    #[derive(Default)]
    struct S {
        taps: Vec<(f32, f32)>,
        double_taps: Vec<(f32, f32)>,
    }

    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().w_full().h_full().child(
            el().key("pad")
                .absolute(20.0, 30.0)
                .size(160.0, 120.0)
                .on_gesture_arena(
                    |arena| {
                        arena.add(TapRecognizer::exclusive());
                        arena.add(DoubleTapRecognizer::new());
                    },
                    |s: &mut S, out, _| match out.output {
                        RecognizerOutput::Tap { pos, .. } => s.taps.push(pos),
                        RecognizerOutput::DoubleTap { pos, .. } => s.double_taps.push(pos),
                        _ => {}
                    },
                ),
        )
    }

    // 1. Single tap waits for next_wake() double-tap expiry, then emits local-space Tap once.
    let mut rt = Runtime::new(S::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(rt.next_wake(), None);

    rt.pointer_down(60.0, 70.0);
    rt.pointer_up(60.0, 70.0);
    let wake = rt.next_wake().expect("double-tap hold window must schedule next_wake");
    assert!(
        (wake.as_secs_f64() - DEFAULT_DOUBLE_TAP_INTERVAL).abs() < 1e-6,
        "expected {DEFAULT_DOUBLE_TAP_INTERVAL}s wake, got {wake:?}"
    );

    // Before expiry: neither tap nor double-tap fires.
    rt.frame(0.20);
    assert!(rt.state.taps.is_empty());
    assert!(rt.state.double_taps.is_empty());
    assert!(rt.next_wake().is_some());

    // Advance remaining window: single tap commits with element-local coords (40, 40).
    let rem = rt.next_wake().expect("remaining wake");
    rt.frame(rem.as_secs_f64() + 1e-6);
    assert_eq!(rt.state.taps.len(), 1);
    assert!(approx(rt.state.taps[0].0, 40.0) && approx(rt.state.taps[0].1, 40.0));
    assert!(rt.state.double_taps.is_empty());
    assert_eq!(rt.next_wake(), None);

    // 2. Second tap within the window fires DoubleTap without firing Tap.
    rt.state.taps.clear();
    rt.touch(1, TouchPhase::Started, 80.0, 90.0, 1.0);
    rt.touch(1, TouchPhase::Ended, 80.0, 90.0, 1.04);
    assert!(rt.next_wake().is_some());
    rt.frame(0.10);
    assert!(rt.state.taps.is_empty());

    rt.touch(2, TouchPhase::Started, 85.0, 92.0, 1.15);
    rt.touch(2, TouchPhase::Ended, 85.0, 92.0, 1.19);
    rt.frame(0.0);
    assert!(rt.state.taps.is_empty(), "exclusive single tap must not fire on double tap");
    assert_eq!(rt.state.double_taps.len(), 1);
    assert!(approx(rt.state.double_taps[0].0, 65.0) && approx(rt.state.double_taps[0].1, 62.0));
    assert_eq!(rt.next_wake(), None);

    // Advancing past the original deadline never double-fires single tap.
    rt.frame(1.0);
    assert!(rt.state.taps.is_empty());
}

#[test]
fn long_press_deadline_wakes_runtime_and_cancels_legacy_press() {
    #[derive(Default)]
    struct S {
        arena_long_presses: Vec<(f32, f32)>,
        legacy_presses: usize,
        legacy_secondary: usize,
    }

    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().w_full().h_full().child(
            el().key("card")
                .absolute(10.0, 20.0)
                .size(120.0, 100.0)
                .on_press(|s: &mut S| s.legacy_presses += 1)
                .on_secondary_press(|s: &mut S, _, _| s.legacy_secondary += 1)
                .on_gesture_arena(
                    |arena| {
                        arena.add(TapRecognizer::new());
                        arena.add(LongPressRecognizer::new());
                    },
                    |s: &mut S, out, _| {
                        if let RecognizerOutput::LongPress { pos, .. } = out.output {
                            s.arena_long_presses.push(pos);
                        }
                    },
                ),
        )
    }

    let mut rt = Runtime::new(S::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(rt.next_wake(), None);

    // Touch long-press: arena fires at 0.5s and cancels legacy touch hold & press.
    rt.touch(1, TouchPhase::Started, 50.0, 60.0, 0.0);
    let wake = rt.next_wake().expect("long press deadline scheduled");
    assert!((wake.as_secs_f64() - DEFAULT_LONG_PRESS_DELAY).abs() < 1e-6);

    rt.frame(0.25);
    assert!(rt.state.arena_long_presses.is_empty());
    assert_eq!(rt.next_wake(), Some(Duration::from_millis(250)));

    rt.frame(0.25);
    assert_eq!(rt.state.arena_long_presses.len(), 1);
    assert!(approx(rt.state.arena_long_presses[0].0, 40.0));
    assert!(approx(rt.state.arena_long_presses[0].1, 40.0));
    assert_eq!(rt.state.legacy_secondary, 0, "arena long-press must cancel legacy touch hold");
    assert!(rt.touching(), "finger is still physically down");

    rt.touch(1, TouchPhase::Ended, 50.0, 60.0, 0.6);
    rt.frame(0.0);
    assert_eq!(rt.state.legacy_presses, 0, "lifting after arena long-press must not fire legacy press");
    assert!(!rt.touching());
}

#[test]
fn pan_and_pinch_rotate_stream_in_local_coords_and_cancel_legacy_drag() {
    #[derive(Default)]
    struct S {
        pan_phases: Vec<(GesturePhase, (f32, f32), (f32, f32), bool)>,
        pinch_events: Vec<(GesturePhase, (f32, f32), f32, usize, bool)>,
        rotate_events: Vec<(GesturePhase, (f32, f32), f32, usize, bool)>,
        legacy_drag_phases: Vec<(Phase, bool)>,
    }

    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().w_full().h_full().child(
            el().key("canvas")
                .absolute(40.0, 50.0)
                .size(200.0, 200.0)
                .on_drag(|s: &mut S, d: &mut Drag, _| {
                    s.legacy_drag_phases.push((d.phase, d.cancelled()));
                })
                .on_gesture_arena(
                    |arena| {
                        arena.add(PanRecognizer::new().with_max_contacts(Some(1)));
                        arena.add(PinchRotateRecognizer::new());
                    },
                    |s: &mut S, out, _| match out.output {
                        RecognizerOutput::Pan { phase, pos, dx, dy, cancelled, .. } => {
                            s.pan_phases.push((phase, pos, (dx, dy), cancelled));
                        }
                        RecognizerOutput::Pinch { phase, mid, delta, contact_count, cancelled, .. } => {
                            s.pinch_events.push((phase, mid, delta, contact_count, cancelled));
                        }
                        RecognizerOutput::Rotate { phase, mid, degrees, contact_count, cancelled, .. } => {
                            s.rotate_events.push((phase, mid, degrees, contact_count, cancelled));
                        }
                        _ => {}
                    },
                ),
        )
    }

    let mut rt = Runtime::new(S::default(), view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 1. Mouse pan: cancels legacy on_drag once slop is crossed and reports local coords.
    rt.pointer_down(100.0, 100.0);
    rt.pointer_move(120.0, 100.0); // 20pt > 8pt slop -> excess dx = 12pt
    rt.pointer_move(130.0, 110.0);
    rt.pointer_up(130.0, 110.0);
    rt.frame(0.0);

    assert_eq!(rt.state.pan_phases.len(), 4);
    assert_eq!(rt.state.pan_phases[0].0, GesturePhase::Began);
    assert!(approx(rt.state.pan_phases[0].1.0, 80.0) && approx(rt.state.pan_phases[0].1.1, 50.0));
    assert_eq!(rt.state.pan_phases[1].0, GesturePhase::Moved);
    assert!(approx(rt.state.pan_phases[1].2.0, 12.0) && approx(rt.state.pan_phases[1].2.1, 0.0));
    assert_eq!(rt.state.pan_phases[3].0, GesturePhase::Ended);
    assert!(!rt.state.pan_phases[3].3);
    // Legacy on_drag heard Down while open, then cancelled Up once Pan accepted (never Move).
    assert_eq!(rt.state.legacy_drag_phases, vec![(Phase::Down, false), (Phase::Up, true)]);

    // 2. Two-finger pinch + rotate with 3rd finger tracked without dropping.
    rt.touch(1, TouchPhase::Started, 100.0, 150.0, 1.0);
    rt.touch(2, TouchPhase::Started, 180.0, 150.0, 1.01); // span = 80, mid = (140, 150) -> local (100, 100)
    rt.touch(2, TouchPhase::Moved, 220.0, 150.0, 1.02); // span = 120 (+40 > 16pt slop), mid = (160, 150)
    rt.touch(3, TouchPhase::Started, 140.0, 200.0, 1.03); // 3rd contact live
    rt.touch(2, TouchPhase::Moved, 200.0, 210.0, 1.04); // rotate + pinch with 3 contacts
    rt.touch(3, TouchPhase::Ended, 140.0, 200.0, 1.05);
    rt.touch(2, TouchPhase::Ended, 200.0, 210.0, 1.06);
    rt.touch(1, TouchPhase::Ended, 100.0, 150.0, 1.07);
    rt.frame(0.0);

    assert!(rt.state.pinch_events.iter().any(|e| e.0 == GesturePhase::Began));
    assert!(rt.state.pinch_events.iter().any(|e| e.0 == GesturePhase::Moved && e.2 > 0.0));
    assert!(rt.state.pinch_events.iter().any(|e| e.3 == 3), "3rd simultaneous finger must stay tracked");
    assert!(rt.state.pinch_events.last().is_some_and(|e| e.0 == GesturePhase::Ended && !e.4));
    let began_mid = rt.state.pinch_events[0].1;
    assert!(approx(began_mid.0, 120.0) && approx(began_mid.1, 100.0), "pinch mid must be local: {began_mid:?}");
    assert!(rt.state.rotate_events.iter().any(|e| e.0 == GesturePhase::Moved && e.2.abs() > 1.0));
    assert!(!rt.touching());
}

#[test]
fn nested_hit_chain_innermost_first_and_element_isolated_outputs() {
    #[derive(Default)]
    struct S {
        inner: Vec<RecognizerOutput>,
        outer: Vec<RecognizerOutput>,
    }

    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().w_full().h_full().child(
            el().key("outer")
                .absolute(20.0, 20.0)
                .size(200.0, 200.0)
                .on_gesture_arena(
                    |arena| {
                        arena.add(TapRecognizer::exclusive());
                        arena.add(PanRecognizer::new());
                    },
                    |s: &mut S, out, _| s.outer.push(out.output),
                )
                .child(
                    el().key("inner")
                        .absolute(40.0, 60.0) // window (60, 80)
                        .size(100.0, 100.0)
                        .on_gesture_arena(
                            |arena| {
                                arena.add(TapRecognizer::exclusive());
                            },
                            |s: &mut S, out, _| s.inner.push(out.output),
                        ),
                ),
        )
    }

    let mut rt = Runtime::new(S::default(), view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Tap inside inner (window 110, 130 -> inner local 50, 50): inner wins, outer gets nothing.
    rt.pointer_down(110.0, 130.0);
    rt.pointer_up(110.0, 130.0);
    rt.frame(0.0);
    assert_eq!(rt.state.inner.len(), 1);
    assert!(rt.state.outer.is_empty(), "outer must not receive inner's Tap output");
    match rt.state.inner[0] {
        RecognizerOutput::Tap { pos, .. } => {
            assert!(approx(pos.0, 50.0) && approx(pos.1, 50.0), "got {pos:?}");
        }
        other => panic!("expected Tap, got {other:?}"),
    }

    // Drag starting inside inner (110, 130 -> 140, 130): inner tap rejects, outer pan wins in outer-local coords.
    rt.state.inner.clear();
    rt.pointer_down(110.0, 130.0);
    rt.pointer_move(140.0, 130.0);
    rt.pointer_up(140.0, 130.0);
    rt.frame(0.0);
    assert!(rt.state.inner.is_empty(), "inner must not receive outer's Pan outputs");
    assert!(rt.state.outer.iter().any(|o| matches!(o, RecognizerOutput::Pan { phase: GesturePhase::Began, .. })));
    match rt.state.outer[0] {
        RecognizerOutput::Pan { pos, .. } => {
            // outer is at (20, 20), pointer moved to (140, 130) -> local (120, 110)
            assert!(approx(pos.0, 120.0) && approx(pos.1, 110.0), "got {pos:?}");
        }
        other => panic!("expected Pan Began, got {other:?}"),
    }
}

#[test]
fn coexistence_with_scroll_view_drags_scroll_while_tap_wins_arena() {
    #[derive(Default)]
    struct S {
        taps: Vec<usize>,
        double_taps: Vec<usize>,
    }

    fn view(_: &S, _: &mut Cx<S>) -> El {
        col().key("list")
            .size(200.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children((0..30).map(|i| {
                el().key(format!("row{i}")).w_full().h(40.0).on_gesture_arena(
                    |arena| {
                        arena.add(TapRecognizer::exclusive());
                        arena.add(DoubleTapRecognizer::new());
                    },
                    move |s: &mut S, out, _| match out.output {
                        RecognizerOutput::Tap { .. } => s.taps.push(i),
                        RecognizerOutput::DoubleTap { .. } => s.double_taps.push(i),
                        _ => {}
                    },
                )
            }))
    }

    let mut rt = Runtime::new(S::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 1. Vertical touch drag over arena rows scrolls the ScrollView naturally without firing tap.
    rt.touch(1, TouchPhase::Started, 100.0, 150.0, 0.0);
    for step in 1..=5 {
        rt.touch(1, TouchPhase::Moved, 100.0, 150.0 - step as f32 * 20.0, step as f64 * 0.01);
    }
    rt.touch(1, TouchPhase::Ended, 100.0, 50.0, 0.06);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.taps.is_empty());
    assert!(rt.state.double_taps.is_empty());
    let scrolled = scroll_offset(&rt, "list");
    assert!(scrolled >= 85.0, "ScrollView must scroll freely when arena stays Open and rejects drag: {scrolled}");

    // 2. Tap on a scrolled row commits Tap after double-tap deadline without moving scroll.
    for _ in 0..40 {
        rt.frame(1.0 / 60.0);
    }
    let settled = scroll_offset(&rt, "list");
    rt.touch(2, TouchPhase::Started, 100.0, 20.0, 2.0);
    rt.touch(2, TouchPhase::Ended, 100.0, 20.0, 2.04);
    let wake = rt.next_wake().expect("double-tap deadline scheduled");
    rt.frame(wake.as_secs_f64() + 1e-6);
    assert_eq!(rt.state.taps.len(), 1);
    assert!((scroll_offset(&rt, "list") - settled).abs() < 1.0);
}

#[test]
fn local_coordinate_mapping_respects_scale_transform() {
    #[derive(Default)]
    struct S {
        pos: Option<(f32, f32)>,
    }

    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().w_full().h_full().child(
            el().key("scaled")
                .absolute(50.0, 50.0)
                .size(100.0, 100.0)
                .scale(2.0)
                .on_gesture_arena(
                    |arena| {
                        arena.add(TapRecognizer::new());
                    },
                    |s: &mut S, out, _| {
                        if let RecognizerOutput::Tap { pos, .. } = out.output {
                            s.pos = Some(pos);
                        }
                    },
                ),
        )
    }

    let mut rt = Runtime::new(S::default(), view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    // Element centered at (100, 100) with scale 2.0 draws at [0..200, 0..200].
    // Window (100, 100) is the center -> layout-local (50, 50); window (140, 120) -> local (70, 60).
    rt.pointer_down(140.0, 120.0);
    rt.pointer_up(140.0, 120.0);
    rt.frame(0.0);
    let pos = rt.state.pos.expect("scaled tap received");
    assert!(approx(pos.0, 70.0) && approx(pos.1, 60.0), "expected local (70, 60), got {pos:?}");
}

#[test]
fn cancel_pointer_blur_and_in_handler_cancel_deliver_cancelled_endings() {
    #[derive(Default)]
    struct S {
        events: Vec<RecognizerOutput>,
        cancel_on_began: bool,
    }

    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().key("box").size(200.0, 200.0).on_gesture_arena(
            |arena| {
                arena.add(TapRecognizer::exclusive());
                arena.add(DoubleTapRecognizer::new());
                arena.add(PanRecognizer::new());
            },
            |s: &mut S, out, tx| {
                if s.cancel_on_began
                    && matches!(out.output, RecognizerOutput::Pan { phase: GesturePhase::Began, .. })
                {
                    tx.cancel_pointer();
                }
                s.events.push(out.output);
            },
        )
    }

    // 1. Window blur cancels active pan stream with cancelled: true and cancels held tap.
    let mut rt = Runtime::new(S::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.window_focus(true);
    rt.frame(0.0);

    rt.pointer_down(50.0, 50.0);
    rt.pointer_move(80.0, 50.0);
    rt.frame(0.0);
    rt.window_focus(false);
    rt.frame(0.0);
    assert!(matches!(
        rt.state.events.last(),
        Some(RecognizerOutput::Pan { phase: GesturePhase::Ended, cancelled: true, .. })
    ));

    // Held single tap cancelled by blur never fires after deadline.
    rt.state.events.clear();
    rt.window_focus(true);
    rt.frame(0.0);
    rt.pointer_down(50.0, 50.0);
    rt.pointer_up(50.0, 50.0);
    assert!(rt.next_wake().is_some());
    rt.window_focus(false);
    assert_eq!(rt.next_wake(), None);
    rt.frame(1.0);
    assert!(rt.state.events.is_empty(), "blur must cancel held tap without firing");

    // 2. TouchPhase::Cancelled cancels streaming pan cleanly.
    rt.window_focus(true);
    rt.frame(0.0);
    rt.touch(1, TouchPhase::Started, 50.0, 50.0, 2.0);
    rt.touch(1, TouchPhase::Moved, 90.0, 50.0, 2.02);
    rt.touch(1, TouchPhase::Cancelled, 90.0, 50.0, 2.04);
    rt.frame(0.0);
    assert!(matches!(
        rt.state.events.last(),
        Some(RecognizerOutput::Pan { phase: GesturePhase::Ended, cancelled: true, .. })
    ));
    assert!(!rt.touching());

    // 3. tx.cancel_pointer() inside Pan::Began delivers cancelled Ended immediately and drops queued Moved.
    rt.state.events.clear();
    rt.state.cancel_on_began = true;
    rt.pointer_down(50.0, 50.0);
    rt.pointer_move(80.0, 50.0); // queues Began + Moved
    rt.frame(0.0);
    assert_eq!(rt.state.events.len(), 2, "queued Moved after tx.cancel_pointer must be dropped");
    assert!(matches!(rt.state.events[0], RecognizerOutput::Pan { phase: GesturePhase::Began, .. }));
    assert!(matches!(
        rt.state.events[1],
        RecognizerOutput::Pan { phase: GesturePhase::Ended, cancelled: true, .. }
    ));
}

#[test]
fn unmount_hidden_disabled_inert_and_modal_cancel_active_arena_cleanly() {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Mode {
        Live,
        Unmounted,
        Hidden,
        Disabled,
        Inert,
        Modal,
    }
    struct S {
        mode: Mode,
        events: Vec<RecognizerOutput>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = el().w_full().h_full();
        if s.mode != Mode::Unmounted {
            let mut item = el().key("item").size(200.0, 200.0).on_gesture_arena(
                |arena| {
                    arena.add(TapRecognizer::exclusive());
                    arena.add(DoubleTapRecognizer::new());
                    arena.add(PanRecognizer::new());
                },
                |s: &mut S, out, _| s.events.push(out.output),
            );
            match s.mode {
                Mode::Hidden => item = item.opacity(0.0),
                Mode::Disabled => item = item.disabled(true),
                Mode::Inert => item = item.inert(),
                Mode::Live | Mode::Unmounted | Mode::Modal => {}
            }
            root = root.child(item);
        }
        if s.mode == Mode::Modal {
            root = root.child(el().key("dialog").size(200.0, 200.0).modal_trap());
        }
        root
    }

    for transition in [Mode::Unmounted, Mode::Hidden, Mode::Disabled, Mode::Inert, Mode::Modal] {
        // Active pan stream receives cancelled Ended via live or fallback handler.
        let mut rt = Runtime::new(
            S { mode: Mode::Live, events: Vec::new() },
            view,
            (200.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.pointer_down(50.0, 50.0);
        rt.pointer_move(80.0, 50.0);
        rt.frame(0.0);
        assert!(rt.state.events.iter().any(|o| matches!(o, RecognizerOutput::Pan { phase: GesturePhase::Began, .. })));

        rt.update(|s, _| s.mode = transition);
        rt.frame(0.0); // commit triggers sync_held_gesture_arena -> queues cancel
        rt.frame(0.0); // drains queued cancel via fallback/live handler
        assert!(
            matches!(
                rt.state.events.last(),
                Some(RecognizerOutput::Pan { phase: GesturePhase::Ended, cancelled: true, .. })
            ),
            "transition {transition:?} must deliver cancelled Pan::Ended; got {:?}",
            rt.state.events
        );

        // Held double-tap window cancels cleanly with zero spurious Tap after deadline.
        let mut rt_held = Runtime::new(
            S { mode: Mode::Live, events: Vec::new() },
            view,
            (200.0, 200.0),
            Env::new(true, 1.0),
        );
        rt_held.frame(0.0);
        rt_held.pointer_down(50.0, 50.0);
        rt_held.pointer_up(50.0, 50.0);
        assert!(rt_held.next_wake().is_some());
        rt_held.update(|s, _| s.mode = transition);
        rt_held.frame(0.0);
        assert_eq!(rt_held.next_wake(), None, "transition {transition:?} must clear held deadline");
        rt_held.frame(1.0);
        assert!(
            rt_held.state.events.is_empty(),
            "transition {transition:?} must not fire stale Tap"
        );
    }
}

#[test]
fn commit_time_sole_survivor_promotion_cancels_legacy_drag_and_scroll() {
    // 1. Mouse: unmounting an inner pending contender promotes outer's PanRecognizer during commit
    // and cancels legacy on_drag immediately so drag and arena pan never run concurrently.
    struct DragState {
        show_inner: bool,
        pan_phases: Vec<(GesturePhase, bool)>,
        legacy_drag_phases: Vec<(Phase, bool)>,
    }

    fn drag_view(s: &DragState, _: &mut Cx<DragState>) -> El {
        let mut outer = el()
            .key("outer")
            .size(200.0, 200.0)
            .on_drag(|s: &mut DragState, d: &mut Drag, _| {
                s.legacy_drag_phases.push((d.phase, d.cancelled()));
            })
            .on_gesture_arena(
                |arena| {
                    arena.add(PanRecognizer::new());
                },
                |s: &mut DragState, out, _| {
                    if let RecognizerOutput::Pan { phase, cancelled, .. } = out.output {
                        s.pan_phases.push((phase, cancelled));
                    }
                },
            );
        if s.show_inner {
            outer = outer.child(el().key("inner").size(200.0, 200.0).on_gesture_arena(
                |arena| {
                    arena.add(TapRecognizer::exclusive());
                },
                |_: &mut DragState, _, _| {},
            ));
        }
        outer
    }

    let mut rt = Runtime::new(
        DragState { show_inner: true, pan_phases: Vec::new(), legacy_drag_phases: Vec::new() },
        drag_view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.pointer_down(100.0, 100.0);
    // Commit removes inner while pointer is still held -> promotes outer PanRecognizer and
    // cancels legacy on_drag immediately.
    rt.update(|s, _| s.show_inner = false);
    rt.frame(0.0);
    rt.pointer_move(140.0, 100.0);
    rt.pointer_up(140.0, 100.0);
    rt.frame(0.0);

    assert_eq!(
        rt.state.legacy_drag_phases,
        vec![(Phase::Down, false), (Phase::Up, true)],
        "promoted arena survivor must cancel legacy on_drag before any Move runs"
    );
    assert!(rt.state.pan_phases.iter().any(|&(p, c)| p == GesturePhase::Began && !c));
    assert!(rt.state.pan_phases.iter().any(|&(p, c)| p == GesturePhase::Moved && !c));
    assert_eq!(rt.state.pan_phases.last(), Some(&(GesturePhase::Ended, false)));

    // 2. Touch + ScrollView: unmounting inner contender promotes outer PanRecognizer and cancels
    // legacy touch scroll so vertical drag streams only to the promoted arena pan.
    struct ScrollState {
        show_inner: bool,
        pan_phases: Vec<(GesturePhase, bool)>,
    }

    fn scroll_view(s: &ScrollState, _: &mut Cx<ScrollState>) -> El {
        let mut content = el().key("content").w_full().h(800.0).on_gesture_arena(
            |arena| {
                arena.add(PanRecognizer::new());
            },
            |s: &mut ScrollState, out, _| {
                if let RecognizerOutput::Pan { phase, cancelled, .. } = out.output {
                    s.pan_phases.push((phase, cancelled));
                }
            },
        );
        if s.show_inner {
            content = content.child(el().key("inner").w_full().h(800.0).on_gesture_arena(
                |arena| {
                    arena.add(TapRecognizer::exclusive());
                },
                |_: &mut ScrollState, _, _| {},
            ));
        }
        col()
            .key("list")
            .size(200.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(content)
    }

    let mut rt_scroll = Runtime::new(
        ScrollState { show_inner: true, pan_phases: Vec::new() },
        scroll_view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt_scroll.frame(0.0);
    rt_scroll.touch(1, TouchPhase::Started, 100.0, 150.0, 0.0);
    rt_scroll.update(|s, _| s.show_inner = false);
    rt_scroll.frame(0.0);
    rt_scroll.touch(1, TouchPhase::Moved, 100.0, 90.0, 0.02);
    rt_scroll.touch(1, TouchPhase::Moved, 100.0, 50.0, 0.04);
    rt_scroll.touch(1, TouchPhase::Ended, 100.0, 50.0, 0.06);
    rt_scroll.frame(1.0 / 60.0);

    assert!(rt_scroll.state.pan_phases.iter().any(|&(p, c)| p == GesturePhase::Began && !c));
    assert!(rt_scroll.state.pan_phases.iter().any(|&(p, c)| p == GesturePhase::Moved && !c));
    assert_eq!(rt_scroll.state.pan_phases.last(), Some(&(GesturePhase::Ended, false)));
    assert!(
        scroll_offset(&rt_scroll, "list").abs() < 0.01,
        "promoted arena survivor must cancel legacy ScrollView pan; offset was {}",
        scroll_offset(&rt_scroll, "list")
    );
    assert!(!rt_scroll.touching());
}

#[test]
fn held_window_press_two_hands_off_to_pan_long_press_and_pinch_rotate() {
    #[derive(Default)]
    struct S {
        events: Vec<RecognizerOutput>,
        legacy_drag: Vec<(Phase, bool)>,
    }
    let tap_then_hold = |rt: &mut Runtime<S>| {
        rt.frame(0.0);
        rt.pointer_down(50.0, 50.0);
        rt.pointer_up(50.0, 50.0);
        rt.frame(0.10);
    };

    // 1. Tap 1 + Press 2 Pan within 350ms Held window commits Tap 1, streams Pan, and cancels legacy drag.
    fn pan_view(_: &S, _: &mut Cx<S>) -> El {
        el().key("pad").size(200.0, 200.0)
            .on_drag(|s: &mut S, d: &mut Drag, _| s.legacy_drag.push((d.phase, d.cancelled())))
            .on_gesture_arena(|a| {
                a.add(TapRecognizer::exclusive());
                a.add(DoubleTapRecognizer::new());
                a.add(PanRecognizer::new());
                a.add(LongPressRecognizer::new());
            }, |s: &mut S, out, _| s.events.push(out.output))
    }
    let mut rt = Runtime::new(S::default(), pan_view, (200.0, 200.0), Env::new(true, 1.0));
    tap_then_hold(&mut rt);
    rt.pointer_down(52.0, 50.0);
    rt.pointer_move(90.0, 50.0);
    rt.pointer_move(120.0, 50.0);
    rt.pointer_up(120.0, 50.0);
    rt.frame(0.0);
    assert!(matches!(rt.state.events.first(), Some(RecognizerOutput::Tap { .. })));
    assert!(rt.state.events.iter().any(|o| matches!(o, RecognizerOutput::Pan { phase: GesturePhase::Began, .. })));
    assert!(rt.state.events.iter().any(|o| matches!(o, RecognizerOutput::Pan { phase: GesturePhase::Moved, .. })));
    assert!(matches!(rt.state.events.last(), Some(RecognizerOutput::Pan { phase: GesturePhase::Ended, cancelled: false, .. })));
    assert!(!rt.state.events.iter().any(|o| matches!(o, RecognizerOutput::DoubleTap { .. })));
    assert_eq!(rt.state.legacy_drag.last(), Some(&(Phase::Up, true)));

    // 2a. Tap 1 + Press 2 Hold (default 0.50s LongPress after 0.35s DoubleTap hold expiry) fires Tap 1 + LongPress.
    let mut rt_lp = Runtime::new(S::default(), pan_view, (200.0, 200.0), Env::new(true, 1.0));
    tap_then_hold(&mut rt_lp);
    rt_lp.pointer_down(50.0, 50.0);
    let wake1 = rt_lp.next_wake().expect("DoubleTap SecondDown deadline");
    rt_lp.frame(wake1.as_secs_f64() + 1e-6);
    assert!(matches!(rt_lp.state.events.as_slice(), [RecognizerOutput::Tap { .. }]));
    let wake2 = rt_lp.next_wake().expect("promoted standby LongPress deadline");
    rt_lp.frame(wake2.as_secs_f64() + 1e-6);
    assert!(matches!(rt_lp.state.events.as_slice(), [RecognizerOutput::Tap { .. }, RecognizerOutput::LongPress { .. }]));
    rt_lp.pointer_up(50.0, 50.0);
    rt_lp.frame(0.0);

    // 2b. Short standby LongPress (0.20s) winning while DoubleTap is still Pending rejects DoubleTap so Tap 1 + LongPress fire.
    fn short_lp_view(_: &S, _: &mut Cx<S>) -> El {
        el().key("pad").size(200.0, 200.0).on_gesture_arena(|a| {
            a.add(TapRecognizer::exclusive());
            a.add(DoubleTapRecognizer::new().with_max_duration(None));
            a.add(LongPressRecognizer::new().with_delay(0.20));
        }, |s: &mut S, out, _| s.events.push(out.output))
    }
    let mut rt_short = Runtime::new(S::default(), short_lp_view, (200.0, 200.0), Env::new(true, 1.0));
    tap_then_hold(&mut rt_short);
    rt_short.pointer_down(50.0, 50.0);
    let wake_lp = rt_short.next_wake().expect("standby LongPress deadline forwarded");
    assert!((wake_lp.as_secs_f64() - 0.20).abs() < 1e-6);
    rt_short.frame(wake_lp.as_secs_f64() + 1e-6);
    assert!(matches!(rt_short.state.events.as_slice(), [RecognizerOutput::Tap { .. }, RecognizerOutput::LongPress { .. }]));
    rt_short.pointer_up(50.0, 50.0);
    rt_short.frame(0.0);

    // 3. Tap 1 + Press 2 two-finger PinchRotate commits Tap 1 and streams Pinch.
    fn pinch_view(_: &S, _: &mut Cx<S>) -> El {
        el().key("pad").size(200.0, 200.0).on_gesture_arena(|a| {
            a.add(TapRecognizer::exclusive());
            a.add(DoubleTapRecognizer::new());
            a.add(PinchRotateRecognizer::pinch_only());
        }, |s: &mut S, out, _| s.events.push(out.output))
    }
    let mut rt_pinch = Runtime::new(S::default(), pinch_view, (200.0, 200.0), Env::new(true, 1.0));
    rt_pinch.frame(0.0);
    rt_pinch.touch(1, TouchPhase::Started, 60.0, 100.0, 0.0);
    rt_pinch.touch(1, TouchPhase::Ended, 60.0, 100.0, 0.04);
    rt_pinch.frame(0.08);
    rt_pinch.touch(2, TouchPhase::Started, 60.0, 100.0, 0.12);
    rt_pinch.touch(3, TouchPhase::Started, 120.0, 100.0, 0.14);
    rt_pinch.touch(3, TouchPhase::Moved, 160.0, 100.0, 0.16);
    rt_pinch.touch(3, TouchPhase::Ended, 160.0, 100.0, 0.18);
    rt_pinch.touch(2, TouchPhase::Ended, 60.0, 100.0, 0.19);
    rt_pinch.frame(0.0);
    assert!(matches!(rt_pinch.state.events.first(), Some(RecognizerOutput::Tap { .. })));
    assert!(rt_pinch.state.events.iter().any(|o| matches!(o, RecognizerOutput::Pinch { phase: GesturePhase::Began, .. })));
    assert!(matches!(rt_pinch.state.events.last(), Some(RecognizerOutput::Pinch { phase: GesturePhase::Ended, cancelled: false, .. })));

    // 4. Normal double tap still emits ONLY DoubleTap (standby dropped with zero ghost outputs).
    let mut rt_dbl = Runtime::new(S::default(), pan_view, (200.0, 200.0), Env::new(true, 1.0));
    tap_then_hold(&mut rt_dbl);
    rt_dbl.pointer_down(52.0, 50.0);
    rt_dbl.pointer_up(52.0, 50.0);
    rt_dbl.frame(0.0);
    assert!(matches!(rt_dbl.state.events.as_slice(), [RecognizerOutput::DoubleTap { .. }]));
    assert_eq!(rt_dbl.next_wake(), None);
}

#[test]
fn held_window_press_two_hands_off_without_exclusive_tap() {
    #[derive(Default)]
    struct S { events: Vec<RecognizerOutput> }
    let tap_then_hold = |rt: &mut Runtime<S>| {
        rt.frame(0.0);
        rt.pointer_down(50.0, 50.0);
        rt.pointer_up(50.0, 50.0);
        rt.frame(0.10);
    };

    // 1. DoubleTap + Pan (no exclusive Tap): Press 2 drag streams Pan; quick tap 2 still emits DoubleTap.
    fn dbl_pan(_: &S, _: &mut Cx<S>) -> El {
        el().key("pad").size(200.0, 200.0).on_gesture_arena(|a| {
            a.add(DoubleTapRecognizer::new());
            a.add(PanRecognizer::new());
        }, |s: &mut S, out, _| s.events.push(out.output))
    }
    let mut rt_pan = Runtime::new(S::default(), dbl_pan, (200.0, 200.0), Env::new(true, 1.0));
    tap_then_hold(&mut rt_pan);
    rt_pan.pointer_down(52.0, 50.0);
    rt_pan.pointer_move(95.0, 50.0);
    rt_pan.pointer_up(95.0, 50.0);
    rt_pan.frame(0.0);
    assert!(rt_pan.state.events.iter().any(|o| matches!(o, RecognizerOutput::Pan { phase: GesturePhase::Began, .. })));
    assert!(matches!(rt_pan.state.events.last(), Some(RecognizerOutput::Pan { phase: GesturePhase::Ended, cancelled: false, .. })));
    assert!(!rt_pan.state.events.iter().any(|o| matches!(o, RecognizerOutput::DoubleTap { .. })));

    rt_pan.state.events.clear();
    tap_then_hold(&mut rt_pan);
    rt_pan.pointer_down(52.0, 50.0);
    rt_pan.pointer_up(52.0, 50.0);
    rt_pan.frame(0.0);
    assert!(matches!(rt_pan.state.events.as_slice(), [RecognizerOutput::DoubleTap { .. }]));

    // 2. DoubleTap + LongPress (no exclusive Tap): Press 2 hold fires LongPress.
    fn dbl_lp(_: &S, _: &mut Cx<S>) -> El {
        el().key("pad").size(200.0, 200.0).on_gesture_arena(|a| {
            a.add(DoubleTapRecognizer::new());
            a.add(LongPressRecognizer::new());
        }, |s: &mut S, out, _| s.events.push(out.output))
    }
    let mut rt_lp = Runtime::new(S::default(), dbl_lp, (200.0, 200.0), Env::new(true, 1.0));
    tap_then_hold(&mut rt_lp);
    rt_lp.pointer_down(50.0, 50.0);
    let w1 = rt_lp.next_wake().expect("DoubleTap SecondDown deadline");
    rt_lp.frame(w1.as_secs_f64() + 1e-6);
    assert!(rt_lp.state.events.is_empty());
    let w2 = rt_lp.next_wake().expect("standby LongPress deadline");
    rt_lp.frame(w2.as_secs_f64() + 1e-6);
    assert!(matches!(rt_lp.state.events.as_slice(), [RecognizerOutput::LongPress { .. }]));
    rt_lp.pointer_up(50.0, 50.0);
    rt_lp.frame(0.0);

    // 3. DoubleTap + PinchRotate (no exclusive Tap): Press 2 two-finger pinch streams Pinch.
    fn dbl_pinch(_: &S, _: &mut Cx<S>) -> El {
        el().key("pad").size(200.0, 200.0).on_gesture_arena(|a| {
            a.add(DoubleTapRecognizer::new());
            a.add(PinchRotateRecognizer::pinch_only());
        }, |s: &mut S, out, _| s.events.push(out.output))
    }
    let mut rt_pinch = Runtime::new(S::default(), dbl_pinch, (200.0, 200.0), Env::new(true, 1.0));
    rt_pinch.frame(0.0);
    rt_pinch.touch(1, TouchPhase::Started, 60.0, 100.0, 0.0);
    rt_pinch.touch(1, TouchPhase::Ended, 60.0, 100.0, 0.04);
    rt_pinch.frame(0.08);
    rt_pinch.touch(2, TouchPhase::Started, 60.0, 100.0, 0.12);
    rt_pinch.touch(3, TouchPhase::Started, 120.0, 100.0, 0.14);
    rt_pinch.touch(3, TouchPhase::Moved, 160.0, 100.0, 0.16);
    rt_pinch.touch(3, TouchPhase::Ended, 160.0, 100.0, 0.18);
    rt_pinch.touch(2, TouchPhase::Ended, 60.0, 100.0, 0.19);
    rt_pinch.frame(0.0);
    assert!(rt_pinch.state.events.iter().any(|o| matches!(o, RecognizerOutput::Pinch { phase: GesturePhase::Began, .. })));
    assert!(matches!(rt_pinch.state.events.last(), Some(RecognizerOutput::Pinch { phase: GesturePhase::Ended, cancelled: false, .. })));
    assert!(!rt_pinch.state.events.iter().any(|o| matches!(o, RecognizerOutput::DoubleTap { .. })));
}
