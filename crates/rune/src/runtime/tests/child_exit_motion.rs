use super::*;
use crate::color::Color;
use crate::{Anim, Curve, Easing, Spring, SpringPair, Transition};

fn find_item<S>(rt: &Runtime<S>, key: &str) -> Option<crate::ElementInfo> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key))
}

#[test]
fn child_exit_preserves_child_explicit_transition_motion_repro_3911() {
    fn page(show: &bool, _: &mut Cx<bool>) -> El {
        let parent = col().key("parent");
        if *show {
            parent.child(
                el().key("item")
                    .size(40.0, 40.0)
                    .fill(Color::WHITE)
                    .transition(Transition::offset(24.0, 0.0))
                    .transition_motion(Anim::INSTANT, Curve::tween(0.14, Easing::EASE_OUT)),
            )
        } else {
            parent.child_exit(Transition::offset(-24.0, 0.0))
        }
    }

    let mut rt = Runtime::new(true, page, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0);
    let settled = find_item(&rt, "item").expect("item mounted and settled");
    assert!((settled.rect[0] - 0.0).abs() < 1e-4);
    assert!((settled.opacity - 1.0).abs() < 1e-4);

    // Animated removal applies parent's -24.0 exit direction while keeping the child's 140 ms tween.
    rt.update(|show, tx| {
        *show = false;
        tx.animated();
    });
    rt.frame(0.0);
    let start = find_item(&rt, "item").expect("item starts exiting");
    assert!(start.exiting, "item should be in exiting phase");
    assert!((start.rect[0] - 0.0).abs() < 1e-4);
    assert!((start.opacity - 1.0).abs() < 1e-4);

    // Midpoint (70 ms of 140 ms): EASE_OUT(0.5) ~= 0.68464 (distinct from SETTLE_EXIT spring ~0.547).
    rt.frame(0.07);
    let mid = find_item(&rt, "item").expect("item still exiting at 70 ms");
    let eased_mid = Easing::EASE_OUT.eval(0.5);
    let expected_p = 1.0 - eased_mid;
    let expected_x = -24.0 * eased_mid;
    assert!(mid.exiting);
    assert!(
        (mid.opacity - expected_p).abs() < 1e-3,
        "midpoint opacity expected {expected_p:.5} (140 ms EASE_OUT), got {:.5}",
        mid.opacity
    );
    assert!(
        (mid.rect[0] - expected_x).abs() < 0.6,
        "midpoint x expected {expected_x:.3} (moving left), got {:.3}",
        mid.rect[0]
    );
    assert!(mid.rect[0] < -14.0, "expected left exit ahead of SETTLE_EXIT spring, got {}", mid.rect[0]);

    // At 130 ms: p ~= 0.00893 (> 1/255), so the exit is still alive just before finishing.
    rt.frame(0.06);
    let near_end = find_item(&rt, "item").expect("item still exiting at 130 ms");
    let eased_130 = Easing::EASE_OUT.eval(0.13 / 0.14);
    assert!(
        (near_end.opacity - (1.0 - eased_130)).abs() < 1e-3,
        "130 ms opacity expected {:.5}, got {:.5}",
        1.0 - eased_130,
        near_end.opacity
    );
    assert!(near_end.rect[0] < -22.5, "expected near -24 at 130 ms, got {}", near_end.rect[0]);

    // Right at 140 ms: tween finishes and the node unmounts (SETTLE_EXIT spring would still be ~0.12).
    rt.frame(0.01);
    assert!(
        find_item(&rt, "item").is_none(),
        "item must finish and unmount at 140 ms on Curve::tween(0.14, Easing::EASE_OUT)"
    );
}

