use rune::{Key, KeyEvent, Mods};

use super::*;

fn key(k: Key, shift: bool) -> KeyEvent {
    KeyEvent {
        key: k,
        mods: Mods {
            shift,
            ..Mods::default()
        },
    }
}
fn dn(
    s: &mut SplitDragState,
    o: f32,
    v: f32,
    lo: f32,
    hi: f32,
    c: &SplitDragConfig,
) -> SplitDragEffects {
    step(s, SplitDragEvent::press(o, v, lo, hi), c)
}
fn mv(s: &mut SplitDragState, p: f32, c: &SplitDragConfig) -> SplitDragEffects {
    step(s, SplitDragEvent::Moved { position: p }, c)
}
fn re(
    s: &mut SplitDragState,
    o: f32,
    b: f32,
    lo: f32,
    hi: f32,
    c: &SplitDragConfig,
) -> SplitDragEffects {
    step(
        s,
        SplitDragEvent::Reanchor {
            origin: o,
            base_value: b,
            min: lo,
            max: hi,
        },
        c,
    )
}
fn rel(s: &mut SplitDragState, c: &SplitDragConfig) -> Option<SplitDragEffect> {
    step(s, SplitDragEvent::Release, c).effect
}
fn can(s: &mut SplitDragState, c: &SplitDragConfig) -> Option<SplitDragEffect> {
    step(s, SplitDragEvent::Cancel, c).effect
}
fn commit(value: f32, changed: bool) -> Option<SplitDragEffect> {
    Some(SplitDragEffect::Commit { value, changed })
}
fn cancel(restore: f32, changed: bool) -> Option<SplitDragEffect> {
    Some(SplitDragEffect::Cancel { restore, changed })
}

#[test]
fn idle_ignores_stray_events_except_press_and_reset() {
    let cfg = SplitDragConfig::points();
    let mut s = SplitDragState::default();
    assert!(s.is_idle() && !s.is_active() && !s.is_pressed() && !s.is_dragging());
    assert_eq!(
        (
            s.initial_value(),
            s.base_value(),
            s.current_value(),
            s.bounds()
        ),
        (None, None, None, None)
    );
    assert_eq!(mv(&mut s, 42.0, &cfg), SplitDragEffects::EMPTY);
    assert_eq!(
        re(&mut s, 0.0, 200.0, 100.0, 400.0, &cfg),
        SplitDragEffects::EMPTY
    );
    assert_eq!(rel(&mut s, &cfg), None);
    assert_eq!(can(&mut s, &cfg), None);
    assert!(s.is_idle());

    let reset = step(&mut s, SplitDragEvent::Reset { value: 240.0 }, &cfg);
    assert_eq!(reset.effect, Some(SplitDragEffect::Reset { value: 240.0 }));
    assert!(!reset.became_dragging && !reset.bucket_or_bound_crossed && s.is_idle());
}

#[test]
fn lifecycle_idle_pressed_dragging_release_and_cancel() {
    let cfg = SplitDragConfig::points();
    let mut s = SplitDragState::Idle;
    assert!(dn(&mut s, 100.0, 240.0, 160.0, 480.0, &cfg).is_empty());
    assert!(s.is_pressed() && s.is_active() && !s.is_dragging());
    assert_eq!(
        (s.initial_value(), s.current_value(), s.bounds()),
        (Some(240.0), Some(240.0), Some((160.0, 480.0)))
    );

    assert!(mv(&mut s, 100.0, &cfg).is_empty() && s.is_pressed());
    let first = mv(&mut s, 120.0, &cfg);
    assert!(first.became_dragging && first.live() == Some(260.0) && !first.bucket_or_bound_crossed);
    assert!(s.is_dragging() && s.current_value() == Some(260.0));

    let second = mv(&mut s, 160.0, &cfg);
    assert!(!second.became_dragging && second.live() == Some(300.0));
    assert_eq!(rel(&mut s, &cfg), commit(300.0, true));
    assert!(s.is_idle());

    dn(&mut s, 100.0, 300.0, 160.0, 480.0, &cfg);
    mv(&mut s, 150.0, &cfg);
    assert_eq!(can(&mut s, &cfg), cancel(300.0, true));
    assert!(s.is_idle());
}

