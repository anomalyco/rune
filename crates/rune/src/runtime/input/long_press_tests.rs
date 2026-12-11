use std::rc::Rc;
use std::time::Duration;

use crate::runtime::PrimaryPointer;
use crate::runtime::touch_input::{TouchHoldCommand, TouchHoldPolicy, TouchPhase};
use crate::{
    Cx, Drag, DragHandler, El, Env, Key, KeyEvent, Mods, Phase, PointerEvent, PointerHandler,
    Runtime, Tx, col, el,
};

#[derive(Default)]
struct BasicState {
    presses: usize,
    doubles: usize,
    secondary: usize,
    long_presses: Vec<(PointerEvent, Option<PointerEvent>)>,
}

fn basic_view(_: &BasicState, _: &mut Cx<BasicState>) -> El {
    col().size(200.0, 200.0).child(
        el().key("card")
            .absolute(20.0, 30.0)
            .size(100.0, 80.0)
            .on_press(|s: &mut BasicState| s.presses += 1)
            .on_double_press(|s: &mut BasicState| s.doubles += 1)
            .on_secondary_press(|s: &mut BasicState, _, _| s.secondary += 1)
            .on_long_press(|s: &mut BasicState, ev, tx| {
                s.long_presses.push((ev, tx.press_point()));
            }),
    )
}

#[test]
fn el_and_tx_sizes_stay_within_budget() {
    assert_eq!(std::mem::size_of::<El>(), 160, "El must remain 160 bytes");
    assert!(
        std::mem::size_of::<Tx>() <= 400,
        "Tx must remain <= 400 bytes, got {}",
        std::mem::size_of::<Tx>()
    );
}

#[test]
fn mouse_long_press_fires_once_schedules_next_wake_and_suppresses_clicks() {
    let mut rt = Runtime::new(BasicState::default(), basic_view, (200.0, 200.0), Env::default());
    rt.frame(0.0);
    assert_eq!(rt.next_wake(), None);

    rt.pointer_down(60.0, 55.0);
    assert_eq!(rt.next_wake(), Some(Duration::from_millis(500)));

    rt.frame(0.25);
    assert!(rt.state.long_presses.is_empty());
    assert_eq!(rt.next_wake(), Some(Duration::from_millis(250)));

    rt.frame(0.125);
    assert!(rt.state.long_presses.is_empty());

    rt.frame(0.125);
    assert_eq!(rt.state.long_presses.len(), 1);
    let (ev, tx_pt) = rt.state.long_presses[0];
    assert_eq!((ev.x, ev.y, ev.w, ev.h), (40.0, 25.0, 100.0, 80.0));
    assert_eq!((ev.window_x, ev.window_y), (60.0, 55.0));
    assert!(ev.pressing);
    assert!(!ev.touch());
    assert_eq!(tx_pt, Some(ev));
    assert_eq!(rt.next_wake(), None);

    // Staying held past threshold never fires twice.
    rt.frame(1.0);
    assert_eq!(rt.state.long_presses.len(), 1);

    // Release after long press suppresses on_press, on_double_press, and on_secondary_press.
    rt.pointer_up(60.0, 55.0);
    rt.frame(0.0);
    assert_eq!((rt.state.presses, rt.state.doubles, rt.state.secondary), (0, 0, 0));

    // A quick click right after a long press is a single press, not a double press.
    rt.pointer_down(60.0, 55.0);
    rt.pointer_up(60.0, 55.0);
    rt.frame(0.05);
    assert_eq!((rt.state.presses, rt.state.doubles), (1, 0));

    // Right-click remains decoupled and fires on_secondary_press.
    rt.secondary_down(60.0, 55.0);
    rt.secondary_up(60.0, 55.0);
    rt.frame(0.0);
    assert_eq!(rt.state.secondary, 1);
    assert_eq!(rt.state.long_presses.len(), 1);
}

