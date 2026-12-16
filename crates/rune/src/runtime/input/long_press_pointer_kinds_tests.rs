use std::time::Duration;

use crate::runtime::touch_input::TouchPhase;
use crate::{
    Cx, Drag, El, Env, Phase, PointerEvent, PointerHandler, PointerKind, PointerMetrics, Runtime,
    col, el, memo,
};

#[test]
fn touch_only_long_press_fires_for_touch_and_keeps_mouse_and_pen_clicks_and_drags() {
    #[derive(Default)]
    struct S {
        presses: usize,
        long_presses: Vec<PointerKind>,
        drags: Vec<Phase>,
    }

    fn view(_: &S, _: &mut Cx<S>) -> El {
        col()
            .size(240.0, 120.0)
            .child(
                el().key("image-link")
                    .absolute(0.0, 0.0)
                    .size(120.0, 120.0)
                    .on_press(|s: &mut S| s.presses += 1)
                    .on_long_press(|s: &mut S, ev: PointerEvent, _| {
                        s.long_presses.push(ev.pointer_kind());
                    })
                    .long_press_pointer_kinds([PointerKind::Touch]),
            )
            .child(
                el().key("draggable")
                    .absolute(120.0, 0.0)
                    .size(120.0, 120.0)
                    .on_drag(|s: &mut S, d: &mut Drag, _| s.drags.push(d.phase))
                    .on_long_press(|s: &mut S, ev: PointerEvent, _| {
                        s.long_presses.push(ev.pointer_kind());
                    })
                    .long_press_pointer_kinds([PointerKind::Touch]),
            )
    }

    let mut rt = Runtime::new(S::default(), view, (240.0, 120.0), Env::default());
    rt.frame(0.0);

    // 1. Mouse hold past 0.5 s does not arm long press and still fires on_press on release.
    rt.pointer_down(60.0, 60.0);
    assert_eq!(rt.next_wake(), None);
    rt.frame(0.75);
    assert!(rt.state.long_presses.is_empty());
    rt.pointer_up(60.0, 60.0);
    rt.frame(0.0);
    assert_eq!(rt.state.presses, 1);
    assert!(rt.state.long_presses.is_empty());

    // 2. Pen hold past 0.5 s does not arm long press and still fires on_press on release.
    let pen_metrics = { let mut _v = PointerMetrics::default(); _v.pressure = Some(0.5); _v };
    rt.pointer_down_with(60.0, 60.0, PointerKind::Pen, 7, Some(pen_metrics));
    assert_eq!(rt.next_wake(), None);
    rt.frame(0.75);
    assert!(rt.state.long_presses.is_empty());
    rt.pointer_up_with(60.0, 60.0, PointerKind::Pen, 7, Some(pen_metrics));
    rt.frame(0.0);
    assert_eq!(rt.state.presses, 2);
    assert!(rt.state.long_presses.is_empty());

    // 3. Mouse hold + drag on a touch-only long-press draggable stays an ordinary drag.
    rt.pointer_down(160.0, 60.0);
    assert_eq!(rt.next_wake(), None);
    rt.frame(0.75);
    rt.pointer_move(190.0, 60.0);
    rt.frame(0.0);
    rt.pointer_up(190.0, 60.0);
    rt.frame(0.0);
    assert_eq!(rt.state.drags, [Phase::Down, Phase::Move, Phase::Up]);
    assert!(rt.state.long_presses.is_empty());

    // 4. Touch hold arms and fires on_long_press (suppressing on_press).
    let t = rt.clock();
    rt.touch(1, TouchPhase::Started, 60.0, 60.0, t);
    assert_eq!(rt.next_wake(), Some(Duration::from_millis(500)));
    rt.frame(0.5);
    assert_eq!(rt.state.long_presses, [PointerKind::Touch]);
    rt.touch(1, TouchPhase::Ended, 60.0, 60.0, t + 0.6);
    rt.frame(0.0);
    assert_eq!(rt.state.presses, 2);
}