#[test]
fn plain_click_release_and_cancel_report_unchanged() {
    let cfg = SplitDragConfig::points().threshold(4.0);
    let mut s = SplitDragState::Idle;
    dn(&mut s, 50.0, 240.0, 160.0, 480.0, &cfg);
    assert!(mv(&mut s, 53.0, &cfg).is_empty() && s.is_pressed());
    assert_eq!(rel(&mut s, &cfg), commit(240.0, false));
    assert!(s.is_idle());

    dn(&mut s, 50.0, 240.0, 160.0, 480.0, &cfg);
    assert_eq!(can(&mut s, &cfg), cancel(240.0, false));
    assert!(s.is_idle());
}

#[test]
fn threshold_hysteresis_zero_vs_four_points() {
    let zcfg = SplitDragConfig::points().threshold(0.0).epsilon(0.0);
    let mut z = SplitDragState::Idle;
    dn(&mut z, 10.0, 200.0, 100.0, 400.0, &zcfg);
    assert!(mv(&mut z, 10.0, &zcfg).is_empty());
    let zm = mv(&mut z, 10.25, &zcfg);
    assert!(zm.became_dragging && zm.live() == Some(200.25));

    let scfg = SplitDragConfig::points().threshold(4.0);
    let mut s = SplitDragState::Idle;
    dn(&mut s, 100.0, 240.0, 100.0, 400.0, &scfg);
    for p in [100.0, 101.5, 103.99, 98.0, 96.01] {
        assert!(mv(&mut s, p, &scfg).is_empty() && s.is_pressed(), "p={p}");
    }
    let crossed = mv(&mut s, 96.0, &scfg);
    assert!(crossed.became_dragging && crossed.live() == Some(236.0) && s.is_dragging());
    let back = mv(&mut s, 99.0, &scfg);
    assert!(!back.became_dragging && back.live() == Some(239.0) && s.is_dragging());
    assert_eq!(mv(&mut s, 100.0, &scfg).live(), Some(240.0));
    assert_eq!(rel(&mut s, &scfg), commit(240.0, false));
}

#[test]
fn forward_and_reversed_direction_and_xor_helper() {
    assert_eq!(DragDirection::from_reversed(false), DragDirection::Forward);
    assert_eq!(DragDirection::from_reversed(true), DragDirection::Reversed);
    assert_eq!(DragDirection::Forward.apply(12.0), 12.0);
    assert_eq!(DragDirection::Reversed.apply(12.0), -12.0);
    assert_eq!(DragDirection::Forward.apply(f32::NAN), 0.0);
    assert_eq!(DragDirection::Reversed.apply(f32::INFINITY), 0.0);

    for (trailing, rtl, dx, expected) in [
        (false, false, 25.0, 265.0),
        (false, true, -25.0, 265.0),
        (true, false, -25.0, 265.0),
        (true, true, 25.0, 265.0),
    ] {
        let cfg = SplitDragConfig::points().reversed(trailing ^ rtl);
        let mut s = SplitDragState::Idle;
        s.step(SplitDragEvent::press(0.0, 240.0, 160.0, 480.0), &cfg);
        assert_eq!(
            s.step(SplitDragEvent::Moved { position: dx }, &cfg).live(),
            Some(expected)
        );
    }
}

#[test]
fn clamping_inverted_bounds_and_non_finite_rejection() {
    let cfg = SplitDragConfig::points();
    let mut s = SplitDragState::Idle;
    for ev in [
        SplitDragEvent::press(f32::NAN, 240.0, 100.0, 400.0),
        SplitDragEvent::press(0.0, f32::INFINITY, 100.0, 400.0),
        SplitDragEvent::press(0.0, 240.0, f32::NEG_INFINITY, 400.0),
        SplitDragEvent::press(0.0, 240.0, 100.0, f32::NAN),
    ] {
        assert!(step(&mut s, ev, &cfg).is_empty() && s.is_idle());
    }

    dn(&mut s, 0.0, 250.0, 300.0, 200.0, &cfg);
    assert_eq!(s.bounds(), Some((300.0, 300.0)));
    assert_eq!(mv(&mut s, 10.0, &cfg).live(), Some(300.0));
    assert_eq!(clamp_value(150.0, 300.0, 200.0), Some(300.0));
    assert_eq!(clamp_value(f32::NAN, 100.0, 200.0), None);

    let snap = s;
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert!(mv(&mut s, bad, &cfg).is_empty() && s.same_bits(snap));
        assert!(
            step(&mut s, SplitDragEvent::Reset { value: bad }, &cfg).is_empty()
                && s.same_bits(snap)
        );
        assert!(re(&mut s, bad, 200.0, 100.0, 400.0, &cfg).is_empty() && s.same_bits(snap));
    }

    let mut ov = SplitDragState::Idle;
    dn(&mut ov, -f32::MAX, 240.0, 100.0, 400.0, &cfg);
    assert!(mv(&mut ov, f32::MAX, &cfg).is_empty() && ov.is_pressed());

    for bad_scale in [0.0, -200.0, f32::NAN, f32::INFINITY] {
        let rcfg = SplitDragConfig::ratio(bad_scale);
        let mut rs = SplitDragState::Idle;
        dn(&mut rs, 0.0, 0.5, 0.2, 0.8, &rcfg);
        assert!(mv(&mut rs, 50.0, &rcfg).is_empty() && rs.is_pressed());
    }
}

