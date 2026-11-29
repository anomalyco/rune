use super::*;
use crate::transition::{Edge, Transition};

fn roll() -> Transition {
    let t = Transition::roll(Edge::Top);
    Transition { insertion: t.insertion.kit_rules(false), removal: t.removal.kit_rules(true), ..t }
}

fn opacity(state: &Presence, p: f32) -> f32 {
    let (at0, at1) = state.pair();
    lerp_fx(at0, at1, p)[0]
}

fn retires(acts: Acts) -> bool {
    acts.into_iter().any(|a| matches!(a, Act::Retire))
}

#[test]
fn roll_exit_mid_entrance_keeps_opacity_continuous() {
    let t = roll();
    let mut state = Presence::LANDED;
    let mut generation = 0;
    step(&mut state, &mut generation, Event::Mount { ins: t.insertion, animate: true, entrance: Anim::INSTANT });
    for p in [0.2, 0.5, 0.7, 0.95] {
        let mut s = state;
        let before = opacity(&s, p);
        step(&mut s, &mut generation, Event::Exit { p, rem: t.removal, exit: Anim::INSTANT });
        assert!(s.exiting());
        let after = opacity(&s, p);
        assert!((after - before).abs() < 1e-4, "p {p}: {before} -> {after}");
    }
}

#[test]
fn roll_revive_mid_exit_keeps_opacity_continuous() {
    let t = roll();
    let mut state = Presence::LANDED;
    let mut generation = 0;
    step(&mut state, &mut generation, Event::Mount { ins: t.insertion, animate: false, entrance: Anim::INSTANT });
    step(&mut state, &mut generation, Event::Exit { p: 1.0, rem: t.removal, exit: Anim::INSTANT });
    for p in [0.35, 0.6, 0.9] {
        let mut s = state;
        let before = opacity(&s, p);
        step(&mut s, &mut generation, Event::Revive { p, ins: t.insertion, entrance: Anim::INSTANT });
        assert!(s.entering());
        let after = opacity(&s, p);
        assert!((after - before).abs() < 1e-4, "p {p}: {before} -> {after}");
    }
}

#[test]
fn faded_retires_a_roll_exit_once_its_window_has_closed() {
    let t = roll();
    let mut state = Presence::LANDED;
    let mut generation = 0;
    step(&mut state, &mut generation, Event::Mount { ins: t.insertion, animate: false, entrance: Anim::INSTANT });
    step(&mut state, &mut generation, Event::Exit { p: 1.0, rem: t.removal, exit: Anim::INSTANT });
    assert!(retires(step(&mut state, &mut generation, Event::Faded { p: 0.29 })));
    assert!(!retires(step(&mut state, &mut generation, Event::Faded { p: 0.6 })));
}

#[test]
fn reduced_sample_keeps_a_stationary_crossfade_whole() {
    let t = roll();
    let ins = fx_of(&t.insertion);
    let rem = fx_of(&t.removal);
    for p in [0.0, 0.1, 0.3, 0.5, 0.8, 1.0] {
        let incoming = sample_fx(&ins, &FX_ID, p, true);
        let outgoing = sample_fx(&rem, &FX_ID, 1.0 - p, true);
        assert!((incoming[0] + outgoing[0] - 1.0).abs() < 1e-6, "p {p}");
        assert_eq!(&incoming[1..], &FX_ID[1..]);
    }
}

#[test]
fn lerp_fx_is_exact_at_both_ends() {
    let mut a = FX_ID;
    a[0] = 0.0;
    for (lo, hi) in [(0.45, 1.0), (0.0, 0.3), (1.0, 1.0), (0.5, 0.5)] {
        a[9] = lo;
        a[10] = hi;
        assert_eq!(lerp_fx(&a, &FX_ID, 0.0)[0], 0.0, "({lo}, {hi})");
        assert_eq!(lerp_fx(&a, &FX_ID, 1.0)[0], 1.0, "({lo}, {hi})");
    }
    a[9] = 0.45;
    a[10] = 1.0;
    assert_eq!(lerp_fx(&a, &FX_ID, 0.4)[0], 0.0);
}