#[test]
fn pen_only_mouse_only_and_empty_pointer_kind_masks_filter_precisely() {
    #[derive(Default)]
    struct S {
        pen_lp: Vec<PointerKind>,
        pen_press: usize,
        mouse_lp: Vec<PointerKind>,
        mouse_sec: usize,
        none_lp: usize,
        none_press: usize,
    }

    fn view(_: &S, _: &mut Cx<S>) -> El {
        col()
            .size(300.0, 100.0)
            .child(
                el().absolute(0.0, 0.0)
                    .size(100.0, 100.0)
                    .on_press(|s: &mut S| s.pen_press += 1)
                    .on_long_press(|s: &mut S, ev: PointerEvent, _| {
                        s.pen_lp.push(ev.pointer_kind());
                    })
                    .long_press_pointer_kinds([PointerKind::Pen]),
            )
            .child(
                el().absolute(100.0, 0.0)
                    .size(100.0, 100.0)
                    .on_secondary_press(|s: &mut S, _, _| s.mouse_sec += 1)
                    .on_long_press(|s: &mut S, ev: PointerEvent, _| {
                        s.mouse_lp.push(ev.pointer_kind());
                    })
                    .long_press_pointer_kinds([PointerKind::Mouse]),
            )
            .child(
                el().absolute(200.0, 0.0)
                    .size(100.0, 100.0)
                    .on_press(|s: &mut S| s.none_press += 1)
                    .on_long_press(|s: &mut S, _, _| s.none_lp += 1)
                    .long_press_pointer_kinds([]),
            )
    }

    let mut rt = Runtime::new(S::default(), view, (300.0, 100.0), Env::default());
    rt.frame(0.0);
    let pen_m = { let mut _v = PointerMetrics::default(); _v.pressure = Some(0.4); _v };

    // Pen-only target: ignores mouse and touch, fires for pen.
    rt.pointer_down(50.0, 50.0);
    assert_eq!(rt.next_wake(), None);
    rt.frame(0.6);
    rt.pointer_up(50.0, 50.0);
    rt.frame(0.0);
    assert_eq!((rt.state.pen_press, rt.state.pen_lp.len()), (1, 0));

    let t1 = rt.clock();
    rt.touch(1, TouchPhase::Started, 50.0, 50.0, t1);
    rt.frame(0.6);
    rt.touch(1, TouchPhase::Ended, 50.0, 50.0, t1 + 0.6);
    rt.frame(0.0);
    assert_eq!((rt.state.pen_press, rt.state.pen_lp.len()), (2, 0));

    rt.pointer_down_with(50.0, 50.0, PointerKind::Pen, 11, Some(pen_m));
    assert_eq!(rt.next_wake(), Some(Duration::from_millis(500)));
    rt.frame(0.5);
    rt.pointer_up_with(50.0, 50.0, PointerKind::Pen, 11, Some(pen_m));
    rt.frame(0.0);
    assert_eq!(rt.state.pen_lp, [PointerKind::Pen]);
    assert_eq!(rt.state.pen_press, 2);

    // Mouse-only target: fires for mouse, ignores pen, falls back to secondary press on touch hold.
    rt.pointer_down_with(150.0, 50.0, PointerKind::Pen, 12, Some(pen_m));
    assert_eq!(rt.next_wake(), None);
    rt.frame(0.6);
    rt.pointer_up_with(150.0, 50.0, PointerKind::Pen, 12, Some(pen_m));
    rt.frame(0.0);
    assert!(rt.state.mouse_lp.is_empty());

    rt.pointer_down(150.0, 50.0);
    assert_eq!(rt.next_wake(), Some(Duration::from_millis(500)));
    rt.frame(0.5);
    rt.pointer_up(150.0, 50.0);
    rt.frame(0.0);
    assert_eq!(rt.state.mouse_lp, [PointerKind::Mouse]);

    let t2 = rt.clock();
    rt.touch(2, TouchPhase::Started, 150.0, 50.0, t2);
    rt.frame(0.5);
    rt.touch(2, TouchPhase::Ended, 150.0, 50.0, t2 + 0.6);
    rt.frame(0.0);
    assert_eq!(rt.state.mouse_lp.len(), 1);
    assert_eq!(rt.state.mouse_sec, 1);

    // Empty mask: never arms for mouse, pen, or touch; clicks still fire.
    rt.pointer_down(250.0, 50.0);
    assert_eq!(rt.next_wake(), None);
    rt.frame(0.6);
    rt.pointer_up(250.0, 50.0);
    rt.frame(0.0);
    rt.pointer_down_with(250.0, 50.0, PointerKind::Pen, 13, Some(pen_m));
    assert_eq!(rt.next_wake(), None);
    rt.frame(0.6);
    rt.pointer_up_with(250.0, 50.0, PointerKind::Pen, 13, Some(pen_m));
    rt.frame(0.0);
    let t3 = rt.clock();
    rt.touch(3, TouchPhase::Started, 250.0, 50.0, t3);
    rt.frame(0.6);
    rt.touch(3, TouchPhase::Ended, 250.0, 50.0, t3 + 0.6);
    rt.frame(0.0);
    assert_eq!((rt.state.none_lp, rt.state.none_press), (0, 3));
}