#[test]
fn multi_click_ignore_and_stale_press_replacement() {
    assert!(is_primary_click(0) && is_primary_click(1) && !is_primary_click(2));
    let cfg = SplitDragConfig::points().ignore_multi_click(true);
    let mut s = SplitDragState::Idle;
    assert!(
        step(
            &mut s,
            SplitDragEvent::press_clicks(0.0, 240.0, 160.0, 480.0, 2),
            &cfg
        )
        .is_empty()
    );
    assert!(s.is_idle());

    step(
        &mut s,
        SplitDragEvent::press_clicks(0.0, 240.0, 160.0, 480.0, 1),
        &cfg,
    );
    step(
        &mut s,
        SplitDragEvent::press_clicks(50.0, 300.0, 160.0, 480.0, 2),
        &cfg,
    );
    assert_eq!(s.initial_value(), Some(240.0));

    step(
        &mut s,
        SplitDragEvent::press_clicks(50.0, 300.0, 160.0, 480.0, 1),
        &cfg,
    );
    assert_eq!(s.initial_value(), Some(300.0));

    assert_eq!(
        step(&mut s, SplitDragEvent::Reset { value: 240.0 }, &cfg).effect,
        Some(SplitDragEffect::Reset { value: 240.0 })
    );
    assert!(s.is_idle());
}

#[test]
fn reanchor_mid_drag_preserves_original_initial_value_for_cancel_rollback() {
    let dock_cfg = SplitDragConfig::points().reversed(true);
    let mut dock = SplitDragState::Idle;
    dn(&mut dock, 0.0, 44.0, 44.0, 500.0, &dock_cfg);
    re(&mut dock, 0.0, 180.0, 180.0, 500.0, &dock_cfg);
    assert!(dock.is_pressed());
    assert_eq!(
        (dock.initial_value(), dock.base_value(), dock.bounds()),
        (Some(44.0), Some(180.0), Some((180.0, 500.0)))
    );

    let moved = mv(&mut dock, -12.0, &dock_cfg);
    assert!(moved.became_dragging && moved.live() == Some(192.0));
    assert_eq!(can(&mut dock, &dock_cfg), cancel(44.0, true));

    let cfg = SplitDragConfig::points().bucket_step(Some(32.0));
    let mut s = SplitDragState::Idle;
    dn(&mut s, 100.0, 64.0, 40.0, 500.0, &cfg);
    assert_eq!(mv(&mut s, 110.0, &cfg).live(), Some(74.0));
    re(&mut s, 110.0, 200.0, 200.0, 420.0, &cfg);
    assert!(s.is_dragging() && s.initial_value() == Some(64.0) && s.base_value() == Some(200.0));

    let m2 = mv(&mut s, 110.0, &cfg);
    assert!(m2.live() == Some(200.0) && m2.bucket_or_bound_crossed);
    let m3 = mv(&mut s, 125.0, &cfg);
    assert!(m3.live() == Some(215.0) && !m3.bucket_or_bound_crossed);
    assert_eq!(can(&mut s, &cfg), cancel(64.0, true));
}

