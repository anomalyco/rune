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

#[test]
fn idle_ignores_stray_events_except_press_and_reset() {
    let cfg = SplitDragConfig::points();
    let mut s = SplitDragState::default();
    assert!(s.is_idle() && !s.is_active() && !s.is_pressed() && !s.is_dragging());
    assert_eq!(s.initial_value(), None);
    assert_eq!(s.base_value(), None);
    assert_eq!(s.current_value(), None);
    assert_eq!(s.bounds(), None);

    assert_eq!(
        step(&mut s, SplitDragEvent::Moved { position: 42.0 }, &cfg),
        SplitDragEffects::EMPTY
    );
    assert_eq!(
        step(
            &mut s,
            SplitDragEvent::Reanchor {
                origin: 0.0,
                base_value: 200.0,
                min: 100.0,
                max: 400.0,
            },
            &cfg,
        ),
        SplitDragEffects::EMPTY
    );
    assert_eq!(
        step(&mut s, SplitDragEvent::Release, &cfg),
        SplitDragEffects::EMPTY
    );
    assert_eq!(
        step(&mut s, SplitDragEvent::Cancel, &cfg),
        SplitDragEffects::EMPTY
    );
    assert!(s.is_idle());

    let reset = step(&mut s, SplitDragEvent::Reset { value: 240.0 }, &cfg);
    assert_eq!(reset.effect, Some(SplitDragEffect::Reset { value: 240.0 }));
    assert!(!reset.became_dragging && !reset.bucket_or_bound_crossed);
    assert!(s.is_idle());
}

#[test]
fn lifecycle_idle_pressed_dragging_release_and_cancel() {
    let cfg = SplitDragConfig::points();
    let mut s = SplitDragState::Idle;

    let down = step(
        &mut s,
        SplitDragEvent::press(100.0, 240.0, 160.0, 480.0),
        &cfg,
    );
    assert!(down.is_empty());
    assert!(s.is_pressed() && s.is_active() && !s.is_dragging());
    assert_eq!(s.initial_value(), Some(240.0));
    assert_eq!(s.current_value(), Some(240.0));
    assert_eq!(s.bounds(), Some((160.0, 480.0)));

    // Zero travel keeps Pressed when threshold == 0.0.
    let zero = step(&mut s, SplitDragEvent::Moved { position: 100.0 }, &cfg);
    assert!(zero.is_empty());
    assert!(s.is_pressed());

    // Any nonzero travel promotes Pressed -> Dragging and marks became_dragging once.
    let first = step(&mut s, SplitDragEvent::Moved { position: 120.0 }, &cfg);
    assert!(first.became_dragging);
    assert_eq!(first.live(), Some(260.0));
    assert!(!first.bucket_or_bound_crossed);
    assert!(s.is_dragging() && s.is_active());
    assert_eq!(s.current_value(), Some(260.0));

    let second = step(&mut s, SplitDragEvent::Moved { position: 160.0 }, &cfg);
    assert!(!second.became_dragging);
    assert_eq!(second.live(), Some(300.0));

    let rel = step(&mut s, SplitDragEvent::Release, &cfg);
    assert_eq!(
        rel.effect,
        Some(SplitDragEffect::Commit {
            value: 300.0,
            changed: true,
        })
    );
    assert!(s.is_idle());

    // Cancel rolls back to initial_value.
    step(
        &mut s,
        SplitDragEvent::press(100.0, 300.0, 160.0, 480.0),
        &cfg,
    );
    step(&mut s, SplitDragEvent::Moved { position: 150.0 }, &cfg);
    let cancel = step(&mut s, SplitDragEvent::Cancel, &cfg);
    assert_eq!(
        cancel.effect,
        Some(SplitDragEffect::Cancel {
            restore: 300.0,
            changed: true,
        })
    );
    assert!(s.is_idle());
}

