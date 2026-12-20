//! Unit tests for the bounded thread-local `Rc<(Anim, Anim)>` motion pair cache and outlined
//! motion setter shims in [`super`].

use std::cell::Cell;
use std::rc::Rc;

use rune_core::rest_hooks::run_thread_rest_hooks;
use rune_motion::{
    Anim, Blend, CubicBezier, Curve, Decay, Easing, Spring, SpringPair, StepPosition, Velocity,
};

use super::{
    MOTION_PAIR_CACHE_LEN, anim_bits_eq, cached_motion_pair, clear_motion_pair_cache,
    motion_pair_cache_counts, with_motion_pair_cache_borrowed,
};
use crate::el::{El, ElColdSlot, el};

fn hover_rc(node: &El) -> &Rc<(Anim, Anim)> {
    node.vis.hover_motion.as_ref().expect("hover_motion set")
}

fn press_rc(node: &El) -> &Rc<(Anim, Anim)> {
    node.vis.press_motion.as_ref().expect("press_motion set")
}

fn hover_within_rc(node: &El) -> &Rc<(Anim, Anim)> {
    node.vis.hover_within.as_ref().expect("hover_within set")
}

fn group_rc(node: &El) -> &Rc<(Anim, Anim)> {
    node.vis.group_motion.as_ref().expect("group_motion set")
}

fn custom_pair(i: usize) -> (Anim, Anim) {
    let d = 0.05 + (i as f32) * 0.01;
    (Anim::new(Curve::linear(d)), Anim::new(Curve::linear(d + 0.005)))
}

#[test]
fn instant_pairs_share_dedicated_slot_across_all_six_setters() {
    clear_motion_pair_cache();
    assert_eq!(motion_pair_cache_counts(), (0, 0));

    let a = el().hover_motion(Anim::INSTANT, Anim::INSTANT);
    let b = el().token_hover_motion(Curve::Instant, Spring::NONE);
    let c = el().press_motion(SpringPair::NONE, Anim::INSTANT);
    let d = el().token_press_motion(Spring::NONE, Curve::Instant);
    let e = el().hover_motion_within(Anim::INSTANT, SpringPair::NONE);
    let f = el().group_motion(Curve::Instant, Curve::Instant);

    let base = hover_rc(&a);
    assert!(Rc::ptr_eq(base, hover_rc(&b)));
    assert!(Rc::ptr_eq(base, press_rc(&c)));
    assert!(Rc::ptr_eq(base, press_rc(&d)));
    assert!(Rc::ptr_eq(base, hover_within_rc(&e)));
    assert!(Rc::ptr_eq(base, group_rc(&f)));
    assert_eq!(motion_pair_cache_counts(), (1, 0));
}

#[test]
fn custom_pairs_share_rc_and_keep_instant_slot_isolated() {
    clear_motion_pair_cache();

    let enter = Spring::new(0.2, 0.0);
    let exit = Curve::tween(0.15, Easing::EASE_OUT);
    let instant_rc = cached_motion_pair(Anim::INSTANT, Anim::INSTANT);

    let h = el().hover_motion(enter, exit);
    let th = el().token_hover_motion(Anim::from(enter), Anim::from(exit));
    let p = el().press_motion(enter, exit);
    let tp = el().token_press_motion(enter, exit);
    let hw = el().hover_motion_within(enter, exit);
    let g = el().group_motion(enter, exit);

    let pair_rc = hover_rc(&h);
    assert!(Rc::ptr_eq(pair_rc, hover_rc(&th)));
    assert!(Rc::ptr_eq(pair_rc, press_rc(&p)));
    assert!(Rc::ptr_eq(pair_rc, press_rc(&tp)));
    assert!(Rc::ptr_eq(pair_rc, hover_within_rc(&hw)));
    assert!(Rc::ptr_eq(pair_rc, group_rc(&g)));
    assert!(!Rc::ptr_eq(pair_rc, &instant_rc));

    let reversed = el().hover_motion(exit, enter);
    let left_instant = el().hover_motion(Anim::INSTANT, exit);
    let right_instant = el().hover_motion(enter, Anim::INSTANT);
    assert!(!Rc::ptr_eq(pair_rc, hover_rc(&reversed)));
    assert!(!Rc::ptr_eq(pair_rc, hover_rc(&left_instant)));
    assert!(!Rc::ptr_eq(hover_rc(&left_instant), hover_rc(&right_instant)));
    assert_eq!(motion_pair_cache_counts(), (1, 4));

    // Filling past the MRU capacity must not evict the dedicated instant slot.
    for i in 0..(MOTION_PAIR_CACHE_LEN + 4) {
        let (a, b) = custom_pair(i);
        let _ = cached_motion_pair(a, b);
    }
    assert_eq!(motion_pair_cache_counts(), (1, MOTION_PAIR_CACHE_LEN));
    assert!(Rc::ptr_eq(&instant_rc, &cached_motion_pair(Anim::INSTANT, Anim::INSTANT)));
}