#[test]
fn bucket_crossings_4pt_and_32pt_plus_exact_bound_edges() {
    let cfg4 = SplitDragConfig::points()
        .bucket_step(Some(4.0))
        .epsilon(0.25);
    let mut s = SplitDragState::Idle;
    dn(&mut s, 0.0, 240.0, 200.0, 246.0, &cfg4);

    let jitter = mv(&mut s, -0.1, &cfg4);
    assert!(jitter.became_dragging && jitter.effect.is_none() && !jitter.bucket_or_bound_crossed);
    let m1 = mv(&mut s, 2.0, &cfg4);
    assert!(m1.live() == Some(242.0) && !m1.bucket_or_bound_crossed);
    let m2 = mv(&mut s, 3.9, &cfg4);
    assert!(m2.live() == Some(243.9) && !m2.bucket_or_bound_crossed);
    let m3 = mv(&mut s, 4.0, &cfg4);
    assert!(m3.live() == Some(244.0) && m3.bucket_or_bound_crossed);
    let hit_max = mv(&mut s, 20.0, &cfg4);
    assert!(hit_max.live() == Some(246.0) && hit_max.bucket_or_bound_crossed);
    assert!(mv(&mut s, 40.0, &cfg4).is_empty());

    let cfg32 = SplitDragConfig::points()
        .bucket_step(Some(32.0))
        .epsilon(0.25);
    let mut p = SplitDragState::Idle;
    dn(&mut p, 0.0, 240.0, 228.0, 400.0, &cfg32);
    let stay = mv(&mut p, -10.0, &cfg32);
    assert!(stay.live() == Some(230.0) && !stay.bucket_or_bound_crossed);
    let hit_min = mv(&mut p, -12.0, &cfg32);
    assert!(hit_min.live() == Some(228.0) && hit_min.bucket_or_bound_crossed);

    let mut snap = SplitDragState::Idle;
    dn(&mut snap, 0.0, 200.1, 200.0, 400.0, &cfg32);
    let edge = mv(&mut snap, -5.0, &cfg32);
    assert!(edge.live() == Some(200.0) && edge.bucket_or_bound_crossed);
    assert_eq!(rel(&mut snap, &cfg32), commit(200.0, true));
}

#[test]
fn bucketed_drag_returning_to_initial_reports_changed_on_commit_and_cancel() {
    let cfg = SplitDragConfig::points()
        .bucket_step(Some(32.0))
        .epsilon(0.25);
    let run = |finish: SplitDragEvent| {
        let mut s = SplitDragState::Idle;
        dn(&mut s, 0.0, 100.0, 0.0, 500.0, &cfg);
        let m1 = mv(&mut s, 30.0, &cfg);
        assert!(m1.live() == Some(130.0) && m1.bucket_or_bound_crossed);
        let m2 = mv(&mut s, 27.0, &cfg);
        assert!(m2.live() == Some(127.0) && m2.bucket_or_bound_crossed);
        let m3 = mv(&mut s, 0.0, &cfg);
        assert!(m3.live() == Some(100.0) && !m3.bucket_or_bound_crossed);
        step(&mut s, finish, &cfg).effect
    };
    assert_eq!(run(SplitDragEvent::Release), commit(100.0, true));
    assert_eq!(run(SplitDragEvent::Cancel), cancel(100.0, true));

    // Even if Release omits bucket_step on config, stored bucket_baseline catches stale commit.
    let mut s = SplitDragState::Idle;
    dn(&mut s, 0.0, 100.0, 0.0, 500.0, &cfg);
    mv(&mut s, 30.0, &cfg);
    mv(&mut s, 27.0, &cfg);
    mv(&mut s, 0.0, &cfg);
    assert_eq!(rel(&mut s, &SplitDragConfig::points()), commit(100.0, true));

    // Crossing directly back onto 100.0 resets baseline to 100.0 so changed is false.
    let mut exact = SplitDragState::Idle;
    dn(&mut exact, 0.0, 100.0, 0.0, 500.0, &cfg);
    assert!(mv(&mut exact, 30.0, &cfg).bucket_or_bound_crossed);
    assert!(mv(&mut exact, 0.0, &cfg).bucket_or_bound_crossed);
    assert_eq!(rel(&mut exact, &cfg), commit(100.0, false));
}