#[test]
fn mouse_long_press_cancels_on_early_release_slop_blur_leave_and_second_button() {
    let mut rt = Runtime::new(BasicState::default(), basic_view, (200.0, 200.0), Env::default());
    rt.frame(0.0);

    // 1. Early release fires click and cancels wake.
    rt.pointer_down(60.0, 55.0);
    rt.frame(0.25);
    rt.pointer_up(60.0, 55.0);
    assert_eq!(rt.next_wake(), None);
    rt.frame(0.5);
    assert_eq!((rt.state.presses, rt.state.long_presses.len()), (1, 0));

    // 2. Sub-slop drift keeps timer armed and reports latest resting position.
    rt.pointer_down(60.0, 55.0);
    rt.pointer_move(62.0, 56.0);
    assert!(rt.next_wake().is_some());
    rt.frame(0.5);
    assert_eq!(rt.state.long_presses.len(), 1);
    assert_eq!((rt.state.long_presses[0].0.window_x, rt.state.long_presses[0].0.window_y), (62.0, 56.0));
    rt.pointer_up(62.0, 56.0);
    rt.frame(0.0);

    // 3. Moving past CLICK_SLOP cancels permanently even when returning to origin.
    rt.pointer_down(60.0, 55.0);
    rt.pointer_move(66.0, 55.0);
    assert_eq!(rt.next_wake(), None);
    rt.pointer_move(60.0, 55.0);
    rt.frame(0.75);
    assert_eq!(rt.state.long_presses.len(), 1);
    rt.pointer_up(60.0, 55.0);
    rt.frame(0.0);

    // 4. Window blur cancels armed hold.
    rt.window_focus(true);
    rt.frame(0.0);
    rt.pointer_down(60.0, 55.0);
    assert!(rt.next_wake().is_some());
    rt.window_focus(false);
    assert_eq!(rt.next_wake(), None);
    rt.frame(0.75);
    assert_eq!(rt.state.long_presses.len(), 1);

    // 5. cancel_pointer cancels armed hold.
    rt.window_focus(true);
    rt.frame(0.0);
    rt.pointer_down(60.0, 55.0);
    rt.cancel_pointer();
    assert_eq!(rt.next_wake(), None);
    rt.frame(0.75);
    assert_eq!(rt.state.long_presses.len(), 1);

    // 6. pointer_leave cancels armed hold.
    rt.pointer_down(60.0, 55.0);
    rt.core_mut().pointer_leave();
    assert_eq!(rt.next_wake(), None);
    rt.frame(0.75);
    assert_eq!(rt.state.long_presses.len(), 1);
    rt.pointer_up(60.0, 55.0);
    rt.frame(0.0);

    // 7. Chorded secondary press cancels armed primary hold.
    rt.pointer_down(60.0, 55.0);
    assert!(rt.next_wake().is_some());
    rt.secondary_down(60.0, 55.0);
    assert_eq!(rt.next_wake(), None);
    rt.frame(0.75);
    assert_eq!(rt.state.long_presses.len(), 1);
    rt.secondary_up(60.0, 55.0);
    rt.pointer_up(60.0, 55.0);
    rt.frame(0.0);
}

#[test]
fn touch_and_pen_long_press_fire_and_cancel_cleanly() {
    let mut rt = Runtime::new(BasicState::default(), basic_view, (200.0, 200.0), Env::default());
    rt.frame(0.0);

    // 1. Touch hold fires once with touch() == true, enters Menu mode, and suppresses tap/secondary.
    rt.touch(1, TouchPhase::Started, 60.0, 55.0, 0.0);
    assert_eq!(rt.next_wake(), Some(Duration::from_millis(500)));
    rt.frame(0.25);
    assert!(rt.state.long_presses.is_empty());
    rt.frame(0.25);
    assert_eq!(rt.state.long_presses.len(), 1);
    assert!(rt.state.long_presses[0].0.touch());
    assert!(rt.core().touch_in_menu());
    assert_eq!(rt.next_wake(), None);
    rt.touch(1, TouchPhase::Ended, 60.0, 55.0, 0.6);
    rt.frame(0.0);
    assert_eq!((rt.state.presses, rt.state.secondary), (0, 0));

    // 2. Early release is a tap.
    rt.touch(2, TouchPhase::Started, 60.0, 55.0, 1.0);
    rt.frame(0.25);
    rt.touch(2, TouchPhase::Ended, 60.0, 55.0, 1.25);
    assert_eq!(rt.next_wake(), None);
    rt.frame(0.5);
    assert_eq!((rt.state.presses, rt.state.long_presses.len()), (1, 1));

    // 3. Movement past TOUCH_SLOP cancels touch hold.
    rt.touch(3, TouchPhase::Started, 60.0, 55.0, 2.0);
    rt.touch(3, TouchPhase::Moved, 75.0, 55.0, 2.05);
    assert_eq!(rt.next_wake(), None);
    rt.frame(0.75);
    assert_eq!(rt.state.long_presses.len(), 1);
    rt.touch(3, TouchPhase::Ended, 75.0, 55.0, 2.8);
    rt.frame(0.0);

    // 4. TouchPhase::Cancelled cancels touch hold.
    rt.touch(4, TouchPhase::Started, 60.0, 55.0, 3.0);
    assert!(rt.next_wake().is_some());
    rt.touch(4, TouchPhase::Cancelled, 60.0, 55.0, 3.1);
    assert_eq!(rt.next_wake(), None);
    rt.frame(0.75);
    assert_eq!(rt.state.long_presses.len(), 1);

    // 5. Windows pen via touch_with_pointer(PrimaryPointer::Hover) fires cleanly.
    {
        let (core, mut app) = rt.split_mut();
        core.touch_with_pointer(&mut app, 5, TouchPhase::Started, 60.0, 55.0, 4.0, PrimaryPointer::Hover);
    }
    assert_eq!(rt.next_wake(), Some(Duration::from_millis(500)));
    rt.frame(0.5);
    assert_eq!(rt.state.long_presses.len(), 2);
    {
        let (core, mut app) = rt.split_mut();
        core.touch_with_pointer(&mut app, 5, TouchPhase::Ended, 60.0, 55.0, 4.6, PrimaryPointer::Hover);
    }
    rt.frame(0.0);
    assert_eq!(rt.state.secondary, 0);
}