#[test]
fn plain_click_release_and_cancel_report_unchanged() {
    let cfg = SplitDragConfig::points().threshold(4.0);
    let mut s = SplitDragState::Idle;

    step(
        &mut s,
        SplitDragEvent::press(50.0, 240.0, 160.0, 480.0),
        &cfg,
    );
    assert!(step(&mut s, SplitDragEvent::Moved { position: 53.0 }, &cfg).is_empty());
    assert!(s.is_pressed());
    let rel = step(&mut s, SplitDragEvent::Release, &cfg);
    assert_eq!(
        rel.effect,
        Some(SplitDragEffect::Commit {
            value: 240.0,
            changed: false,
        })
    );
    assert!(s.is_idle());

    step(
        &mut s,
        SplitDragEvent::press(50.0, 240.0, 160.0, 480.0),
        &cfg,
    );
    let cancel = step(&mut s, SplitDragEvent::Cancel, &cfg);
    assert_eq!(
        cancel.effect,
        Some(SplitDragEffect::Cancel {
            restore: 240.0,
            changed: false,
        })
    );
    assert!(s.is_idle());
}

#[test]
fn threshold_hysteresis_zero_vs_four_points() {
    // threshold = 0.0: any tiny nonzero travel enters Dragging.
    let zero_cfg = SplitDragConfig::points().threshold(0.0).epsilon(0.0);
    let mut z = SplitDragState::Idle;
    step(
        &mut z,
        SplitDragEvent::press(10.0, 200.0, 100.0, 400.0),
        &zero_cfg,
    );
    assert!(step(&mut z, SplitDragEvent::Moved { position: 10.0 }, &zero_cfg).is_empty());
    let zm = step(&mut z, SplitDragEvent::Moved { position: 10.25 }, &zero_cfg);
    assert!(zm.became_dragging);
    assert_eq!(zm.live(), Some(200.25));

    // threshold = 4.0: stays Pressed strictly below 4 pt in either direction, promotes at 4.0,
    // and never demotes back to Pressed when the pointer returns inside the dead zone.
    let slop_cfg = SplitDragConfig::points().threshold(4.0);
    let mut s = SplitDragState::Idle;
    step(
        &mut s,
        SplitDragEvent::press(100.0, 240.0, 100.0, 400.0),
        &slop_cfg,
    );
    for p in [100.0, 101.5, 103.99, 98.0, 96.01] {
        let out = step(&mut s, SplitDragEvent::Moved { position: p }, &slop_cfg);
        assert!(
            out.is_empty(),
            "position {p} must stay inside 4 pt threshold"
        );
        assert!(s.is_pressed());
    }
    let crossed = step(&mut s, SplitDragEvent::Moved { position: 96.0 }, &slop_cfg);
    assert!(crossed.became_dragging);
    assert_eq!(crossed.live(), Some(236.0));
    assert!(s.is_dragging());

    // Moving back inside the original +-4 pt window remains Dragging and updates smoothly.
    let back = step(&mut s, SplitDragEvent::Moved { position: 99.0 }, &slop_cfg);
    assert!(!back.became_dragging);
    assert_eq!(back.live(), Some(239.0));
    assert!(s.is_dragging());

    let origin = step(&mut s, SplitDragEvent::Moved { position: 100.0 }, &slop_cfg);
    assert_eq!(origin.live(), Some(240.0));
    let rel = step(&mut s, SplitDragEvent::Release, &slop_cfg);
    assert_eq!(
        rel.effect,
        Some(SplitDragEffect::Commit {
            value: 240.0,
            changed: false,
        })
    );
}

#[test]
fn forward_and_reversed_direction_and_xor_helper() {
    assert_eq!(DragDirection::from_reversed(false), DragDirection::Forward);
    assert_eq!(DragDirection::from_reversed(true), DragDirection::Reversed);
    assert_eq!(DragDirection::Forward.apply(12.0), 12.0);
    assert_eq!(DragDirection::Reversed.apply(12.0), -12.0);
    assert_eq!(DragDirection::Forward.apply(f32::NAN), 0.0);
    assert_eq!(DragDirection::Reversed.apply(f32::INFINITY), 0.0);

    // Trailing side XOR RTL matches visual widening direction.
    for (trailing, rtl, dx, expected) in [
        (false, false, 25.0, 265.0),
        (false, true, -25.0, 265.0),
        (true, false, -25.0, 265.0),
        (true, true, 25.0, 265.0),
    ] {
        let cfg = SplitDragConfig::points().reversed(trailing ^ rtl);
        let mut s = SplitDragState::Idle;
        s.step(SplitDragEvent::press(0.0, 240.0, 160.0, 480.0), &cfg);
        let m = s.step(SplitDragEvent::Moved { position: dx }, &cfg);
        assert_eq!(m.live(), Some(expected));
    }
}