#[test]
fn reanchor_immediate_release_clamps_to_new_bounds_and_flags_changed() {
    let slop = SplitDragConfig::points().threshold(4.0);
    for (ev, exp) in [
        (SplitDragEvent::Release, commit(180.0, true)),
        (SplitDragEvent::Cancel, cancel(44.0, true)),
    ] {
        let mut s = SplitDragState::Idle;
        dn(&mut s, 0.0, 44.0, 44.0, 500.0, &slop);
        re(&mut s, 0.0, 180.0, 180.0, 500.0, &slop);
        assert_eq!(s.current_value(), Some(180.0));
        assert!(mv(&mut s, 2.0, &slop).is_empty());
        assert_eq!(step(&mut s, ev, &slop).effect, exp);
        assert!(s.is_idle());
    }

    let cfg = SplitDragConfig::points();
    for (ev, exp) in [
        (SplitDragEvent::Release, commit(280.0, true)),
        (SplitDragEvent::Cancel, cancel(200.0, true)),
    ] {
        let mut s = SplitDragState::Idle;
        dn(&mut s, 0.0, 200.0, 100.0, 500.0, &cfg);
        assert_eq!(mv(&mut s, 5.0, &cfg).live(), Some(205.0));
        re(&mut s, 5.0, 205.0, 280.0, 500.0, &cfg);
        assert_eq!(s.current_value(), Some(280.0));
        assert_eq!(step(&mut s, ev, &cfg).effect, exp);
    }

    // Pressed at 205 reanchored to 280..=500 with zero travel commits 280, cancels to 205.
    let mut p = SplitDragState::Idle;
    dn(&mut p, 0.0, 205.0, 100.0, 500.0, &cfg);
    re(&mut p, 0.0, 205.0, 280.0, 500.0, &cfg);
    assert_eq!(rel(&mut p, &cfg), commit(280.0, true));
    dn(&mut p, 0.0, 205.0, 100.0, 500.0, &cfg);
    re(&mut p, 0.0, 205.0, 280.0, 500.0, &cfg);
    assert_eq!(can(&mut p, &cfg), cancel(205.0, true));
}

#[test]
fn unbounded_max_infinity_supports_drag_and_keyboard_without_emitting_inf() {
    let cfg = SplitDragConfig::points();
    let mut s = SplitDragState::Idle;
    for (lo, hi) in [
        (f32::INFINITY, f32::INFINITY),
        (f32::NEG_INFINITY, f32::INFINITY),
        (160.0, f32::NEG_INFINITY),
        (f32::NAN, f32::INFINITY),
    ] {
        assert!(dn(&mut s, 0.0, 240.0, lo, hi, &cfg).is_empty() && s.is_idle());
    }

    dn(&mut s, 0.0, 240.0, 160.0, f32::INFINITY, &cfg);
    assert_eq!(s.bounds(), Some((160.0, f32::INFINITY)));
    assert_eq!(mv(&mut s, 2000.0, &cfg).live(), Some(2240.0));
    assert_eq!(mv(&mut s, -500.0, &cfg).live(), Some(160.0));
    assert_eq!(clamp_value(5000.0, 160.0, f32::INFINITY), Some(5000.0));
    assert_eq!(clamp_value(f32::INFINITY, 160.0, f32::INFINITY), None);
    assert_eq!(can(&mut s, &cfg), cancel(240.0, true));

    let kcfg = SplitKeyConfig::horizontal(DragDirection::Forward, 8.0, 32.0, 160.0, f32::INFINITY)
        .home(240.0)
        .end(f32::INFINITY);
    assert_eq!(
        step_key(240.0, &key(Key::Right, false), &kcfg),
        SplitKeyOutcome::Set {
            value: 248.0,
            changed: true
        }
    );
    assert_eq!(
        step_key(240.0, &key(Key::Right, true), &kcfg),
        SplitKeyOutcome::Set {
            value: 272.0,
            changed: true
        }
    );
    assert_eq!(
        step_key(160.0, &key(Key::Left, false), &kcfg),
        SplitKeyOutcome::Set {
            value: 160.0,
            changed: false
        }
    );
    assert_eq!(
        step_key(900.0, &key(Key::Home, false), &kcfg),
        SplitKeyOutcome::Set {
            value: 240.0,
            changed: true
        }
    );
    assert_eq!(
        step_key(900.0, &key(Key::End, false), &kcfg),
        SplitKeyOutcome::Set {
            value: 900.0,
            changed: false
        }
    );
    assert_eq!(
        step_key(100.0, &key(Key::End, false), &kcfg),
        SplitKeyOutcome::Set {
            value: 160.0,
            changed: true
        }
    );
    assert_eq!(
        step_key(f32::NAN, &key(Key::End, false), &kcfg),
        SplitKeyOutcome::Unhandled
    );
    let bounded = SplitKeyConfig::horizontal(DragDirection::Forward, 8.0, 32.0, 160.0, 480.0)
        .end(f32::INFINITY);
    assert_eq!(
        step_key(240.0, &key(Key::End, false), &bounded),
        SplitKeyOutcome::Set {
            value: 480.0,
            changed: true
        }
    );
    let huge = SplitKeyConfig::horizontal(
        DragDirection::Forward,
        f32::MAX,
        f32::MAX,
        0.0,
        f32::INFINITY,
    );
    assert_eq!(
        step_key(f32::MAX, &key(Key::Right, false), &huge),
        SplitKeyOutcome::Unhandled
    );
}