#[test]
fn configurable_delay_zero_reset_and_runtime_default() {
    #[derive(Default)]
    struct S {
        fast: usize,
        reset: usize,
        before: usize,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        col()
            .size(300.0, 100.0)
            .child(
                el().absolute(0.0, 0.0)
                    .size(100.0, 100.0)
                    .on_long_press(|s: &mut S, _, _| s.fast += 1)
                    .long_press_delay(Duration::from_millis(250)),
            )
            .child(
                el().absolute(100.0, 0.0)
                    .size(100.0, 100.0)
                    .long_press_delay(Duration::from_millis(125))
                    .on_long_press(|s: &mut S, _, _| s.before += 1),
            )
            .child(
                el().absolute(200.0, 0.0)
                    .size(100.0, 100.0)
                    .long_press_delay(Duration::from_millis(900))
                    .on_long_press(|s: &mut S, _, _| s.reset += 1)
                    .long_press_delay(Duration::ZERO),
            )
    }

    let mut rt = Runtime::new(S::default(), view, (300.0, 100.0), Env::default());
    rt.frame(0.0);

    // Mouse respects custom delay set after on_long_press.
    rt.pointer_down(50.0, 50.0);
    assert_eq!(rt.next_wake(), Some(Duration::from_millis(250)));
    rt.frame(0.25);
    assert_eq!(rt.state.fast, 1);
    rt.pointer_up(50.0, 50.0);
    rt.frame(0.0);

    // Touch respects custom delay set before on_long_press.
    rt.touch(1, TouchPhase::Started, 150.0, 50.0, 0.0);
    assert_eq!(rt.next_wake(), Some(Duration::from_millis(125)));
    rt.frame(0.125);
    assert_eq!(rt.state.before, 1);
    rt.touch(1, TouchPhase::Ended, 150.0, 50.0, 0.2);
    rt.frame(0.0);

    // Duration::ZERO clears override back to Runtime::touch_long_press().
    rt.set_touch_long_press(0.375);
    rt.pointer_down(250.0, 50.0);
    assert_eq!(rt.next_wake(), Some(Duration::from_millis(375)));
    rt.frame(0.375);
    assert_eq!(rt.state.reset, 1);
    rt.pointer_up(250.0, 50.0);
}

#[test]
fn precedence_and_drag_payload_and_secondary_resolution() {
    struct ResetGuard;
    impl Drop for ResetGuard {
        fn drop(&mut self) {
            crate::app_drag::reset_global_for_test();
        }
    }
    crate::app_drag::reset_global_for_test();
    let _reset = ResetGuard;

    #[derive(Clone, Debug, PartialEq)]
    struct Item(u32);

    #[derive(Default)]
    struct S {
        log: Vec<&'static str>,
        allow_child_payload: bool,
    }

    fn view(_: &S, _: &mut Cx<S>) -> El {
        col()
            .size(400.0, 100.0)
            // 1. Nested on_long_press: inner wins.
            .child(
                el().key("outer")
                    .absolute(0.0, 0.0)
                    .size(100.0, 100.0)
                    .on_long_press(|s: &mut S, _, _| s.log.push("outer"))
                    .child(
                        el().key("inner")
                            .size(50.0, 100.0)
                            .on_long_press(|s: &mut S, _, _| s.log.push("inner")),
                    ),
            )
            // 2. Parent on_long_press wins over child on_secondary_press on touch hold.
            .child(
                el().key("lp-parent")
                    .absolute(100.0, 0.0)
                    .size(100.0, 100.0)
                    .long_press_delay(Duration::from_millis(250))
                    .on_long_press(|s: &mut S, _, _| s.log.push("lp-parent"))
                    .child(
                        el().key("sec-child")
                            .size(100.0, 100.0)
                            .on_secondary_press(|s: &mut S, _, _| s.log.push("sec-child")),
                    ),
            )
            // 3. Same element has both drag_payload and on_long_press: on_long_press wins.
            .child(
                el().key("same-both")
                    .absolute(200.0, 0.0)
                    .size(100.0, 100.0)
                    .drag_payload(Item(1))
                    .on_long_press(|s: &mut S, _, _| s.log.push("same-lp")),
            )
            // 4. Child drag_payload inside parent on_long_press: child wins if Some, else parent lp.
            .child(
                el().key("payload-parent")
                    .absolute(300.0, 0.0)
                    .size(100.0, 100.0)
                    .on_long_press(|s: &mut S, _, _| s.log.push("payload-parent-lp"))
                    .on_secondary_press(|s: &mut S, _, _| s.log.push("payload-parent-sec"))
                    .child(
                        el().key("payload-child")
                            .size(100.0, 100.0)
                            .on_drag_payload(|st: &S| st.allow_child_payload.then(|| crate::app_drag::DragPayload::new(Item(2)))),
                    ),
            )
    }

    let mut rt = Runtime::new(S { log: Vec::new(), allow_child_payload: true }, view, (400.0, 100.0), Env::default());
    rt.frame(0.0);

    // 1. Inner wins over outer.
    rt.touch(1, TouchPhase::Started, 25.0, 50.0, 0.0);
    rt.frame(0.5);
    rt.touch(1, TouchPhase::Ended, 25.0, 50.0, 0.6);
    rt.frame(0.0);
    assert_eq!(rt.state.log, ["inner"]);

    // 2. Parent on_long_press wins over child on_secondary_press on touch hold; right-click still hits child.
    rt.touch(2, TouchPhase::Started, 150.0, 50.0, 1.0);
    assert_eq!(rt.next_wake(), Some(Duration::from_millis(250)));
    rt.frame(0.25);
    rt.touch(2, TouchPhase::Ended, 150.0, 50.0, 1.3);
    rt.frame(0.0);
    assert_eq!(rt.state.log, ["inner", "lp-parent"]);
    rt.secondary_down(150.0, 50.0);
    rt.secondary_up(150.0, 50.0);
    rt.frame(0.0);
    assert_eq!(rt.state.log, ["inner", "lp-parent", "sec-child"]);

    // 3. Same element: on_long_press beats drag_payload.
    rt.touch(3, TouchPhase::Started, 250.0, 50.0, 2.0);
    rt.frame(0.5);
    assert!(!rt.is_app_dragging());
    rt.touch(3, TouchPhase::Ended, 250.0, 50.0, 2.6);
    rt.frame(0.0);
    assert_eq!(rt.state.log, ["inner", "lp-parent", "sec-child", "same-lp"]);

    // 4a. Strict descendant drag_payload lifts when yielding Some.
    rt.touch(4, TouchPhase::Started, 350.0, 50.0, 3.0);
    rt.frame(0.5);
    assert!(rt.is_app_dragging());
    rt.touch(4, TouchPhase::Ended, 350.0, 50.0, 3.6);
    rt.frame(0.0);
    assert_eq!(rt.state.log, ["inner", "lp-parent", "sec-child", "same-lp"]);

    // 4b. Declining descendant on_drag_payload falls back to parent on_long_press (not secondary).
    rt.update(|s, _| s.allow_child_payload = false);
    rt.frame(0.0);
    rt.touch(5, TouchPhase::Started, 350.0, 50.0, 4.0);
    rt.frame(0.5);
    assert!(!rt.is_app_dragging());
    rt.touch(5, TouchPhase::Ended, 350.0, 50.0, 4.6);
    rt.frame(0.0);
    assert_eq!(rt.state.log, ["inner", "lp-parent", "sec-child", "same-lp", "payload-parent-lp"]);
}