#[test]
fn disallowed_child_pointer_kind_does_not_bubble_to_ancestor_long_press() {
    #[derive(Default)]
    struct S {
        log: Vec<&'static str>,
        child_presses: usize,
        child_drags: Vec<Phase>,
    }

    fn view(_: &S, _: &mut Cx<S>) -> El {
        col().size(300.0, 120.0).child(
            el().key("ancestor")
                .size(300.0, 120.0)
                .on_long_press(|s: &mut S, _, _| s.log.push("ancestor-lp"))
                .on_long_press_drag(|s: &mut S, d: &mut Drag, _| {
                    if d.phase == Phase::Down {
                        s.log.push("ancestor-lp-drag");
                    }
                })
                .child(
                    el().key("touch-only-child")
                        .absolute(0.0, 0.0)
                        .size(100.0, 120.0)
                        .on_press(|s: &mut S| s.child_presses += 1)
                        .on_drag(|s: &mut S, d: &mut Drag, _| s.child_drags.push(d.phase))
                        .on_long_press(|s: &mut S, _, _| s.log.push("child-lp"))
                        .long_press_pointer_kinds([PointerKind::Touch]),
                )
                .child(
                    // No long-press handler on this child: mask alone must not block ancestor.
                    el().key("mask-only-child")
                        .absolute(100.0, 0.0)
                        .size(100.0, 120.0)
                        .long_press_pointer_kinds([PointerKind::Touch]),
                ),
        )
    }

    let mut rt = Runtime::new(S::default(), view, (300.0, 120.0), Env::default());
    rt.frame(0.0);

    // 1. Mouse hold on touch-only child must not bubble to ancestor; release clicks child.
    rt.pointer_down(50.0, 60.0);
    assert_eq!(rt.next_wake(), None);
    rt.frame(0.75);
    assert!(rt.state.log.is_empty());
    rt.pointer_up(50.0, 60.0);
    rt.frame(0.0);
    assert!(rt.state.log.is_empty());
    assert_eq!(rt.state.child_presses, 1);

    // 2. Pen hold on touch-only child also stays an ordinary click without bubbling.
    rt.pointer_down_with(50.0, 60.0, PointerKind::Pen, 3, None);
    assert_eq!(rt.next_wake(), None);
    rt.frame(0.75);
    rt.pointer_up_with(50.0, 60.0, PointerKind::Pen, 3, None);
    rt.frame(0.0);
    assert!(rt.state.log.is_empty());
    assert_eq!(rt.state.child_presses, 2);

    // 3. Mouse drag on touch-only child completes without ancestor long press interrupting.
    rt.state.child_drags.clear();
    rt.pointer_down(50.0, 60.0);
    rt.frame(0.75);
    rt.pointer_move(80.0, 60.0);
    rt.frame(0.0);
    rt.pointer_up(80.0, 60.0);
    rt.frame(0.0);
    assert!(rt.state.log.is_empty());
    assert_eq!(rt.state.child_drags, [Phase::Down, Phase::Move, Phase::Up]);

    // 4. Touch hold on touch-only child fires child's own handler (not ancestor's).
    let t = rt.clock();
    rt.touch(1, TouchPhase::Started, 50.0, 60.0, t);
    assert_eq!(rt.next_wake(), Some(Duration::from_millis(500)));
    rt.frame(0.5);
    rt.touch(1, TouchPhase::Ended, 50.0, 60.0, t + 0.6);
    rt.frame(0.0);
    assert_eq!(rt.state.log, ["child-lp"]);

    // 5. Child without any long-press handler still bubbles mouse hold to ancestor.
    rt.state.log.clear();
    rt.pointer_down(150.0, 60.0);
    assert_eq!(rt.next_wake(), Some(Duration::from_millis(500)));
    rt.frame(0.5);
    rt.pointer_up(150.0, 60.0);
    rt.frame(0.0);
    assert_eq!(rt.state.log, ["ancestor-lp", "ancestor-lp-drag"]);

    // 6. Ancestor outside children still fires on mouse hold.
    rt.state.log.clear();
    rt.pointer_down(250.0, 60.0);
    assert_eq!(rt.next_wake(), Some(Duration::from_millis(500)));
    rt.frame(0.5);
    rt.pointer_up(250.0, 60.0);
    rt.frame(0.0);
    assert_eq!(rt.state.log, ["ancestor-lp", "ancestor-lp-drag"]);
}