#[test]
fn deduplicated_live_and_commit_when_clamped_at_start_bound() {
    let cfg = SplitDragConfig::points();
    let mut s = SplitDragState::Idle;
    dn(&mut s, 0.0, 160.0, 160.0, 480.0, &cfg);
    let first = mv(&mut s, -20.0, &cfg);
    assert!(first.became_dragging && first.effect.is_none());
    assert!(mv(&mut s, -50.0, &cfg).is_empty());
    assert_eq!(rel(&mut s, &cfg), commit(160.0, false));
}

#[test]
fn ratio_helpers_and_unclamped_start_tracking() {
    let (lo, hi) = ratio_bounds(600.0, 120.0, 150.0);
    assert!((lo - 0.2).abs() < 1e-6 && (hi - 0.75).abs() < 1e-6);
    assert!((clamp_ratio(0.05, 600.0, 120.0, 150.0) - 0.2).abs() < 1e-6);
    assert!((clamp_ratio(0.95, 600.0, 120.0, 150.0) - 0.75).abs() < 1e-6);

    let (plo, phi) = ratio_bounds(200.0, 120.0, 180.0);
    assert!((plo - 0.4).abs() < 1e-6 && (phi - 0.4).abs() < 1e-6);
    let (blo, bhi) = ratio_bounds(200.0, f32::MAX, f32::MAX);
    assert!((blo - 0.5).abs() < 1e-6 && (bhi - 0.5).abs() < 1e-6);
    assert_eq!(ratio_bounds(0.0, 100.0, 100.0), (0.0, 1.0));
    assert_eq!(ratio_bounds(f32::NAN, 100.0, 100.0), (0.0, 1.0));
    assert_eq!(clamp_ratio(f32::NAN, 600.0, 0.0, 0.0), 0.5);

    let (rlo, rhi) = ratio_bounds(600.0, 160.0, 160.0);
    let cfg = SplitDragConfig::ratio(600.0);
    let mut s = SplitDragState::Idle;
    dn(&mut s, 0.0, 0.15, rlo, rhi, &cfg);
    assert!(
        mv(&mut s, 210.0, &cfg)
            .live()
            .is_some_and(|v| (v - 0.50).abs() < 1e-6)
    );
    assert_eq!(can(&mut s, &cfg), cancel(0.15, true));
}