#[test]
fn on_long_press_unblocks_touch_hold_on_drag_and_cancels_active_drag() {
    #[derive(Default)]
    struct S {
        events: Vec<&'static str>,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().key("draggable")
            .size(100.0, 100.0)
            .long_press_delay(Duration::from_millis(250))
            .on_drag(|s: &mut S, d: &mut Drag, _| match d.phase {
                Phase::Down => s.events.push("drag-down"),
                Phase::Move => s.events.push("drag-move"),
                Phase::Up if d.cancelled() => s.events.push("drag-cancel"),
                Phase::Up => s.events.push("drag-up"),
            })
            .on_long_press(|s: &mut S, _, _| s.events.push("long-press"))
    }

    let mut rt = Runtime::new(S::default(), view, (100.0, 100.0), Env::default());
    rt.frame(0.0);

    // Touch hold fires even with on_drag and no on_secondary_press, cancelling active on_drag first.
    rt.touch(1, TouchPhase::Started, 50.0, 50.0, 0.0);
    rt.frame(0.0);
    assert_eq!(rt.state.events, ["drag-down"]);
    assert_eq!(rt.next_wake(), Some(Duration::from_millis(250)));
    rt.frame(0.25);
    assert_eq!(rt.state.events, ["drag-down", "drag-cancel", "long-press"]);
    rt.touch(1, TouchPhase::Ended, 50.0, 50.0, 0.3);
    rt.frame(0.0);
    assert_eq!(rt.state.events, ["drag-down", "drag-cancel", "long-press"]);

    // Mouse hold also cancels active on_drag before firing on_long_press.
    rt.state.events.clear();
    rt.pointer_down(50.0, 50.0);
    rt.frame(0.0);
    rt.frame(0.25);
    assert_eq!(rt.state.events, ["drag-down", "drag-cancel", "long-press"]);
    rt.pointer_up(50.0, 50.0);
    rt.frame(0.0);
    assert_eq!(rt.state.events, ["drag-down", "drag-cancel", "long-press"]);

    // Moving past slop before deadline lets on_drag complete without firing on_long_press.
    rt.state.events.clear();
    rt.pointer_down(50.0, 50.0);
    rt.pointer_move(70.0, 50.0);
    rt.frame(0.5);
    rt.pointer_up(70.0, 50.0);
    rt.frame(0.0);
    assert_eq!(rt.state.events, ["drag-down", "drag-move", "drag-up"]);
}

