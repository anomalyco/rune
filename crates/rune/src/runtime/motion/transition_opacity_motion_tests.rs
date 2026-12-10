//! End-to-end tests for `El::transition_opacity_motion` and `El::child_exit_opacity_motion` (#4520).
use super::*;
use crate::color::Color;
use crate::el::{col, el};
use crate::{Anim, Curve, Easing, Spring, SpringPair, Transition};

fn find_item<S>(rt: &Runtime<S>, key: &str) -> Option<crate::ElementInfo> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key))
}

#[test]
fn transition_opacity_motion_decouples_opacity_and_blur_from_spatial_spring() {
    fn view(shown: &bool, _: &mut Cx<bool>) -> El {
        let spatial = Spring::from_omega_zeta(380.0_f32.sqrt(), 0.8);
        let tr = Transition::blur_replace().springs(SpringPair::new(spatial, spatial));
        col().size(200.0, 120.0).children(shown.then(|| {
            el().key("dialog")
                .size(100.0, 60.0)
                .fill(Color::WHITE)
                .transition(tr)
                .transition_opacity_motion(
                    Curve::tween(0.10, Easing::EASE_OUT),
                    Curve::linear(0.10),
                )
        }))
    }

    let mut rt = Runtime::new(false, view, (200.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);

    rt.update(|s, tx| {
        *s = true;
        tx.animated();
    });
    rt.frame(0.0);
    rt.frame(0.05);
    let mid = find_item(&rt, "dialog").expect("dialog entering at 50 ms");
    let expected_op = Easing::EASE_OUT.eval(0.5);
    assert!(
        (mid.opacity - expected_op).abs() < 2e-2,
        "opacity should follow 100 ms EASE_OUT (~{expected_op:.3}), got {:.3}",
        mid.opacity
    );
    assert!(mid.scale < 0.98, "scale should lag on spatial spring, got {:.4}", mid.scale);

    rt.frame(0.055);
    let fx_done = find_item(&rt, "dialog").expect("dialog still present at 105 ms");
    assert!((fx_done.opacity - 1.0).abs() < 1e-3, "opacity finished at 105 ms, got {}", fx_done.opacity);
    assert!(fx_done.blur < 1e-3, "blur finished at 105 ms, got {}", fx_done.blur);
    assert!(fx_done.scale < 0.995, "scale still springing at 105 ms, got {}", fx_done.scale);

    // Settle completely.
    rt.frame(1.5);
    let rest = find_item(&rt, "dialog").expect("dialog settled");
    assert!((rest.opacity - 1.0).abs() < 1e-4);
    assert!((rest.scale - 1.0).abs() < 1e-4);

    // Exit: 100 ms linear opacity vs slower spatial spring.
    rt.update(|s, tx| {
        *s = false;
        tx.animated();
    });
    rt.frame(0.0);
    rt.frame(0.05);
    let ex_mid = find_item(&rt, "dialog").expect("dialog exiting at 50 ms");
    assert!(ex_mid.exiting);
    assert!((ex_mid.opacity - 0.5).abs() < 2e-2, "exit opacity ~0.5, got {}", ex_mid.opacity);
    assert!(ex_mid.scale > 0.98, "exit scale still near 1.0 on spring, got {}", ex_mid.scale);

    rt.frame(0.06);
    assert!(find_item(&rt, "dialog").is_none(), "dialog retired once opacity faded below 1/255");
}

#[test]
fn transition_opacity_motion_exit_waits_for_slow_opacity_after_fast_spatial() {
    fn view(shown: &bool, _: &mut Cx<bool>) -> El {
        col().size(200.0, 100.0).children(shown.then(|| {
            el().key("card")
                .size(60.0, 40.0)
                .fill(Color::WHITE)
                .transition(Transition::offset(30.0, 0.0).combined(Transition::opacity()))
                .transition_motion(Anim::INSTANT, Curve::linear(0.08))
                .transition_opacity_motion(Anim::INSTANT, Curve::linear(0.32))
        }))
    }

    let mut rt = Runtime::new(true, view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|s, tx| {
        *s = false;
        tx.animated();
    });
    rt.frame(0.0);

    // At 100 ms: spatial exit (80 ms) is already settled at x = 30, opacity is still ~0.6875.
    rt.frame(0.10);
    let mid = find_item(&rt, "card").expect("card must stay exiting while opacity fades");
    assert!(mid.exiting);
    assert!((mid.rect[0] - 30.0).abs() < 0.5, "spatial settled at x = 30, got {}", mid.rect[0]);
    assert!((mid.opacity - (1.0 - 0.10 / 0.32)).abs() < 2e-2, "got opacity {}", mid.opacity);

    rt.frame(0.24);
    assert!(find_item(&rt, "card").is_none(), "card unmounted once opacity finished");
}

#[test]
fn child_exit_opacity_motion_overrides_child_in_either_order_and_respects_reduced_motion() {
    #[derive(Clone, Copy)]
    struct State {
        show: bool,
        opacity_first: bool,
    }
    fn page(s: &State, _: &mut Cx<State>) -> El {
        let parent = col().key("parent");
        if s.show {
            parent.child(
                el().key("item")
                    .size(40.0, 40.0)
                    .fill(Color::WHITE)
                    .transition(Transition::offset(24.0, 0.0))
                    .transition_opacity_motion(Anim::INSTANT, Curve::linear(0.90)),
            )
        } else {
            let t = Transition::offset(-24.0, 0.0);
            let spatial = Curve::linear(0.08);
            let fx = Curve::linear(0.24);
            if s.opacity_first {
                parent.child_exit_opacity_motion(fx).child_exit_motion(spatial).child_exit(t)
            } else {
                parent.child_exit(t).child_exit_motion(spatial).child_exit_opacity_motion(fx)
            }
        }
    }

    for opacity_first in [false, true] {
        let mut rt = Runtime::new(
            State { show: true, opacity_first },
            page,
            (200.0, 100.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.update(|s, tx| {
            s.show = false;
            tx.animated();
        });
        rt.frame(0.0);

        // At 120 ms: spatial exit (80 ms) already reached -24, opacity is 0.5 of 240 ms override.
        rt.frame(0.12);
        let mid = find_item(&rt, "item").expect("item still exiting on 240 ms opacity curve");
        assert!(mid.exiting);
        assert!((mid.rect[0] - (-24.0)).abs() < 0.5, "order={opacity_first}: x={}", mid.rect[0]);
        assert!((mid.opacity - 0.5).abs() < 2e-2, "order={opacity_first}: opacity={}", mid.opacity);

        rt.frame(0.13);
        assert!(find_item(&rt, "item").is_none(), "order={opacity_first}: unmounted at 250 ms");
    }

    // Reduce Motion caps long child_exit_opacity_motion to REDUCED_FADE (0.18 s) and drops travel.
    let mut rm = Runtime::new(
        State { show: true, opacity_first: false },
        page,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rm.set_system_reduced_motion(true);
    rm.frame(0.0);
    rm.update(|s, tx| {
        s.show = false;
        tx.animated();
    });
    rm.frame(0.0);
    rm.frame(0.09);
    let mid = find_item(&rm, "item").expect("reduced fade still running at 90 ms");
    assert!((mid.rect[0] - 0.0).abs() < 1e-4, "travel suppressed under Reduce Motion");
    rm.frame(0.11);
    assert!(find_item(&rm, "item").is_none(), "240 ms fade capped to 180 ms REDUCED_FADE");

    // Tx::instant unmounts immediately regardless of child_exit_opacity_motion.
    let mut inst = Runtime::new(
        State { show: true, opacity_first: false },
        page,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    inst.frame(0.0);
    inst.update(|s, tx| {
        s.show = false;
        tx.instant();
    });
    inst.frame(1.0 / 120.0);
    assert!(find_item(&inst, "item").is_none(), "Tx::instant unmounts immediately");
}

#[test]
fn memo_reuse_and_struct_sizes_hold_for_transition_opacity_motion() {
    let base = col().child_exit(Transition::scale(0.9));
    let fast_a = col().child_exit(Transition::scale(0.9)).child_exit_opacity_motion(Curve::linear(0.10));
    let fast_b = col().child_exit(Transition::scale(0.9)).child_exit_opacity_motion(Curve::linear(0.10));
    let slow = col().child_exit(Transition::scale(0.9)).child_exit_opacity_motion(Curve::linear(0.40));
    assert!(commit::memo_reuse::same_visual(&fast_a.vis, &fast_b.vis));
    assert!(!commit::memo_reuse::same_visual(&base.vis, &fast_a.vis));
    assert!(!commit::memo_reuse::same_visual(&fast_a.vis, &slow.vis));

    assert_eq!(std::mem::size_of::<El>(), 160);
    assert_eq!(std::mem::size_of::<crate::el::Visual>(), 32);
    #[cfg(target_pointer_width = "64")]
    assert_eq!(std::mem::size_of::<Node>(), 144);
    assert!(std::mem::size_of::<Tx>() <= 400);
}