#[test]
fn keyboard_stepping_home_default_vs_min_rtl_vertical_and_shift_only() {
    let ltr = SplitKeyConfig::horizontal(DragDirection::Forward, 8.0, 32.0, 180.0, 420.0)
        .home(240.0)
        .end(420.0);
    assert_eq!(
        step_key(240.0, &key(Key::Right, false), &ltr),
        SplitKeyOutcome::Set {
            value: 248.0,
            changed: true
        }
    );
    assert_eq!(
        step_key(240.0, &key(Key::Right, true), &ltr),
        SplitKeyOutcome::Set {
            value: 272.0,
            changed: true
        }
    );
    assert_eq!(
        step_key(180.0, &key(Key::Left, false), &ltr),
        SplitKeyOutcome::Set {
            value: 180.0,
            changed: false
        }
    );
    assert_eq!(
        step_key(320.0, &key(Key::Home, false), &ltr),
        SplitKeyOutcome::Set {
            value: 240.0,
            changed: true
        }
    );
    assert_eq!(
        step_key(240.0, &key(Key::End, false), &ltr),
        SplitKeyOutcome::Set {
            value: 420.0,
            changed: true
        }
    );
    assert_eq!(
        step_key(240.0, &key(Key::Home, true), &ltr),
        SplitKeyOutcome::Unhandled
    );
    assert_eq!(
        step_key(240.0, &key(Key::Up, false), &ltr),
        SplitKeyOutcome::Unhandled
    );

    let rtl = SplitKeyConfig::horizontal(DragDirection::Reversed, 8.0, 32.0, 180.0, 420.0)
        .home(240.0)
        .end(420.0);
    assert_eq!(
        step_key(240.0, &key(Key::Left, false), &rtl),
        SplitKeyOutcome::Set {
            value: 248.0,
            changed: true
        }
    );
    assert_eq!(
        step_key(240.0, &key(Key::Right, true), &rtl),
        SplitKeyOutcome::Set {
            value: 208.0,
            changed: true
        }
    );

    let vert = SplitKeyConfig::vertical(DragDirection::Forward, 0.05, 0.20, 0.20, 0.775)
        .home(0.20)
        .end(0.775);
    assert_eq!(
        step_key(0.50, &key(Key::Down, false), &vert),
        SplitKeyOutcome::Set {
            value: 0.55,
            changed: true
        }
    );
    assert_eq!(
        step_key(0.50, &key(Key::Up, true), &vert),
        SplitKeyOutcome::Set {
            value: 0.30,
            changed: true
        }
    );
    assert_eq!(
        step_key(0.50, &key(Key::Home, false), &vert),
        SplitKeyOutcome::Set {
            value: 0.20,
            changed: true
        }
    );
    assert_eq!(
        step_key(0.50, &key(Key::Left, false), &vert),
        SplitKeyOutcome::Unhandled
    );

    let sh = SplitKeyConfig::shift_only(
        SplitKeyAxis::Horizontal,
        DragDirection::Forward,
        16.0,
        80.0,
        400.0,
    )
    .epsilon(0.01);
    assert_eq!(
        step_key(240.0, &key(Key::Right, false), &sh),
        SplitKeyOutcome::Unhandled
    );
    assert_eq!(
        step_key(240.0, &key(Key::Home, false), &sh),
        SplitKeyOutcome::Unhandled
    );
    assert_eq!(
        step_key(240.0, &key(Key::End, false), &sh),
        SplitKeyOutcome::Unhandled
    );
    assert_eq!(
        step_key(240.0, &key(Key::Right, true), &sh),
        SplitKeyOutcome::Set {
            value: 256.0,
            changed: true
        }
    );

    for mods in [
        Mods {
            cmd: true,
            ..Mods::default()
        },
        Mods {
            ctrl: true,
            ..Mods::default()
        },
        Mods {
            alt: true,
            ..Mods::default()
        },
        Mods {
            logo: true,
            ..Mods::default()
        },
    ] {
        assert_eq!(
            step_key(
                240.0,
                &KeyEvent {
                    key: Key::Right,
                    mods
                },
                &ltr
            ),
            SplitKeyOutcome::Unhandled
        );
    }
}

#[test]
fn same_bits_distinguishes_signed_zero_and_reanchor_states() {
    let cfg = SplitDragConfig::points();
    let (mut a, mut b) = (SplitDragState::Idle, SplitDragState::Idle);
    assert!(a.same_bits(b));
    dn(&mut a, 0.0, 200.0, 100.0, 400.0, &cfg);
    dn(&mut b, -0.0, 200.0, 100.0, 400.0, &cfg);
    assert!(a == b && !a.same_bits(b));

    let mut c = a;
    re(&mut c, 0.0, 200.0, 100.0, 400.0, &cfg);
    assert!(!a.same_bits(c));
    mv(&mut a, 10.0, &cfg);
    assert!(!a.same_bits(c));
}