#[test]
fn anim_bits_eq_distinguishes_every_field_variant_and_signed_zero() {
    static STOPS_A: [[f32; 2]; 2] = [[0.0, 0.0], [1.0, 1.0]];
    static STOPS_B: [[f32; 2]; 2] = [[0.0, 0.0], [1.0, 1.0]];
    static STOPS_NEG_ZERO: [[f32; 2]; 2] = [[-0.0, 0.0], [1.0, 1.0]];
    static STOPS_SHORT: [[f32; 2]; 1] = [[0.0, 0.0]];

    assert!(anim_bits_eq(
        &Anim::new(Curve::tween(0.2, Easing::Piecewise(&STOPS_A))),
        &Anim::new(Curve::tween(0.2, Easing::Piecewise(&STOPS_B))),
    ));

    let variants = [
        Anim::INSTANT,
        Anim::new(Curve::Spring(Spring::NONE)),
        Anim::new(Curve::Spring(Spring { duration: 0.2, bounce: 0.0 })),
        Anim::new(Curve::Spring(Spring { duration: 0.2, bounce: -0.0 })),
        Anim::new(Curve::Spring(Spring { duration: 0.25, bounce: 0.0 })),
        Anim::new(Curve::Spring(Spring { duration: 0.2, bounce: 0.1 })),
        Anim::new(Curve::Tween { duration: 0.2, easing: Easing::Linear }),
        Anim::new(Curve::Tween { duration: 0.0, easing: Easing::Linear }),
        Anim::new(Curve::Tween { duration: -0.0, easing: Easing::Linear }),
        Anim::new(Curve::Tween { duration: 0.2, easing: Easing::EASE_IN }),
        Anim::new(Curve::Tween { duration: 0.2, easing: Easing::EASE_OUT }),
        Anim::new(Curve::Tween {
            duration: 0.2,
            easing: Easing::CubicBezier(CubicBezier { x1: 0.0, y1: 0.0, x2: 1.0, y2: 1.0 }),
        }),
        Anim::new(Curve::Tween {
            duration: 0.2,
            easing: Easing::CubicBezier(CubicBezier { x1: -0.0, y1: 0.0, x2: 1.0, y2: 1.0 }),
        }),
        Anim::new(Curve::Tween {
            duration: 0.2,
            easing: Easing::CubicBezier(CubicBezier { x1: 0.0, y1: -0.0, x2: 1.0, y2: 1.0 }),
        }),
        Anim::new(Curve::Tween {
            duration: 0.2,
            easing: Easing::CubicBezier(CubicBezier { x1: 0.0, y1: 0.0, x2: 0.5, y2: 1.0 }),
        }),
        Anim::new(Curve::Tween {
            duration: 0.2,
            easing: Easing::CubicBezier(CubicBezier { x1: 0.0, y1: 0.0, x2: 1.0, y2: 0.5 }),
        }),
        Anim::new(Curve::Tween { duration: 0.2, easing: Easing::Steps(4, StepPosition::Start) }),
        Anim::new(Curve::Tween { duration: 0.2, easing: Easing::Steps(4, StepPosition::End) }),
        Anim::new(Curve::Tween { duration: 0.2, easing: Easing::Steps(5, StepPosition::Start) }),
        Anim::new(Curve::Tween { duration: 0.2, easing: Easing::Piecewise(&STOPS_A) }),
        Anim::new(Curve::Tween { duration: 0.2, easing: Easing::Piecewise(&STOPS_NEG_ZERO) }),
        Anim::new(Curve::Tween { duration: 0.2, easing: Easing::Piecewise(&STOPS_SHORT) }),
        Anim::new(Curve::Decay(Decay { rate: 0.0 })),
        Anim::new(Curve::Decay(Decay { rate: -0.0 })),
        Anim::new(Curve::Decay(Decay { rate: 2.0 })),
        Anim::new(Curve::Hermite { duration: 0.2, end_velocity: 0.0 }),
        Anim::new(Curve::Hermite { duration: 0.2, end_velocity: -0.0 }),
        Anim::new(Curve::Hermite { duration: -0.0, end_velocity: 0.0 }),
        Anim { delay: -0.0, ..Anim::INSTANT },
        Anim { delay: 0.05, ..Anim::INSTANT },
        Anim { delay: f32::from_bits(0x7fc0_0000), ..Anim::INSTANT },
        Anim { delay: f32::from_bits(0x7fc0_0001), ..Anim::INSTANT },
        Anim { blend: Blend::Merge, ..Anim::INSTANT },
        Anim { blend: Blend::Additive, ..Anim::INSTANT },
        Anim { blend: Blend::Proportional, ..Anim::INSTANT },
        Anim { velocity: Velocity::Zero, ..Anim::INSTANT },
        Anim { velocity: Velocity::Uniform(0.0), ..Anim::INSTANT },
        Anim { velocity: Velocity::Uniform(-0.0), ..Anim::INSTANT },
        Anim { velocity: Velocity::Uniform(1.5), ..Anim::INSTANT },
        Anim { token: 1, ..Anim::INSTANT },
        Anim { preserve_reduced_easing: true, ..Anim::INSTANT },
        Anim { rest_within: Some(0.0), ..Anim::INSTANT },
        Anim { rest_within: Some(-0.0), ..Anim::INSTANT },
        Anim { rest_within: Some(0.01), ..Anim::INSTANT },
        Anim { rest_within: Some(f32::from_bits(0x7fc0_0000)), ..Anim::INSTANT },
    ];

    for (i, a) in variants.iter().enumerate() {
        assert_eq!(ElColdSlot::anim_eq_instant_bits(a), i == 0, "instant mismatch at {i}: {a:?}");
        for (j, b) in variants.iter().enumerate() {
            assert_eq!(anim_bits_eq(a, b), i == j, "collision between {i} ({a:?}) and {j} ({b:?})");
        }
    }

    // `-0.0` delay must not alias `(Anim::INSTANT, Anim::INSTANT)` or populate the instant slot.
    clear_motion_pair_cache();
    let neg_zero = Anim { delay: -0.0, ..Anim::INSTANT };
    let r_neg = cached_motion_pair(neg_zero, Anim::INSTANT);
    assert_eq!(motion_pair_cache_counts(), (0, 1));
    let r_pos = cached_motion_pair(Anim::INSTANT, Anim::INSTANT);
    assert_eq!(motion_pair_cache_counts(), (1, 1));
    assert!(!Rc::ptr_eq(&r_neg, &r_pos));
    assert!(Rc::ptr_eq(&r_neg, &cached_motion_pair(neg_zero, Anim::INSTANT)));
}