#[test]
fn on_long_press_drag_lifecycle_data_escape_unmount_and_live_only() {
    #[derive(Default)]
    struct S {
        show: bool,
        lp_count: usize,
        drag: Vec<(Phase, f32, f32, f32, bool, bool, bool)>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let card = s.show.then(|| {
            el().key("drag-card")
                .absolute(10.0, 20.0)
                .size(100.0, 100.0)
                .long_press_delay(Duration::from_millis(250))
                .on_long_press(|s: &mut S, _, tx| {
                    s.lp_count += 1;
                    tx.live_only();
                })
                .on_long_press_drag(|s: &mut S, d: &mut Drag, tx| {
                    if d.phase == Phase::Down {
                        d.data = 7.0;
                    }
                    s.drag.push((d.phase, d.dx, d.dy, d.data, d.touch(), d.cancelled(), d.escaped()));
                    tx.live_only();
                })
        });
        col().size(200.0, 200.0).children(card)
    }

    let mut rt = Runtime::new(S { show: true, ..S::default() }, view, (200.0, 200.0), Env::default());
    rt.check_live_only(false);
    rt.frame(0.0);
    let base_commits = rt.stats.commits;

    // 1. Mouse: on_long_press + Down -> Move -> Up with persisted d.data and live_only().
    rt.pointer_down(40.0, 50.0);
    rt.frame(0.25);
    assert_eq!(rt.state.lp_count, 1);
    assert_eq!(rt.state.drag, [(Phase::Down, 0.0, 0.0, 7.0, false, false, false)]);
    assert!(rt.pointer_captured());
    rt.pointer_move(65.0, 60.0);
    rt.frame(0.05);
    rt.pointer_up(65.0, 60.0);
    rt.frame(0.0);
    assert_eq!(
        rt.state.drag,
        [
            (Phase::Down, 0.0, 0.0, 7.0, false, false, false),
            (Phase::Move, 25.0, 10.0, 7.0, false, false, false),
            (Phase::Up, 25.0, 10.0, 7.0, false, false, false),
        ]
    );
    assert_eq!(rt.stats.commits, base_commits, "tx.live_only() skips view commits");

    // 2. Touch lift right after threshold emits Down -> Up with no spurious Move.
    rt.state.drag.clear();
    rt.touch(1, TouchPhase::Started, 40.0, 50.0, 1.0);
    rt.frame(0.25);
    assert!(!rt.core().touch_in_menu());
    rt.touch(1, TouchPhase::Ended, 40.0, 50.0, 1.3);
    rt.frame(0.0);
    assert_eq!(
        rt.state.drag,
        [
            (Phase::Down, 0.0, 0.0, 7.0, true, false, false),
            (Phase::Up, 0.0, 0.0, 7.0, true, false, false),
        ]
    );

    // 3. Escape cancels active drag with cancelled = true, escaped = true.
    rt.state.drag.clear();
    rt.pointer_down(40.0, 50.0);
    rt.frame(0.25);
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!(rt.state.drag.last(), Some(&(Phase::Up, 0.0, 0.0, 7.0, false, true, true)));
    rt.pointer_up(40.0, 50.0);
    rt.frame(0.0);
    assert_eq!(rt.state.drag.len(), 2, "release after Escape must not emit duplicate Up");

    // 4. Unmount mid-drag cancels with cancelled = true, escaped = false via fallback handler.
    rt.state.drag.clear();
    rt.pointer_down(40.0, 50.0);
    rt.frame(0.25);
    rt.update(|s, _| s.show = false);
    rt.frame(0.0);
    rt.frame(0.0);
    assert_eq!(rt.state.drag.last(), Some(&(Phase::Up, 0.0, 0.0, 7.0, false, true, false)));
    rt.pointer_up(40.0, 50.0);
    rt.frame(0.0);
    assert_eq!(rt.state.drag.len(), 2);
}

#[test]
fn unmount_and_disabled_prevent_firing_and_erased_handlers_preserve_rc() {
    #[derive(Default)]
    struct S {
        show: bool,
        disabled: bool,
        fired: usize,
        drag_phases: Vec<Phase>,
    }

    let ph = PointerHandler::new(|s: &mut S, _, _| s.fired += 1);
    let dh = DragHandler::new(|s: &mut S, d, _| s.drag_phases.push(d.phase));
    let built = el()
        .on_long_press_handler(ph.clone())
        .on_long_press_drag_handler(dh.clone());
    let spec = built.handlers.get().unwrap().long_press.as_ref().unwrap();
    assert!(Rc::ptr_eq(spec.on_press.as_ref().unwrap(), &ph.0));
    assert!(Rc::ptr_eq(spec.on_drag.as_ref().unwrap(), &dh.0));

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let ph = PointerHandler::new(|s: &mut S, _, _| s.fired += 1);
        let dh = DragHandler::new(|s: &mut S, d, _| s.drag_phases.push(d.phase));
        col()
            .size(100.0, 100.0)
            .on_secondary_press(|s: &mut S, _, _| s.fired += 100)
            .children(s.show.then(|| {
                el().key("target")
                    .size(100.0, 100.0)
                    .disabled(s.disabled)
                    .long_press_delay(Duration::from_millis(250))
                    .on_long_press_handler(ph)
                    .on_long_press_drag_handler(dh)
            }))
    }

    let mut rt = Runtime::new(S { show: true, disabled: false, ..S::default() }, view, (100.0, 100.0), Env::default());
    rt.frame(0.0);

    // Unmounting while touch hold is armed cancels timer and never falls through to secondary_press.
    rt.touch(1, TouchPhase::Started, 50.0, 50.0, 0.0);
    assert_eq!(rt.next_wake(), Some(Duration::from_millis(250)));
    rt.update(|s, _| s.show = false);
    rt.frame(0.0);
    assert_eq!(rt.next_wake(), None);
    rt.frame(0.5);
    assert_eq!(rt.state.fired, 0);
    rt.touch(1, TouchPhase::Ended, 50.0, 50.0, 0.6);
    rt.frame(0.0);

    // Disabled target never arms mouse or touch long press.
    rt.update(|s, _| {
        s.show = true;
        s.disabled = true;
    });
    rt.frame(0.0);
    rt.pointer_down(50.0, 50.0);
    assert_eq!(rt.next_wake(), None);
    rt.frame(0.5);
    assert_eq!(rt.state.fired, 0);
    rt.pointer_up(50.0, 50.0);
    rt.frame(0.0);

    // Re-enabled target fires both erased handlers.
    rt.update(|s, _| s.disabled = false);
    rt.frame(0.0);
    rt.pointer_down(50.0, 50.0);
    rt.frame(0.25);
    rt.pointer_up(50.0, 50.0);
    rt.frame(0.0);
    assert_eq!(rt.state.fired, 1);
    assert_eq!(rt.state.drag_phases, [Phase::Down, Phase::Up]);
}