#[test]
fn snap_detents_hold_within_threshold_and_release_past_it() {
    fn assert_copy<T: Copy + Clone + core::fmt::Debug + PartialEq>(_: T) {}
    let cfg = SplitDragConfig::points()
        .snap(15.0)
        .detents([255.0, 340.0]);
    assert_copy(cfg);
    assert_eq!(cfg.snap_detents(), &[255.0, 340.0]);

    let mut s = SplitDragState::Idle;
    dn(&mut s, 0.0, 255.0, 180.0, 450.0, &cfg);

    // Within threshold (inclusive) stays snapped at 255 without emitting a value change.
    let e = mv(&mut s, 7.0, &cfg);
    assert!(e.became_dragging && e.live().is_none());
    assert_eq!(s.current_value(), Some(255.0));
    assert_eq!(mv(&mut s, 15.0, &cfg).live(), None);
    assert_eq!(s.current_value(), Some(255.0));

    // Moving past the threshold breaks free to the raw pointer-derived width.
    assert_eq!(mv(&mut s, 25.0, &cfg).live(), Some(280.0));

    // Moving back within threshold snaps back to 255 and holds until pulled past 15 again.
    assert_eq!(mv(&mut s, 7.0, &cfg).live(), Some(255.0));
    assert_eq!(mv(&mut s, 13.0, &cfg).live(), None);
    assert_eq!(mv(&mut s, -15.0, &cfg).live(), None);
    assert_eq!(mv(&mut s, -16.0, &cfg).live(), Some(239.0));

    // Secondary detent snaps cleanly and commits the snapped value on release.
    assert_eq!(mv(&mut s, 78.0, &cfg).live(), Some(340.0));
    assert_eq!(rel(&mut s, &cfg), commit(340.0, true));

    // Detent near max still allows pulling past the threshold to clamp at max.
    let near_max = SplitDragConfig::points().snap(15.0).detents(&[445.0][..]);
    dn(&mut s, 0.0, 445.0, 180.0, 450.0, &near_max);
    assert_eq!(mv(&mut s, 10.0, &near_max).live(), None);
    assert_eq!(mv(&mut s, 20.0, &near_max).live(), Some(450.0));
    assert_eq!(rel(&mut s, &near_max), commit(450.0, true));
}

#[test]
fn snap_detents_ratio_epsilon_ties_and_non_finite_guards() {
    // Ratio mode uses value-unit threshold and detents.
    let rcfg = SplitDragConfig::ratio(600.0).snap(0.05).detents([0.5]);
    let mut s = SplitDragState::Idle;
    dn(&mut s, 0.0, 0.3, 0.1, 0.9, &rcfg);
    assert_eq!(mv(&mut s, 108.0, &rcfg).live(), Some(0.5)); // 0.3 + 0.18 = 0.48 -> 0.5
    assert_eq!(rel(&mut s, &rcfg), commit(0.5, true));

    // Exact detent landing emits even when within a coarse epsilon.
    let ecfg = SplitDragConfig::points()
        .epsilon(2.0)
        .snap(5.0)
        .detents([200.0]);
    dn(&mut s, 0.0, 201.0, 100.0, 400.0, &ecfg);
    assert_eq!(mv(&mut s, -0.5, &ecfg).live(), Some(200.0));

    // Nearest wins; ties keep the earlier detent; out-of-range and non-finite entries are ignored.
    assert_eq!(snap_value(210.0, &[200.0, 220.0], 15.0, 100.0, 400.0), 200.0);
    assert_eq!(snap_value(211.0, &[200.0, 220.0], 15.0, 100.0, 400.0), 220.0);
    assert_eq!(snap_value(395.0, &[405.0, f32::NAN, f32::INFINITY], 15.0, 100.0, 400.0), 395.0);
    assert_eq!(snap_value(205.0, &[200.0], 0.0, 100.0, 400.0), 205.0);
    assert_eq!(snap_value(205.0, &[200.0], -5.0, 100.0, 400.0), 205.0);
    assert_eq!(snap_value(205.0, &[200.0], f32::NAN, 100.0, 400.0), 205.0);
    assert_eq!(snap_value(205.0, &[200.0], f32::INFINITY, 100.0, 400.0), 205.0);
    assert!(snap_value(f32::NAN, &[200.0], 15.0, 100.0, 400.0).is_nan());

    // Non-finite detents are dropped, extra entries past MAX_DETENTS are truncated, and empty clears.
    let many = [1.0, f32::NAN, 2.0, 3.0, 4.0, f32::INFINITY, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0];
    let capped = SplitDragConfig::points().snap(f32::NAN).detents(many);
    assert_eq!(capped.snap_threshold, 0.0);
    assert_eq!(capped.snap_detents(), &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0]);
    assert!(capped.detents([]).snap_detents().is_empty());
}