#[test]
fn pointer_kinds_is_order_independent_with_handlers_and_delay_and_avoids_noop_alloc() {
    // Setting the default full mask on a fresh element must not allocate Cold<Handlers>.
    let bare = el().long_press_pointer_kinds([
        PointerKind::Mouse,
        PointerKind::Touch,
        PointerKind::Pen,
    ]);
    assert!(
        bare.handlers.is_empty(),
        "default full pointer_kinds mask must keep Handlers empty"
    );

    // Narrowing then restoring full mask on a handler-less element collapses LongPressSpec to None.
    let restored = el()
        .long_press_pointer_kinds([PointerKind::Touch])
        .long_press_pointer_kinds([PointerKind::Mouse, PointerKind::Touch, PointerKind::Pen]);
    assert!(
        restored.handlers.long_press.is_none(),
        "restoring default mask with no handler or delay must drop LongPressSpec"
    );

    #[derive(Default)]
    struct S {
        log: Vec<&'static str>,
    }

    fn view(_: &S, _: &mut Cx<S>) -> El {
        col()
            .size(300.0, 100.0)
            .child(
                // kinds -> handler -> delay
                el().absolute(0.0, 0.0)
                    .size(100.0, 100.0)
                    .long_press_pointer_kinds([PointerKind::Touch])
                    .on_long_press(|s: &mut S, _, _| s.log.push("kinds-first"))
                    .long_press_delay(Duration::from_millis(200)),
            )
            .child(
                // delay -> kinds -> handler
                el().absolute(100.0, 0.0)
                    .size(100.0, 100.0)
                    .long_press_delay(Duration::from_millis(200))
                    .long_press_pointer_kinds([PointerKind::Touch, PointerKind::Touch])
                    .on_long_press(|s: &mut S, _, _| s.log.push("delay-first")),
            )
            .child(
                // handler -> delay -> kinds (on_long_press_drag with pen-only)
                el().absolute(200.0, 0.0)
                    .size(100.0, 100.0)
                    .on_long_press_drag(|s: &mut S, d: &mut Drag, _| {
                        if d.phase == Phase::Down {
                            s.log.push("drag-pen");
                        }
                    })
                    .long_press_delay(Duration::from_millis(200))
                    .long_press_pointer_kinds([PointerKind::Pen]),
            )
    }

    let mut rt = Runtime::new(S::default(), view, (300.0, 100.0), Env::default());
    rt.frame(0.0);

    // Mouse does not arm any of the three.
    for x in [50.0, 150.0, 250.0] {
        rt.pointer_down(x, 50.0);
        assert_eq!(rt.next_wake(), None);
        rt.frame(0.5);
        rt.pointer_up(x, 50.0);
        rt.frame(0.0);
    }
    assert!(rt.state.log.is_empty());

    // Touch fires first two at custom 200 ms delay, and ignores pen-only third.
    for (id, x) in [(1, 50.0), (2, 150.0)] {
        let t = rt.clock();
        rt.touch(id, TouchPhase::Started, x, 50.0, t);
        assert_eq!(rt.next_wake(), Some(Duration::from_millis(200)));
        rt.frame(0.2);
        rt.touch(id, TouchPhase::Ended, x, 50.0, t + 0.3);
        rt.frame(0.0);
    }
    let t3 = rt.clock();
    rt.touch(3, TouchPhase::Started, 250.0, 50.0, t3);
    rt.frame(0.5);
    rt.touch(3, TouchPhase::Ended, 250.0, 50.0, t3 + 0.6);
    rt.frame(0.0);
    assert_eq!(rt.state.log, ["kinds-first", "delay-first"]);

    // Pen fires the third at custom 200 ms delay.
    rt.pointer_down_with(250.0, 50.0, PointerKind::Pen, 4, None);
    assert_eq!(rt.next_wake(), Some(Duration::from_millis(200)));
    rt.frame(0.2);
    rt.pointer_up_with(250.0, 50.0, PointerKind::Pen, 4, None);
    rt.frame(0.0);
    assert_eq!(rt.state.log, ["kinds-first", "delay-first", "drag-pen"]);
}