#[test]
fn web_host_context_menu_policy_uses_confirming_timer_for_long_press_targets() {
    #[derive(Default)]
    struct S {
        lp: usize,
        sec: usize,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        col()
            .size(200.0, 100.0)
            .child(
                el().key("lp")
                    .absolute(0.0, 0.0)
                    .size(100.0, 100.0)
                    .long_press_delay(Duration::from_millis(250))
                    .on_long_press(|s: &mut S, _, _| s.lp += 1)
                    .on_secondary_press(|s: &mut S, _, _| s.sec += 1),
            )
            .child(
                el().key("sec-only")
                    .absolute(100.0, 0.0)
                    .size(100.0, 100.0)
                    .on_secondary_press(|s: &mut S, _, _| s.sec += 1),
            )
    }

    let mut rt = Runtime::new(S::default(), view, (200.0, 100.0), Env::default());
    rt.core_mut().set_touch_hold_policy(TouchHoldPolicy::HostContextMenu);
    rt.frame(0.0);

    // Explicit on_long_press arms Rune's own 250ms ConfirmingTimer and ignores browser contextmenu.
    rt.touch(1, TouchPhase::Started, 50.0, 50.0, 0.0);
    assert_eq!(rt.wake_deadline(), Some(0.25));
    let ignored = {
        let (core, app) = rt.split_mut();
        core.host_touch_hold(&app, 1)
    };
    assert!(!ignored, "browser contextmenu must not fire an explicit on_long_press target");
    rt.frame(0.25);
    let Some(TouchHoldCommand::Confirm(attempt)) = rt.core_mut().take_touch_hold_command() else {
        panic!("expected ConfirmHold command at 0.25s under HostContextMenu");
    };
    let confirmed = {
        let (core, app) = rt.split_mut();
        core.confirm_touch_hold(&app, attempt)
    };
    assert!(confirmed);
    rt.frame(0.0);
    assert_eq!((rt.state.lp, rt.state.sec), (1, 0));
    rt.touch(1, TouchPhase::Ended, 50.0, 50.0, 0.3);
    rt.frame(0.0);

    // Plain on_secondary_press sibling still uses HOST_HOLD_FALLBACK + host_touch_hold.
    let now = rt.clock();
    rt.touch(2, TouchPhase::Started, 150.0, 50.0, now);
    assert!(rt.wake_deadline().unwrap() >= now + 1.6);
    let fired = {
        let (core, app) = rt.split_mut();
        core.host_touch_hold(&app, 2)
    };
    assert!(fired);
    rt.frame(0.0);
    assert_eq!((rt.state.lp, rt.state.sec), (1, 1));
    rt.touch(2, TouchPhase::Ended, 150.0, 50.0, now + 0.1);
}