#[test]
fn mru_eviction_bounds_cache_and_keeps_recently_used_entry() {
    clear_motion_pair_cache();

    let held: Vec<Rc<(Anim, Anim)>> = (0..MOTION_PAIR_CACHE_LEN)
        .map(|i| {
            let (a, b) = custom_pair(i);
            cached_motion_pair(a, b)
        })
        .collect();
    assert_eq!(motion_pair_cache_counts(), (0, MOTION_PAIR_CACHE_LEN));

    // Promote entry 0 from LRU to MRU so entry 1 becomes the eviction victim.
    let (a0, b0) = custom_pair(0);
    assert!(Rc::ptr_eq(&held[0], &cached_motion_pair(a0, b0)));

    let (a_new, b_new) = custom_pair(MOTION_PAIR_CACHE_LEN);
    let _ = cached_motion_pair(a_new, b_new);
    assert_eq!(motion_pair_cache_counts(), (0, MOTION_PAIR_CACHE_LEN));
    assert_eq!(Rc::strong_count(&held[1]), 1, "LRU entry 1 should be evicted");
    assert_eq!(Rc::strong_count(&held[0]), 2, "promoted entry 0 should stay cached");

    let (a1, b1) = custom_pair(1);
    let fresh_1 = cached_motion_pair(a1, b1);
    assert!(!Rc::ptr_eq(&held[1], &fresh_1));

    for i in (MOTION_PAIR_CACHE_LEN + 1)..(MOTION_PAIR_CACHE_LEN + 33) {
        let (a, b) = custom_pair(i);
        let _ = cached_motion_pair(a, b);
    }
    assert_eq!(motion_pair_cache_counts(), (0, MOTION_PAIR_CACHE_LEN));
}