#[test]
fn mask_change_invalidates_keep_epoch_memo_reuse_and_disarms_active_holds_via_sync() {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Mode {
        All,
        TouchOnly,
        MouseOnly,
        MouseAndPen,
    }

    struct S {
        mode: Mode,
        tick: usize,
        presses: usize,
        long_presses: Vec<PointerKind>,
        memo_lp_handler: PointerHandler,
    }

    fn apply_mask(e: El, mode: Mode) -> El {
        match mode {
            Mode::All => e,
            Mode::TouchOnly => e.long_press_pointer_kinds([PointerKind::Touch]),
            Mode::MouseOnly => e.long_press_pointer_kinds([PointerKind::Mouse]),
            Mode::MouseAndPen => e.long_press_pointer_kinds([PointerKind::Mouse, PointerKind::Pen]),
        }
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        // Keyed plain node exercises keep_epoch::handler_eq; constant-key memo with a shared
        // PointerHandler on its root exercises memo_reuse::same_handlers alongside sync_long_press.
        let plain = apply_mask(
            el().key("plain-target")
                .absolute(0.0, 0.0)
                .size(100.0, 100.0)
                .on_press(|s: &mut S| s.presses += 1)
                .on_long_press(|s: &mut S, ev: PointerEvent, _| {
                    s.long_presses.push(ev.pointer_kind());
                }),
            s.mode,
        );
        let memo_target = apply_mask(
            memo("memo-target", (), || el().absolute(100.0, 0.0).size(100.0, 100.0))
                .on_long_press_handler(s.memo_lp_handler.clone()),
            s.mode,
        );
        col().size(200.0, 100.0).child(plain).child(memo_target)
    }

    let memo_lp_handler = PointerHandler::new(|s: &mut S, ev: PointerEvent, _| {
        s.long_presses.push(ev.pointer_kind());
    });
    let mut rt = Runtime::new(
        S {
            mode: Mode::All,
            tick: 0,
            presses: 0,
            long_presses: Vec::new(),
            memo_lp_handler,
        },
        view,
        (200.0, 100.0),
        Env::default(),
    );
    rt.frame(0.0);

    let epoch_of = |rt: &Runtime<S>, key: &str| -> u32 {
        rt.core()
            .tree
            .nodes
            .iter()
            .find(|n| n.key.as_deref() == Some(key))
            .map(|n| n.epoch)
            .unwrap_or_else(|| panic!("missing node '{key}'"))
    };

    // Unchanged mask across a rebuild preserves keep_epoch on both plain and memo nodes.
    let ep_plain_0 = epoch_of(&rt, "plain-target");
    let ep_memo_0 = epoch_of(&rt, "memo-target");
    rt.update(|s, tx| {
        s.tick += 1;
        tx.instant();
    });
    rt.frame(0.0);
    assert_eq!(rt.state.tick, 1);
    assert_eq!(epoch_of(&rt, "plain-target"), ep_plain_0);
    assert_eq!(epoch_of(&rt, "memo-target"), ep_memo_0);

    // 1. Mid-hold mouse disarm: arm under All, narrow to TouchOnly before threshold.
    rt.pointer_down(50.0, 50.0);
    assert_eq!(rt.next_wake(), Some(Duration::from_millis(500)));
    rt.frame(0.2);
    rt.update(|s, tx| {
        s.mode = Mode::TouchOnly;
        tx.instant();
    });
    rt.frame(0.0);
    let ep_plain_1 = epoch_of(&rt, "plain-target");
    let ep_memo_1 = epoch_of(&rt, "memo-target");
    assert_ne!(ep_plain_0, ep_plain_1, "narrowing pointer kinds must invalidate keep_epoch");
    assert_ne!(ep_memo_0, ep_memo_1, "narrowing pointer kinds must bypass memo_reuse::same_handlers");
    assert_eq!(rt.next_wake(), None, "sync_long_press must disarm excluded mouse hold");
    rt.frame(0.5);
    assert!(rt.state.long_presses.is_empty());
    rt.pointer_up(50.0, 50.0);
    rt.frame(0.0);
    assert_eq!(rt.state.presses, 1);

    // Mouse on the memo node must also observe TouchOnly (not stale All).
    rt.pointer_down(150.0, 50.0);
    assert_eq!(rt.next_wake(), None);
    rt.frame(0.6);
    rt.pointer_up(150.0, 50.0);
    rt.frame(0.0);
    assert!(rt.state.long_presses.is_empty());

    // 2. Mid-hold touch disarm: arm under TouchOnly, switch to MouseOnly before threshold.
    let t = rt.clock();
    rt.touch(1, TouchPhase::Started, 50.0, 50.0, t);
    assert_eq!(rt.next_wake(), Some(Duration::from_millis(500)));
    rt.frame(0.2);
    rt.update(|s, tx| {
        s.mode = Mode::MouseOnly;
        tx.instant();
    });
    rt.frame(0.0);
    let ep_plain_2 = epoch_of(&rt, "plain-target");
    assert_ne!(ep_plain_1, ep_plain_2, "changing TouchOnly -> MouseOnly must invalidate keep_epoch");
    assert_eq!(rt.next_wake(), None, "sync_long_press must disarm excluded touch hold");
    rt.frame(0.5);
    assert!(rt.state.long_presses.is_empty());
    rt.touch(1, TouchPhase::Ended, 50.0, 50.0, t + 0.7);
    rt.frame(0.0);
    assert_eq!(rt.state.presses, 2);

    // 3. Mid-hold pen disarm: arm under MouseAndPen, narrow to MouseOnly before threshold.
    rt.update(|s, tx| {
        s.mode = Mode::MouseAndPen;
        tx.instant();
    });
    rt.frame(0.0);
    let ep_plain_3 = epoch_of(&rt, "plain-target");
    assert_ne!(ep_plain_2, ep_plain_3, "changing MouseOnly -> MouseAndPen must invalidate keep_epoch");

    rt.pointer_down_with(50.0, 50.0, PointerKind::Pen, 9, None);
    assert_eq!(rt.next_wake(), Some(Duration::from_millis(500)));
    rt.frame(0.2);
    rt.update(|s, tx| {
        s.mode = Mode::MouseOnly;
        tx.instant();
    });
    rt.frame(0.0);
    assert_eq!(rt.next_wake(), None, "sync_long_press must disarm excluded pen hold");
    rt.frame(0.5);
    assert!(rt.state.long_presses.is_empty());
    rt.pointer_up_with(50.0, 50.0, PointerKind::Pen, 9, None);
    rt.frame(0.0);
    assert_eq!(rt.state.presses, 3);

    // 4. Allowed kind (Mouse under MouseOnly) still fires on both plain and memo nodes.
    rt.pointer_down(50.0, 50.0);
    assert_eq!(rt.next_wake(), Some(Duration::from_millis(500)));
    rt.frame(0.5);
    rt.pointer_up(50.0, 50.0);
    rt.frame(0.0);
    rt.pointer_down(150.0, 50.0);
    assert_eq!(rt.next_wake(), Some(Duration::from_millis(500)));
    rt.frame(0.5);
    rt.pointer_up(150.0, 50.0);
    rt.frame(0.0);
    assert_eq!(rt.state.long_presses, [PointerKind::Mouse, PointerKind::Mouse]);
    assert_eq!(rt.state.presses, 3);
}