#[test]
fn active_long_press_drag_preserves_capture_hover_within_cursor_and_stamp() {
    use crate::runtime::motion::props::P_HOVER;
    use crate::{Color, Cursor};

    #[derive(Default)]
    struct S {
        show_card: bool,
        drag_phases: Vec<Phase>,
        bg_hovered_in_tx: Vec<bool>,
        group_hover: Vec<bool>,
        card_hover: Vec<bool>,
        bg_on_hover: usize,
        bg_hover_change: Vec<bool>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col().size(240.0, 120.0);
        if s.show_card {
            root = root.child(
                col()
                    .key("card-group")
                    .absolute(0.0, 0.0)
                    .size(100.0, 100.0)
                    .on_hover_change(|s: &mut S, inside, _| s.group_hover.push(inside))
                    .child(
                        el().key("drag-card")
                            .size(100.0, 100.0)
                            .cursor(Cursor::Grabbing)
                            .long_press_delay(Duration::from_millis(250))
                            .on_hover_change(|s: &mut S, inside, _| s.card_hover.push(inside))
                            .on_long_press_drag(|s: &mut S, d: &mut Drag, tx| {
                                s.drag_phases.push(d.phase);
                                s.bg_hovered_in_tx.push(tx.is_hovered("bg"));
                            }),
                    ),
            );
        }
        root.child(
            el().key("bg")
                .absolute(120.0, 0.0)
                .size(100.0, 100.0)
                .hover(Color::WHITE)
                .cursor(Cursor::Pointer)
                .on_hover(|s: &mut S| s.bg_on_hover += 1)
                .on_hover_change(|s: &mut S, inside, _| s.bg_hover_change.push(inside)),
        )
    }

    let bg_hover_target = |rt: &Runtime<S>| -> f32 {
        let id = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("bg")).unwrap().id;
        rt.scene.store().target(id, P_HOVER).unwrap_or(0.0)
    };

    let mut rt = Runtime::new(S { show_card: true, ..S::default() }, view, (240.0, 120.0), Env::default());
    rt.frame(0.0);

    // Hover card before pressing.
    rt.pointer_move(40.0, 40.0);
    rt.frame(0.0);
    assert_eq!(rt.state.group_hover, [true]);
    assert_eq!(rt.state.card_hover, [true]);
    assert_eq!(rt.cursor(), Cursor::Grabbing);
    let stamp_idle = rt.core().interaction_stamp();
    assert_eq!(stamp_idle.captured_hash(), None);
    assert_eq!(stamp_idle.hover_captured_hash(), None);

    // Activate on_long_press_drag: capture, hover_captured_path, cursor, and InteractionStamp stay bound.
    rt.pointer_down(40.0, 40.0);
    rt.frame(0.25);
    assert_eq!(rt.state.drag_phases, [Phase::Down]);
    assert!(rt.pointer_captured());
    let drag_path = rt.core().pointer.captured_path().expect("active drag must expose captured_path").to_owned();
    assert!(drag_path.ends_with("/drag-card"), "unexpected captured path: {drag_path}");
    assert_eq!(rt.core().hover_captured_path(), Some(drag_path.as_str()));
    let stamp_active = rt.core().interaction_stamp();
    assert!(stamp_active.captured_hash().is_some());
    assert_eq!(stamp_active.hover_captured_hash(), stamp_active.captured_hash());
    assert_ne!(stamp_active.captured_hash(), stamp_idle.captured_hash());

    // Drag over background sibling: sibling must not receive hover, hover visuals, or override cursor;
    // ancestor and dragged element keep hover-within retention.
    rt.pointer_move(160.0, 40.0);
    rt.frame(0.05);
    assert_eq!(rt.state.drag_phases, [Phase::Down, Phase::Move]);
    assert_eq!(rt.state.bg_on_hover, 0);
    assert!(rt.state.bg_hover_change.is_empty());
    assert_eq!(rt.state.bg_hovered_in_tx, [false, false]);
    assert_eq!(bg_hover_target(&rt), 0.0);
    assert_eq!(rt.state.group_hover, [true], "ancestor hover-within must persist during active drag");
    assert_eq!(rt.state.card_hover, [true], "dragged element hover-within must persist during active drag");
    assert_eq!(rt.cursor(), Cursor::Grabbing);
    assert_eq!(rt.core().cursor_path(), Some(drag_path.as_str()));

    // Drop over sibling: capture and stamp clear, hover-within releases, sibling receives hover & cursor.
    rt.pointer_up(160.0, 40.0);
    rt.frame(0.0);
    assert_eq!(rt.state.drag_phases, [Phase::Down, Phase::Move, Phase::Up]);
    assert!(!rt.pointer_captured());
    assert_eq!(rt.core().pointer.captured_path(), None);
    assert_eq!(rt.core().hover_captured_path(), None);
    let stamp_after_drop = rt.core().interaction_stamp();
    assert_eq!(stamp_after_drop.captured_hash(), None);
    assert_eq!(stamp_after_drop.hover_captured_hash(), None);
    assert_eq!(rt.state.group_hover, [true, false]);
    assert_eq!(rt.state.card_hover, [true, false]);
    assert_eq!(rt.state.bg_on_hover, 1);
    assert_eq!(rt.state.bg_hover_change, [true]);
    assert_eq!(bg_hover_target(&rt), 1.0);
    assert_eq!(rt.cursor(), Cursor::Pointer);

    // Escape mid-drag releases capture, hover, cursor, and stamp cleanly.
    rt.pointer_move(40.0, 40.0);
    rt.frame(0.0);
    rt.pointer_down(40.0, 40.0);
    rt.frame(0.25);
    rt.pointer_move(160.0, 40.0);
    rt.frame(0.05);
    assert_eq!(rt.cursor(), Cursor::Grabbing);
    assert_eq!(bg_hover_target(&rt), 0.0);
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(0.0);
    assert!(!rt.pointer_captured());
    assert_eq!(rt.core().pointer.captured_path(), None);
    assert_eq!(rt.core().hover_captured_path(), None);
    let stamp_after_esc = rt.core().interaction_stamp();
    assert_eq!(stamp_after_esc.captured_hash(), None);
    assert_eq!(stamp_after_esc.hover_captured_hash(), None);
    assert_eq!(rt.cursor(), Cursor::Pointer);
    assert_eq!(bg_hover_target(&rt), 1.0);
    rt.pointer_up(160.0, 40.0);
    rt.frame(0.0);

    // Unmount mid-drag releases capture, hover, cursor, and stamp cleanly.
    rt.pointer_move(40.0, 40.0);
    rt.frame(0.0);
    rt.pointer_down(40.0, 40.0);
    rt.frame(0.25);
    rt.pointer_move(160.0, 40.0);
    rt.frame(0.05);
    assert_eq!(rt.cursor(), Cursor::Grabbing);
    assert_eq!(bg_hover_target(&rt), 0.0);
    rt.update(|s, _| s.show_card = false);
    rt.frame(0.0);
    rt.frame(0.0);
    assert!(!rt.pointer_captured());
    assert_eq!(rt.core().pointer.captured_path(), None);
    assert_eq!(rt.core().hover_captured_path(), None);
    let stamp_after_unmount = rt.core().interaction_stamp();
    assert_eq!(stamp_after_unmount.captured_hash(), None);
    assert_eq!(stamp_after_unmount.hover_captured_hash(), None);
    assert_eq!(rt.cursor(), Cursor::Pointer);
    assert_eq!(bg_hover_target(&rt), 1.0);
    rt.pointer_up(160.0, 40.0);
    rt.frame(0.0);
}