#[test]
fn child_exit_motion_drives_both_directions_builder_orders_and_overrides_child_curve() {
    struct State {
        show: bool,
        dir: f32,
        motion_first: bool,
        child_slow_tween: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut parent = col().key("parent");
        if s.show {
            let mut item = el()
                .key("item")
                .size(40.0, 40.0)
                .fill(Color::WHITE)
                .transition(Transition::offset(0.0, 12.0));
            if s.child_slow_tween {
                item = item.transition_motion(Anim::INSTANT, Curve::linear(0.9));
            }
            parent = parent.child(item);
        } else {
            let t = Transition::offset(24.0 * s.dir, 0.0);
            let curve = Curve::tween(0.14, Easing::EASE_OUT);
            parent = if s.motion_first {
                parent.child_exit_motion(curve).child_exit(t)
            } else {
                parent.child_exit(t).child_exit_motion(curve)
            };
        }
        parent
    }

    let cases = [
        (-1.0, false, false),
        (1.0, true, false),
        (-1.0, false, true),
        (1.0, true, true),
    ];
    for (dir, motion_first, child_slow_tween) in cases {
        let mut rt = Runtime::new(
            State { show: true, dir, motion_first, child_slow_tween },
            view,
            (200.0, 100.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.frame(1.0);

        rt.update(|s, tx| {
            s.show = false;
            tx.animated();
        });
        rt.frame(0.0);
        rt.frame(0.07);
        let mid = find_item(&rt, "item").expect("exiting at 70 ms");
        let eased = Easing::EASE_OUT.eval(0.5);
        assert!(
            (mid.opacity - (1.0 - eased)).abs() < 1e-3,
            "case ({dir}, {motion_first}, {child_slow_tween}): opacity expected {:.5}, got {:.5}",
            1.0 - eased,
            mid.opacity
        );
        let expected_x = 24.0 * dir * eased;
        assert!(
            (mid.rect[0] - expected_x).abs() < 0.6,
            "case ({dir}, {motion_first}, {child_slow_tween}): x expected {expected_x:.3}, got {:.3}",
            mid.rect[0]
        );
        assert_eq!(mid.rect[0].signum(), dir.signum());

        rt.frame(0.07);
        assert!(
            find_item(&rt, "item").is_none(),
            "case ({dir}, {motion_first}, {child_slow_tween}): must unmount at 140 ms"
        );
    }
}

#[test]
fn child_exit_motion_alone_and_instant_work() {
    fn view_alone(show: &bool, _: &mut Cx<bool>) -> El {
        let parent = col().key("parent");
        if *show {
            parent.child(
                el().key("item")
                    .size(40.0, 40.0)
                    .fill(Color::WHITE)
                    .transition(Transition::offset(20.0, 0.0)),
            )
        } else {
            parent.child_exit_motion(Curve::linear(0.1))
        }
    }

    let mut rt = Runtime::new(true, view_alone, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|show, tx| {
        *show = false;
        tx.animated();
    });
    rt.frame(0.0);
    rt.frame(0.05);
    let mid = find_item(&rt, "item").expect("still exiting at 50 ms");
    assert!((mid.opacity - 0.5).abs() < 1e-3, "got {}", mid.opacity);
    assert!((mid.rect[0] - 10.0).abs() < 0.6, "kept child +20 offset, got {}", mid.rect[0]);
    rt.frame(0.05);
    assert!(find_item(&rt, "item").is_none(), "unmounted at 100 ms");

    // Anim::INSTANT on child_exit_motion overrides a slow child transition_motion.
    fn view_instant(show: &bool, _: &mut Cx<bool>) -> El {
        let parent = col().key("parent");
        if *show {
            parent.child(
                el().key("item")
                    .size(40.0, 40.0)
                    .fill(Color::WHITE)
                    .transition(Transition::offset(24.0, 0.0))
                    .transition_motion(Anim::INSTANT, Curve::linear(0.5)),
            )
        } else {
            parent
                .child_exit(Transition::offset(-24.0, 0.0))
                .child_exit_motion(Anim::INSTANT)
        }
    }

    for reduced in [false, true] {
        let mut inst = Runtime::new(true, view_instant, (200.0, 100.0), Env::new(true, 1.0));
        inst.set_system_reduced_motion(reduced);
        inst.frame(0.0);
        inst.update(|show, tx| {
            *show = false;
            tx.animated();
        });
        inst.frame(0.0);
        assert!(
            find_item(&inst, "item").is_none_or(|e| e.opacity == 0.0),
            "Anim::INSTANT child_exit_motion is gone in the removal frame (reduced: {reduced})"
        );
        inst.frame(0.0);
        assert!(
            find_item(&inst, "item").is_none(),
            "Anim::INSTANT child_exit_motion unmounts by the next frame (reduced: {reduced})"
        );
    }
}

#[test]
fn child_exit_without_explicit_curve_keeps_parent_spring() {
    fn view(show: &bool, _: &mut Cx<bool>) -> El {
        let parent = col().key("parent");
        if *show {
            parent.child(
                el().key("item")
                    .size(40.0, 40.0)
                    .fill(Color::WHITE)
                    .transition(Transition::offset(24.0, 0.0)),
            )
        } else {
            parent.child_exit(Transition::offset(-24.0, 0.0))
        }
    }

    let mut rt = Runtime::new(true, view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|show, tx| {
        *show = false;
        tx.animated();
    });
    rt.frame(0.0);
    rt.frame(0.14);
    let still = find_item(&rt, "item").expect("default SETTLE_EXIT spring (0.24 s) stays alive at 140 ms");
    assert!(still.exiting);
    assert!(still.opacity > 0.05, "expected spring tail > 0.05 at 140 ms, got {}", still.opacity);
    assert!(still.rect[0] < -18.0, "expected left exit offset, got {}", still.rect[0]);

    // Custom spring on parent child_exit is also honoured when child has no transition_motion.
    fn view_custom_spring(show: &bool, _: &mut Cx<bool>) -> El {
        let parent = col().key("parent");
        if *show {
            parent.child(el().key("item").size(40.0, 40.0).fill(Color::WHITE))
        } else {
            let slow = Spring::new(0.8, 0.0);
            parent.child_exit(Transition::offset(-24.0, 0.0).springs(SpringPair::new(slow, slow)))
        }
    }

    let mut slow_rt = Runtime::new(true, view_custom_spring, (200.0, 100.0), Env::new(true, 1.0));
    slow_rt.frame(0.0);
    slow_rt.update(|show, tx| {
        *show = false;
        tx.animated();
    });
    slow_rt.frame(0.0);
    slow_rt.frame(0.35);
    let slow_item = find_item(&slow_rt, "item").expect("0.8 s spring still exiting at 350 ms");
    assert!(slow_item.opacity > 0.15, "got {}", slow_item.opacity);
}

#[test]
fn child_exit_motion_leaves_already_exiting_child_undisturbed() {
    struct State {
        show: bool,
        fast_override: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let parent = col().key("parent");
        if s.show {
            parent.child(el().key("item").size(40.0, 40.0).fill(Color::WHITE))
        } else if s.fast_override {
            parent
                .child_exit(Transition::offset(24.0, 0.0))
                .child_exit_motion(Anim::INSTANT)
        } else {
            parent
                .child_exit(Transition::offset(-24.0, 0.0))
                .child_exit_motion(Curve::linear(0.4))
        }
    }

    let mut rt = Runtime::new(State { show: true, fast_override: false }, view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|s, tx| {
        s.show = false;
        tx.animated();
    });
    rt.frame(0.0);
    rt.frame(0.1);
    let first = find_item(&rt, "item").expect("exiting at 100 ms");
    assert!((first.opacity - 0.75).abs() < 1e-3, "got {}", first.opacity);

    // Changing parent's child_exit + child_exit_motion while child is already leaving does not alter it.
    rt.update(|s, tx| {
        s.fast_override = true;
        tx.animated();
    });
    rt.frame(0.0);
    rt.frame(0.1);
    let second = find_item(&rt, "item").expect("already-exiting child kept its 0.4 s exit");
    assert!((second.opacity - 0.5).abs() < 1e-3, "got {}", second.opacity);
    assert!(second.rect[0] < -10.0, "kept original left exit, got {}", second.rect[0]);
}

#[test]
fn child_exit_timed_curves_respect_reduced_motion_and_tx_instant() {
    // Short 140 ms curve under Reduce Motion fades in place (x == 0, EASE_IN_OUT) and finishes by 140 ms.
    fn view_short(show: &bool, _: &mut Cx<bool>) -> El {
        let parent = col().key("parent");
        if *show {
            parent.child(
                el().key("item")
                    .size(40.0, 40.0)
                    .fill(Color::WHITE)
                    .transition(Transition::offset(24.0, 0.0))
                    .transition_motion(Anim::INSTANT, Curve::tween(0.14, Easing::EASE_OUT)),
            )
        } else {
            parent.child_exit(Transition::offset(-24.0, 0.0))
        }
    }

    let mut short_rm = Runtime::new(true, view_short, (200.0, 100.0), Env::new(true, 1.0));
    short_rm.set_system_reduced_motion(true);
    short_rm.frame(0.0);
    short_rm.update(|show, tx| {
        *show = false;
        tx.animated();
    });
    short_rm.frame(0.0);
    short_rm.frame(0.07);
    let mid = find_item(&short_rm, "item").expect("short curve still crossfading at 70 ms");
    assert!((mid.rect[0] - 0.0).abs() < 1e-4, "Reduce Motion fades in place without offset, got {}", mid.rect[0]);
    let expected_rm_p = 1.0 - Easing::EASE_IN_OUT.eval(0.5);
    assert!(
        (mid.opacity - expected_rm_p).abs() < 1e-3,
        "Reduce Motion maps short tween to EASE_IN_OUT: expected {expected_rm_p:.5}, got {:.5}",
        mid.opacity
    );
    short_rm.frame(0.07);
    assert!(find_item(&short_rm, "item").is_none(), "short curve finishes at 140 ms under Reduce Motion");

    // Long 0.6 s parent child_exit_motion under Reduce Motion compresses to REDUCED_FADE (0.18 s) in place.
    fn view_long(show: &bool, _: &mut Cx<bool>) -> El {
        let parent = col().key("parent");
        if *show {
            parent.child(el().key("item").size(40.0, 40.0).fill(Color::WHITE))
        } else {
            parent
                .child_exit(Transition::offset(-24.0, 0.0))
                .child_exit_motion(Curve::linear(0.6))
        }
    }

    let mut long_rm = Runtime::new(true, view_long, (200.0, 100.0), Env::new(true, 1.0));
    long_rm.set_system_reduced_motion(true);
    long_rm.frame(0.0);
    long_rm.update(|show, tx| {
        *show = false;
        tx.animated();
    });
    long_rm.frame(0.0);
    long_rm.frame(0.09);
    let long_mid = find_item(&long_rm, "item").expect("REDUCED_FADE still active at 90 ms");
    assert!((long_mid.rect[0] - 0.0).abs() < 1e-4, "Reduce Motion removes travel, got {}", long_mid.rect[0]);
    long_rm.frame(0.11);
    assert!(find_item(&long_rm, "item").is_none(), "long child_exit_motion capped to REDUCED_FADE (0.18 s)");

    // Tx::instant() unmounts immediately regardless of child_exit_motion.
    let mut inst = Runtime::new(true, view_long, (200.0, 100.0), Env::new(true, 1.0));
    inst.frame(0.0);
    inst.update(|show, tx| {
        *show = false;
        tx.instant();
    });
    inst.frame(1.0 / 120.0);
    assert!(find_item(&inst, "item").is_none(), "Tx::instant unmounts immediately");
}

#[test]
fn memo_reuse_same_visual_tracks_child_exit_motion() {
    let base = col().child_exit(Transition::offset(-24.0, 0.0));
    let fast_a = col()
        .child_exit(Transition::offset(-24.0, 0.0))
        .child_exit_motion(Curve::linear(0.14));
    let fast_b = col()
        .child_exit(Transition::offset(-24.0, 0.0))
        .child_exit_motion(Curve::linear(0.14));
    let slow = col()
        .child_exit(Transition::offset(-24.0, 0.0))
        .child_exit_motion(Curve::linear(0.60));
    assert!(commit::memo_reuse::same_visual(&fast_a.vis, &fast_b.vis));
    assert!(!commit::memo_reuse::same_visual(&base.vis, &fast_a.vis));
    assert!(!commit::memo_reuse::same_visual(&fast_a.vis, &slow.vis));
}

#[test]
fn child_exit_motion_preserves_el_and_tx_sizes() {
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert_eq!(std::mem::size_of::<crate::el::Visual>(), 32);
    assert!(std::mem::size_of::<Tx>() <= 400);
}
#[test]
fn keep_own_exit_lets_none_child_leave_at_once_while_sibling_slides() {
    fn page(shown: &bool, _: &mut Cx<bool>) -> El {
        let mut parent = col().key("parent").size(200.0, 200.0);
        if *shown {
            parent = parent
                .child(el().key("page").size(100.0, 40.0).fill(Color::WHITE))
                .child(
                    el().key("still")
                        .size(100.0, 40.0)
                        .fill(Color::WHITE)
                        .transition(Transition::none())
                        .keep_own_exit(),
                );
        }
        parent
            .child_exit(Transition::offset(-200.0, 0.0))
            .child_exit_motion(Curve::linear(0.4))
            .child_exit_opacity_motion(Curve::linear(0.4))
    }

    let mut rt = Runtime::new(true, page, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|shown, tx| {
        *shown = false;
        tx.animated();
    });
    rt.frame(0.0);
    assert!(find_item(&rt, "page").is_some_and(|e| e.exiting), "sibling slides out");
    assert!(
        find_item(&rt, "still").is_none_or(|e| e.opacity == 0.0),
        "opted-out Transition::none child is gone on the removal frame"
    );
    rt.frame(1.0 / 60.0);
    assert!(find_item(&rt, "page").is_some_and(|e| e.exiting), "sibling still exiting");
    assert!(find_item(&rt, "still").is_none(), "opted-out Transition::none child unmounted");
}

#[test]
fn keep_own_exit_ignores_parent_exit_and_curve_overrides_and_respects_tx_instant() {
    fn page(shown: &bool, _: &mut Cx<bool>) -> El {
        let mut parent = col().key("parent").size(200.0, 200.0);
        if *shown {
            parent = parent
                .child(
                    el().key("own")
                        .size(40.0, 40.0)
                        .fill(Color::WHITE)
                        .transition(Transition::offset(24.0, 0.0))
                        .transition_motion(Anim::INSTANT, Curve::linear(0.40))
                        .transition_opacity_motion(Anim::INSTANT, Curve::linear(0.20))
                        .keep_own_exit(),
                )
                .child(
                    el().key("sibling")
                        .size(40.0, 40.0)
                        .fill(Color::WHITE)
                        .transition(Transition::offset(24.0, 0.0)),
                );
        } else {
            parent = parent
                .child_exit(Transition::offset(-200.0, 0.0))
                .child_exit_motion(Anim::INSTANT)
                .child_exit_opacity_motion(Anim::INSTANT);
        }
        parent
    }

    let mut rt = Runtime::new(true, page, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|shown, tx| {
        *shown = false;
        tx.animated();
    });
    rt.frame(0.0);
    rt.frame(0.10);
    let own = find_item(&rt, "own").expect("opted-out child keeps its own exit curves");
    assert!(own.exiting);
    assert!((own.rect[0] - 6.0).abs() < 0.5, "own spatial curve (24 * 0.25 = 6): x={}", own.rect[0]);
    assert!((own.opacity - 0.5).abs() < 2e-2, "own opacity curve (1 - 0.5 = 0.5): {}", own.opacity);
    assert!(find_item(&rt, "sibling").is_none(), "sibling followed parent's instant exit");

    // Parent child_exit(Transition::none()) also does not override keep_own_exit.
    fn page_parent_none(shown: &bool, _: &mut Cx<bool>) -> El {
        let parent = col().key("parent").size(200.0, 200.0).child_exit(Transition::none());
        if *shown {
            parent.child(
                el().key("own")
                    .size(40.0, 40.0)
                    .fill(Color::WHITE)
                    .transition(Transition::opacity())
                    .transition_motion(Anim::INSTANT, Curve::linear(0.20))
                    .keep_own_exit(),
            )
        } else {
            parent
        }
    }
    let mut rt_none = Runtime::new(true, page_parent_none, (200.0, 200.0), Env::new(true, 1.0));
    rt_none.frame(0.0);
    rt_none.update(|shown, tx| {
        *shown = false;
        tx.animated();
    });
    rt_none.frame(0.0);
    rt_none.frame(0.10);
    let fading = find_item(&rt_none, "own").expect("keeps own fade under child_exit(none)");
    assert!((fading.opacity - 0.5).abs() < 2e-2, "opacity={}", fading.opacity);

    // Tx::instant() still unmounts an opted-out child immediately.
    let mut inst = Runtime::new(true, page, (200.0, 200.0), Env::new(true, 1.0));
    inst.frame(0.0);
    inst.update(|shown, tx| {
        *shown = false;
        tx.instant();
    });
    inst.frame(1.0 / 120.0);
    assert!(find_item(&inst, "own").is_none(), "Tx::instant unmounts immediately");

    // Memo reuse compares keep_own_exit.
    let plain = el();
    let kept_a = el().keep_own_exit();
    let kept_b = el().keep_own_exit();
    assert!(commit::memo_reuse::same_visual(&kept_a.vis, &kept_b.vis));
    assert!(!commit::memo_reuse::same_visual(&plain.vis, &kept_a.vis));
}