#[test]
fn clamping_inverted_bounds_and_non_finite_rejection() {
    let cfg = SplitDragConfig::points();
    let mut s = SplitDragState::Idle;

    // Non-finite Press inputs are ignored.
    for ev in [
        SplitDragEvent::press(f32::NAN, 240.0, 100.0, 400.0),
        SplitDragEvent::press(0.0, f32::INFINITY, 100.0, 400.0),
        SplitDragEvent::press(0.0, 240.0, f32::NEG_INFINITY, 400.0),
        SplitDragEvent::press(0.0, 240.0, 100.0, f32::NAN),
    ] {
        assert!(step(&mut s, ev, &cfg).is_empty());
        assert!(s.is_idle());
    }

    // Defensive handling when min > max: collapses to (min, min) without panicking.
    step(
        &mut s,
        SplitDragEvent::press(0.0, 250.0, 300.0, 200.0),
        &cfg,
    );
    assert_eq!(s.bounds(), Some((300.0, 300.0)));
    let m = step(&mut s, SplitDragEvent::Moved { position: 10.0 }, &cfg);
    assert_eq!(m.live(), Some(300.0));
    assert_eq!(clamp_value(150.0, 300.0, 200.0), Some(300.0));
    assert_eq!(clamp_value(f32::NAN, 100.0, 200.0), None);

    // Non-finite Moved, Reanchor, Reset, and overflow deltas leave active state intact.
    let snap = s;
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert!(step(&mut s, SplitDragEvent::Moved { position: bad }, &cfg).is_empty());
        assert!(s.same_bits(snap));
        assert!(step(&mut s, SplitDragEvent::Reset { value: bad }, &cfg).is_empty());
        assert!(s.same_bits(snap));
        assert!(
            step(
                &mut s,
                SplitDragEvent::Reanchor {
                    origin: bad,
                    base_value: 200.0,
                    min: 100.0,
                    max: 400.0,
                },
                &cfg,
            )
            .is_empty()
        );
        assert!(s.same_bits(snap));
    }

    // Overflowing raw travel (f32::MAX - (-f32::MAX) = inf) is ignored safely.
    let mut ov = SplitDragState::Idle;
    step(
        &mut ov,
        SplitDragEvent::press(-f32::MAX, 240.0, 100.0, 400.0),
        &cfg,
    );
    assert!(step(&mut ov, SplitDragEvent::Moved { position: f32::MAX }, &cfg).is_empty());
    assert!(ov.is_pressed());

    // Non-positive or non-finite scale ignores Moved without emitting NaN.
    for bad_scale in [0.0, -200.0, f32::NAN, f32::INFINITY] {
        let rcfg = SplitDragConfig::ratio(bad_scale);
        let mut rs = SplitDragState::Idle;
        step(&mut rs, SplitDragEvent::press(0.0, 0.5, 0.2, 0.8), &rcfg);
        assert!(step(&mut rs, SplitDragEvent::Moved { position: 50.0 }, &rcfg).is_empty());
        assert!(rs.is_pressed());
    }
}

#[test]
fn multi_click_ignore_and_stale_press_replacement() {
    assert!(is_primary_click(0));
    assert!(is_primary_click(1));
    assert!(!is_primary_click(2));

    let ignore_cfg = SplitDragConfig::points().ignore_multi_click(true);
    let mut s = SplitDragState::Idle;
    assert!(
        step(
            &mut s,
            SplitDragEvent::press_clicks(0.0, 240.0, 160.0, 480.0, 2),
            &ignore_cfg
        )
        .is_empty()
    );
    assert!(s.is_idle());

    // Primary click starts press; subsequent double click while active does not clobber it.
    step(
        &mut s,
        SplitDragEvent::press_clicks(0.0, 240.0, 160.0, 480.0, 1),
        &ignore_cfg,
    );
    assert!(s.is_pressed());
    step(
        &mut s,
        SplitDragEvent::press_clicks(50.0, 300.0, 160.0, 480.0, 2),
        &ignore_cfg,
    );
    assert_eq!(s.initial_value(), Some(240.0));

    // A new primary press replaces an un-released stale drag.
    step(
        &mut s,
        SplitDragEvent::press_clicks(50.0, 300.0, 160.0, 480.0, 1),
        &ignore_cfg,
    );
    assert_eq!(s.initial_value(), Some(300.0));

    // Reset clears an active drag back to Idle.
    let reset = step(&mut s, SplitDragEvent::Reset { value: 240.0 }, &ignore_cfg);
    assert_eq!(reset.effect, Some(SplitDragEffect::Reset { value: 240.0 }));
    assert!(s.is_idle());
}