#[test]
fn active_long_press_drag_rebinds_path_across_unkeyed_sibling_shift() {
    use crate::Cursor;

    #[derive(Default)]
    struct S {
        insert_banner: bool,
        events: Vec<(Phase, f32, f32, bool)>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col().size(200.0, 260.0);
        if s.insert_banner {
            // Unkeyed sibling shifts the unkeyed wrapper below, exercising rebind_press_path.
            root = root.child(el().h(40.0));
        }
        root.child(
            col().child(
                el().key("drag-card")
                    .size(100.0, 80.0)
                    .cursor(Cursor::Grabbing)
                    .long_press_delay(Duration::from_millis(250))
                    .on_long_press_drag(|s: &mut S, d: &mut Drag, _| {
                        s.events.push((d.phase, d.x, d.y, d.cancelled()));
                    }),
            ),
        )
        .child(el().key("bg").absolute(120.0, 0.0).size(80.0, 260.0).hit().cursor(Cursor::Pointer))
    }

    let mut rt = Runtime::new(S::default(), view, (200.0, 260.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 1. Mouse: activate drag, insert unkeyed sibling before unkeyed wrapper, verify rebind keeps drag live.
    rt.pointer_down(30.0, 50.0);
    rt.frame(0.25);
    assert_eq!(rt.state.events, [(Phase::Down, 30.0, 50.0, false)]);
    let old_path = rt.core().pointer.captured_path().unwrap().to_owned();
    let old_stamp = rt.core().interaction_stamp();

    rt.update(|s, tx| {
        s.insert_banner = true;
        tx.instant();
    });
    rt.frame(0.0);
    assert!(rt.pointer_captured(), "sibling shift must rebind active_drag instead of cancelling");
    assert_eq!(rt.state.events.len(), 1, "rebind must not emit cancelled Up");
    let new_path = rt.core().pointer.captured_path().unwrap().to_owned();
    assert_ne!(new_path, old_path);
    assert!(new_path.ends_with("/drag-card"));
    assert_eq!(rt.core().hover_captured_path(), Some(new_path.as_str()));
    let new_stamp = rt.core().interaction_stamp();
    assert!(new_stamp.captured_hash().is_some());
    assert_ne!(new_stamp.captured_hash(), old_stamp.captured_hash());
    assert_eq!(new_stamp.hover_captured_hash(), new_stamp.captured_hash());

    // Dragging over sibling after rebind uses shifted local coords (90 - 40 = 50) and keeps cursor locked.
    rt.pointer_move(150.0, 90.0);
    rt.frame(0.05);
    assert_eq!(rt.cursor(), Cursor::Grabbing);
    assert_eq!(rt.core().cursor_path(), Some(new_path.as_str()));
    rt.pointer_up(150.0, 90.0);
    rt.frame(0.0);
    assert_eq!(
        rt.state.events,
        [
            (Phase::Down, 30.0, 50.0, false),
            (Phase::Move, 150.0, 50.0, false),
            (Phase::Up, 150.0, 50.0, false),
        ]
    );
    assert_eq!(rt.core().pointer.captured_path(), None);
    assert_eq!(rt.cursor(), Cursor::Pointer);

    // 2. Touch: active drag also rebinds across unkeyed sibling removal without cancelling.
    rt.state.events.clear();
    let now = rt.clock();
    rt.touch(1, TouchPhase::Started, 30.0, 60.0, now);
    rt.frame(0.25);
    assert_eq!(rt.state.events, [(Phase::Down, 30.0, 20.0, false)]);
    let touch_old = rt.core().pointer.captured_path().unwrap().to_owned();

    rt.update(|s, tx| {
        s.insert_banner = false;
        tx.instant();
    });
    rt.frame(0.0);
    assert!(rt.pointer_captured());
    assert_eq!(rt.state.events.len(), 1);
    let touch_new = rt.core().pointer.captured_path().unwrap().to_owned();
    assert_ne!(touch_new, touch_old);
    assert!(touch_new.ends_with("/drag-card"));

    rt.touch(1, TouchPhase::Moved, 70.0, 55.0, now + 0.30);
    rt.frame(0.05);
    rt.touch(1, TouchPhase::Ended, 70.0, 55.0, now + 0.35);
    rt.frame(0.0);
    assert_eq!(
        rt.state.events,
        [
            (Phase::Down, 30.0, 20.0, false),
            (Phase::Move, 70.0, 55.0, false),
            (Phase::Up, 70.0, 55.0, false),
        ]
    );
    assert_eq!(rt.core().pointer.captured_path(), None);
}