#[test]
fn hover_and_press_override_precedence_and_flags_preserved() {
    clear_motion_pair_cache();
    let fast = Anim::INSTANT;
    let mid = Anim::new(Curve::linear(0.2));
    let slow = Anim::new(Curve::linear(0.4));

    // Explicit `hover_motion` blocks a later `token_hover_motion` without populating the cache.
    let explicit_then_token = el().hover_motion(fast, fast).token_hover_motion(mid, mid);
    assert_eq!(explicit_then_token.hover_motion_curves(), Some((fast, fast)));
    assert!(!explicit_then_token.vis.hover_motion_default);
    assert_eq!(motion_pair_cache_counts(), (1, 0));

    // Explicit `hover_motion` overrides an earlier `token_hover_motion` and clears the flag.
    let token_then_explicit = el().token_hover_motion(slow, slow).hover_motion(fast, fast);
    assert_eq!(token_then_explicit.hover_motion_curves(), Some((fast, fast)));
    assert!(!token_then_explicit.vis.hover_motion_default);

    // `token_hover_motion` may overwrite an earlier `token_hover_motion` and keeps the flag set.
    let token_then_token = el().token_hover_motion(slow, slow).token_hover_motion(mid, mid);
    assert_eq!(token_then_token.hover_motion_curves(), Some((mid, mid)));
    assert!(token_then_token.vis.hover_motion_default);

    // `hover_motion_within` leaves `hover_motion` and `hover_motion_default` untouched so an
    // enclosing ancestor still overrides token defaults (but not explicit `hover_motion`).
    let token_with_within = el().token_hover_motion(slow, slow).hover_motion_within(fast, fast);
    assert_eq!(token_with_within.hover_motion_curves(), Some((slow, slow)));
    assert_eq!(token_with_within.hover_within_curves(), Some((fast, fast)));
    assert!(token_with_within.vis.hover_motion_default);

    let explicit_with_within = el().hover_motion(slow, slow).hover_motion_within(fast, fast);
    assert_eq!(explicit_with_within.hover_motion_curves(), Some((slow, slow)));
    assert_eq!(explicit_with_within.hover_within_curves(), Some((fast, fast)));
    assert!(!explicit_with_within.vis.hover_motion_default);

    // `press_motion` overrides `token_press_motion`; `token_press_motion` never overwrites an
    // already-set `press_motion` (and skips cache insertion when ignored).
    clear_motion_pair_cache();
    let press_explicit_first = el().press_motion(fast, fast).token_press_motion(mid, mid);
    assert_eq!(press_explicit_first.press_motion_curves(), Some((fast, fast)));
    assert_eq!(motion_pair_cache_counts(), (1, 0));

    let press_token_first = el().token_press_motion(slow, slow).press_motion(fast, fast);
    assert_eq!(press_token_first.press_motion_curves(), Some((fast, fast)));

    let press_token_twice = el().token_press_motion(slow, slow).token_press_motion(mid, mid);
    assert_eq!(press_token_twice.press_motion_curves(), Some((slow, slow)));
}