#[test]
fn reanchor_mid_drag_preserves_original_initial_value_for_cancel_rollback() {
    // 1. Reanchor while still Pressed (e.g., promoting a compact dock on first move).
    let dock_cfg = SplitDragConfig::points().reversed(true);
    let mut dock = SplitDragState::Idle;
    step(
        &mut dock,
        SplitDragEvent::press(0.0, 44.0, 44.0, 500.0),
        &dock_cfg,
    );
    step(
        &mut dock,
        SplitDragEvent::Reanchor {
            origin: 0.0,
            base_value: 180.0,
            min: 180.0,
            max: 500.0,
        },
        &dock_cfg,
    );
    assert!(dock.is_pressed());
    assert_eq!(dock.initial_value(), Some(44.0));
    assert_eq!(dock.base_value(), Some(180.0));
    assert_eq!(dock.bounds(), Some((180.0, 500.0)));

    let moved = step(
        &mut dock,
        SplitDragEvent::Moved { position: -12.0 },
        &dock_cfg,
    );
    assert!(moved.became_dragging);
    assert_eq!(moved.live(), Some(192.0));

    let cancel = step(&mut dock, SplitDragEvent::Cancel, &dock_cfg);
    assert_eq!(
        cancel.effect,
        Some(SplitDragEffect::Cancel {
            restore: 44.0,
            changed: true,
        })
    );
    assert!(dock.is_idle());

    // 2. Reanchor while already Dragging with a fresh pointer origin and tighter bounds.
    let cfg = SplitDragConfig::points().bucket_step(Some(32.0));
    let mut s = SplitDragState::Idle;
    step(
        &mut s,
        SplitDragEvent::press(100.0, 64.0, 40.0, 500.0),
        &cfg,
    );
    let m1 = step(&mut s, SplitDragEvent::Moved { position: 110.0 }, &cfg);
    assert_eq!(m1.live(), Some(74.0));
    step(
        &mut s,
        SplitDragEvent::Reanchor {
            origin: 110.0,
            base_value: 200.0,
            min: 200.0,
            max: 420.0,
        },
        &cfg,
    );
    assert!(s.is_dragging());
    assert_eq!(s.initial_value(), Some(64.0));
    assert_eq!(s.base_value(), Some(200.0));

    // At new origin (0 travel from 110), snaps to 200.0 and flags bound/bucket crossing.
    let m2 = step(&mut s, SplitDragEvent::Moved { position: 110.0 }, &cfg);
    assert_eq!(m2.live(), Some(200.0));
    assert!(m2.bucket_or_bound_crossed);

    let m3 = step(&mut s, SplitDragEvent::Moved { position: 125.0 }, &cfg);
    assert_eq!(m3.live(), Some(215.0));
    assert!(!m3.bucket_or_bound_crossed);

    let cancel = step(&mut s, SplitDragEvent::Cancel, &cfg);
    assert_eq!(
        cancel.effect,
        Some(SplitDragEffect::Cancel {
            restore: 64.0,
            changed: true,
        })
    );
}