#[test]
fn pen_only_long_press_preserves_telemetry_across_intervening_mouse_move_within_slop() {
    #[derive(Default)]
    struct S {
        presses: usize,
        long_presses: Vec<(PointerKind, u64, Option<PointerMetrics>)>,
        drag_downs: Vec<(PointerKind, u64, Option<PointerMetrics>)>,
    }

    fn view(_: &S, _: &mut Cx<S>) -> El {
        col().size(160.0, 120.0).child(
            el().key("pen-card")
                .size(160.0, 120.0)
                .on_press(|s: &mut S| s.presses += 1)
                .on_long_press(|s: &mut S, ev: PointerEvent, _| {
                    s.long_presses.push((ev.pointer_kind(), ev.pointer_id(), ev.metrics()));
                })
                .on_long_press_drag(|s: &mut S, d: &mut Drag, _| {
                    if d.phase == Phase::Down {
                        s.drag_downs.push((d.pointer_kind(), d.pointer_id(), d.metrics()));
                    }
                })
                .long_press_pointer_kinds([PointerKind::Pen]),
        )
    }

    let mut rt = Runtime::new(S::default(), view, (160.0, 120.0), Env::default());
    rt.frame(0.0);

    let m0 = { let mut _v = PointerMetrics::default(); _v.pressure = Some(0.35); _v };
    let m1 = { let mut _v = PointerMetrics::default(); _v.pressure = Some(0.75); _v };
    let stray_pen = { let mut _v = PointerMetrics::default(); _v.pressure = Some(0.95); _v };

    // 1. Pen hold with stray Mouse move and stray second Pen move within slop preserves pen
    //    telemetry so pen-only on_long_press and on_long_press_drag fire without dropping.
    rt.pointer_down_with(50.0, 50.0, PointerKind::Pen, 7, Some(m0));
    assert_eq!(rt.next_wake(), Some(Duration::from_millis(500)));
    rt.pointer_move_with(51.0, 50.0, PointerKind::Mouse, 0, None);
    rt.pointer_move(51.5, 50.0);
    rt.pointer_move_with(51.0, 50.5, PointerKind::Pen, 99, Some(stray_pen));
    rt.frame(0.5);
    assert_eq!(rt.state.long_presses, [(PointerKind::Pen, 7, Some(m0))]);
    assert_eq!(rt.state.drag_downs, [(PointerKind::Pen, 7, Some(m0))]);
    rt.pointer_up_with(51.0, 50.5, PointerKind::Pen, 7, Some(m0));
    rt.frame(0.0);
    assert_eq!(rt.state.presses, 0);

    // 2. Same-pen move updates metrics, and a subsequent stray mouse move within slop keeps them.
    rt.pointer_down_with(50.0, 50.0, PointerKind::Pen, 7, Some(m0));
    rt.pointer_move_with(51.0, 51.0, PointerKind::Pen, 7, Some(m1));
    rt.pointer_move_with(52.0, 51.0, PointerKind::Mouse, 0, None);
    rt.frame(0.5);
    assert_eq!(
        rt.state.long_presses,
        [
            (PointerKind::Pen, 7, Some(m0)),
            (PointerKind::Pen, 7, Some(m1)),
        ]
    );
    assert_eq!(
        rt.state.drag_downs,
        [
            (PointerKind::Pen, 7, Some(m0)),
            (PointerKind::Pen, 7, Some(m1)),
        ]
    );
    rt.pointer_up_with(52.0, 51.0, PointerKind::Pen, 7, Some(m1));
    rt.frame(0.0);
    assert_eq!(rt.state.presses, 0);
}