#[test]
fn rest_hook_drains_cache_and_reentrancy_falls_back_cleanly() {
    clear_motion_pair_cache();
    let (a, b) = custom_pair(0);

    let held_instant = cached_motion_pair(Anim::INSTANT, Anim::INSTANT);
    let held_custom = cached_motion_pair(a, b);
    assert_eq!(motion_pair_cache_counts(), (1, 1));
    assert_eq!(Rc::strong_count(&held_instant), 2);
    assert_eq!(Rc::strong_count(&held_custom), 2);

    run_thread_rest_hooks();
    assert_eq!(motion_pair_cache_counts(), (0, 0));
    assert_eq!(Rc::strong_count(&held_instant), 1);
    assert_eq!(Rc::strong_count(&held_custom), 1);

    // Re-populating after rest() returns fresh `Rc`s, caches them again, and drains on a second rest.
    let next_instant = cached_motion_pair(Anim::INSTANT, Anim::INSTANT);
    let next_custom = cached_motion_pair(a, b);
    assert!(!Rc::ptr_eq(&held_instant, &next_instant));
    assert!(!Rc::ptr_eq(&held_custom, &next_custom));
    assert!(Rc::ptr_eq(&next_instant, &cached_motion_pair(Anim::INSTANT, Anim::INSTANT)));
    assert!(Rc::ptr_eq(&next_custom, &cached_motion_pair(a, b)));

    run_thread_rest_hooks();
    assert_eq!(motion_pair_cache_counts(), (0, 0));
    assert_eq!(Rc::strong_count(&next_instant), 1);
    assert_eq!(Rc::strong_count(&next_custom), 1);

    // Active `RefCell` borrow (re-entrancy) falls back to direct allocation without panicking.
    with_motion_pair_cache_borrowed(|| {
        clear_motion_pair_cache();
        let r1 = cached_motion_pair(Anim::INSTANT, Anim::INSTANT);
        let r2 = cached_motion_pair(Anim::INSTANT, Anim::INSTANT);
        assert!(!Rc::ptr_eq(&r1, &r2));
    });
    assert_eq!(motion_pair_cache_counts(), (0, 0));
}

#[test]
fn token_motion_setters_skip_into_conversion_when_ignored() {
    struct CountedAnim {
        anim: Anim,
        calls: Rc<Cell<usize>>,
    }

    impl From<CountedAnim> for Anim {
        fn from(value: CountedAnim) -> Self {
            value.calls.set(value.calls.get() + 1);
            value.anim
        }
    }

    clear_motion_pair_cache();
    let fast = Anim::INSTANT;
    let slow = Anim::new(Curve::linear(0.4));
    let mid = Anim::new(Curve::linear(0.2));
    let calls = Rc::new(Cell::new(0));
    let counted = |anim| CountedAnim { anim, calls: Rc::clone(&calls) };

    // Ignored `token_hover_motion` after explicit `hover_motion` skips `Into::into`.
    let h_ignored = el().hover_motion(fast, fast).token_hover_motion(counted(slow), counted(slow));
    assert_eq!(h_ignored.hover_motion_curves(), Some((fast, fast)));
    assert_eq!(calls.get(), 0);
    assert_eq!(motion_pair_cache_counts(), (1, 0));

    // Applied `token_hover_motion` on unset element calls `Into::into` once per argument.
    let h = el().token_hover_motion(counted(slow), counted(slow));
    assert_eq!(calls.get(), 2);
    assert_eq!(h.hover_motion_curves(), Some((slow, slow)));

    // Applied `token_hover_motion` overwriting an earlier token default calls `Into::into` twice.
    let h2 = h.token_hover_motion(counted(mid), counted(mid));
    assert_eq!(calls.get(), 4);
    assert_eq!(h2.hover_motion_curves(), Some((mid, mid)));

    // Ignored `token_press_motion` after explicit or earlier token `press_motion` skips `Into::into`.
    calls.set(0);
    let p_ignored_explicit =
        el().press_motion(fast, fast).token_press_motion(counted(slow), counted(slow));
    assert_eq!(p_ignored_explicit.press_motion_curves(), Some((fast, fast)));
    let p_ignored_token =
        el().token_press_motion(fast, fast).token_press_motion(counted(slow), counted(slow));
    assert_eq!(p_ignored_token.press_motion_curves(), Some((fast, fast)));
    assert_eq!(calls.get(), 0);

    // Applied `token_press_motion` on unset element calls `Into::into` once per argument.
    let p = el().token_press_motion(counted(slow), counted(slow));
    assert_eq!(calls.get(), 2);
    assert_eq!(p.press_motion_curves(), Some((slow, slow)));
}