#[test]
fn bucket_crossings_4pt_and_32pt_plus_exact_bound_edges() {
    // 4 pt bucket (native panel sidebar pattern) with 0.25 pt jitter floor.
    let cfg4 = SplitDragConfig::points()
        .bucket_step(Some(4.0))
        .epsilon(0.25);
    let mut s = SplitDragState::Idle;
    step(
        &mut s,
        SplitDragEvent::press(0.0, 240.0, 200.0, 246.0),
        &cfg4,
    );

    // Sub-0.25 pt jitter across the 240.0 bucket edge does NOT fire a spurious crossing.
    let jitter = step(&mut s, SplitDragEvent::Moved { position: -0.1 }, &cfg4);
    assert!(jitter.became_dragging);
    assert_eq!(jitter.effect, None);
    assert!(!jitter.bucket_or_bound_crossed);

    // Inside [240, 244): live updates fire, bucket does not.
    let m1 = step(&mut s, SplitDragEvent::Moved { position: 2.0 }, &cfg4);
    assert_eq!(m1.live(), Some(242.0));
    assert!(!m1.bucket_or_bound_crossed);

    let m2 = step(&mut s, SplitDragEvent::Moved { position: 3.9 }, &cfg4);
    assert_eq!(m2.live(), Some(243.9));
    assert!(!m2.bucket_or_bound_crossed);

    // Crossing onto 244.0 (only 0.1 pt above 243.9, yet 4.0 pt above baseline 240.0) fires!
    let m3 = step(&mut s, SplitDragEvent::Moved { position: 4.0 }, &cfg4);
    assert_eq!(m3.live(), Some(244.0));
    assert!(m3.bucket_or_bound_crossed);

    // Hitting exact max = 246.0 (same 4 pt bucket 61 as 244.0!) still fires bucket_or_bound_crossed.
    let hit_max = step(&mut s, SplitDragEvent::Moved { position: 20.0 }, &cfg4);
    assert_eq!(hit_max.live(), Some(246.0));
    assert!(hit_max.bucket_or_bound_crossed);

    // Dragging further past max is completely deduplicated.
    let past_max = step(&mut s, SplitDragEvent::Moved { position: 40.0 }, &cfg4);
    assert!(past_max.is_empty());

    // 32 pt bucket (plugin split pane pattern): exact min edge in same bucket still fires.
    let cfg32 = SplitDragConfig::points()
        .bucket_step(Some(32.0))
        .epsilon(0.25);
    let mut p = SplitDragState::Idle;
    step(
        &mut p,
        SplitDragEvent::press(0.0, 240.0, 228.0, 400.0),
        &cfg32,
    );
    let stay = step(&mut p, SplitDragEvent::Moved { position: -10.0 }, &cfg32);
    assert_eq!(stay.live(), Some(230.0));
    assert!(
        !stay.bucket_or_bound_crossed,
        "240 and 230 share 32 pt bucket 7"
    );

    let hit_min = step(&mut p, SplitDragEvent::Moved { position: -12.0 }, &cfg32);
    assert_eq!(hit_min.live(), Some(228.0));
    assert!(
        hit_min.bucket_or_bound_crossed,
        "exact min edge inside bucket 7 must fire"
    );

    // Tiny final snap onto min (0.1 pt < 0.25 epsilon) still emits UpdateLive(min) and bound cross.
    let mut snap = SplitDragState::Idle;
    step(
        &mut snap,
        SplitDragEvent::press(0.0, 200.1, 200.0, 400.0),
        &cfg32,
    );
    let edge = step(&mut snap, SplitDragEvent::Moved { position: -5.0 }, &cfg32);
    assert_eq!(edge.live(), Some(200.0));
    assert!(edge.bucket_or_bound_crossed);
    let rel = step(&mut snap, SplitDragEvent::Release, &cfg32);
    assert_eq!(
        rel.effect,
        Some(SplitDragEffect::Commit {
            value: 200.0,
            changed: true,
        })
    );
}

#[test]
fn deduplicated_live_and_commit_when_clamped_at_start_bound() {
    let cfg = SplitDragConfig::points();
    let mut s = SplitDragState::Idle;
    step(
        &mut s,
        SplitDragEvent::press(0.0, 160.0, 160.0, 480.0),
        &cfg,
    );

    // Dragging below min from min enters Dragging once, emits zero UpdateLive, and commits unchanged.
    let first = step(&mut s, SplitDragEvent::Moved { position: -20.0 }, &cfg);
    assert!(first.became_dragging);
    assert_eq!(first.effect, None);
    let second = step(&mut s, SplitDragEvent::Moved { position: -50.0 }, &cfg);
    assert!(second.is_empty());

    let rel = step(&mut s, SplitDragEvent::Release, &cfg);
    assert_eq!(
        rel.effect,
        Some(SplitDragEffect::Commit {
            value: 160.0,
            changed: false,
        })
    );
}

#[test]
fn ratio_helpers_and_unclamped_start_tracking() {
    let (lo, hi) = ratio_bounds(600.0, 120.0, 150.0);
    assert!((lo - 0.2).abs() < 1e-6);
    assert!((hi - 0.75).abs() < 1e-6);
    assert!((clamp_ratio(0.05, 600.0, 120.0, 150.0) - 0.2).abs() < 1e-6);
    assert!((clamp_ratio(0.95, 600.0, 120.0, 150.0) - 0.75).abs() < 1e-6);

    // Sum >= available collapses proportionally without panic (including f32::MAX overflow guard).
    let (p_lo, p_hi) = ratio_bounds(200.0, 120.0, 180.0);
    assert!((p_lo - 0.4).abs() < 1e-6 && (p_hi - 0.4).abs() < 1e-6);
    let (big_lo, big_hi) = ratio_bounds(200.0, f32::MAX, f32::MAX);
    assert!((big_lo - 0.5).abs() < 1e-6 && (big_hi - 0.5).abs() < 1e-6);
    assert_eq!(ratio_bounds(0.0, 100.0, 100.0), (0.0, 1.0));
    assert_eq!(ratio_bounds(f32::NAN, 100.0, 100.0), (0.0, 1.0));
    assert_eq!(clamp_ratio(f32::NAN, 600.0, 0.0, 0.0), 0.5);

    // Starting below min (MinApplies::Changes) tracks exact pointer delta and restores exact 0.15.
    let (r_lo, r_hi) = ratio_bounds(600.0, 160.0, 160.0);
    let cfg = SplitDragConfig::ratio(600.0);
    let mut s = SplitDragState::Idle;
    step(&mut s, SplitDragEvent::press(0.0, 0.15, r_lo, r_hi), &cfg);
    let m = step(&mut s, SplitDragEvent::Moved { position: 210.0 }, &cfg);
    assert!(
        m.live().is_some_and(|v| (v - 0.50).abs() < 1e-6),
        "got {:?}",
        m.live()
    );
    let cancel = step(&mut s, SplitDragEvent::Cancel, &cfg);
    assert_eq!(
        cancel.effect,
        Some(SplitDragEffect::Cancel {
            restore: 0.15,
            changed: true,
        })
    );
}

#[test]
fn keyboard_stepping_home_default_vs_min_rtl_vertical_and_shift_only() {
    // SplitView contract: Home = default (240), End = max (420), RTL flips horizontal arrows.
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

    // RTL sidebar (Reversed): Left widens, Right narrows.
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

    // SplitPane vertical contract: Home = min (0.2), End = max (0.775).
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

    // Plugin split pane contract: Shift+Arrow only, no plain arrows or Home/End.
    let shift_only = SplitKeyConfig::shift_only(
        SplitKeyAxis::Horizontal,
        DragDirection::Forward,
        16.0,
        80.0,
        400.0,
    )
    .epsilon(0.01);
    assert_eq!(
        step_key(240.0, &key(Key::Right, false), &shift_only),
        SplitKeyOutcome::Unhandled
    );
    assert_eq!(
        step_key(240.0, &key(Key::Home, false), &shift_only),
        SplitKeyOutcome::Unhandled
    );
    assert_eq!(
        step_key(240.0, &key(Key::End, false), &shift_only),
        SplitKeyOutcome::Unhandled
    );
    assert_eq!(
        step_key(240.0, &key(Key::Right, true), &shift_only),
        SplitKeyOutcome::Set {
            value: 256.0,
            changed: true
        }
    );

    // App modifiers pass through unhandled.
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
        let ev = KeyEvent {
            key: Key::Right,
            mods,
        };
        assert_eq!(step_key(240.0, &ev, &ltr), SplitKeyOutcome::Unhandled);
    }
}

#[test]
fn same_bits_distinguishes_signed_zero_and_phases() {
    let cfg = SplitDragConfig::points();
    let mut a = SplitDragState::Idle;
    let mut b = SplitDragState::Idle;
    assert!(a.same_bits(b));
    step(
        &mut a,
        SplitDragEvent::press(0.0, 200.0, 100.0, 400.0),
        &cfg,
    );
    step(
        &mut b,
        SplitDragEvent::press(-0.0, 200.0, 100.0, 400.0),
        &cfg,
    );
    assert_eq!(a, b);
    assert!(!a.same_bits(b));
    step(&mut a, SplitDragEvent::Moved { position: 10.0 }, &cfg);
    assert!(!a.same_bits(b));
}
