use super::*;

#[test]
fn spring_none_unfeathered_snaps_in_one_step() {
    let mut t = GrowTrack::settled(0.0);
    t.retarget(240.0);
    t.step_by(SUBSTEP, Spring::NONE, &edge::NO_MASK, false, false);
    assert_eq!((t.h, t.exact_h(), t.v, t.mask), (240.0, 240.0, 0.0, 0.0));
    assert!(!t.moving());

    t.retarget(0.0);
    t.step_by(SUBSTEP, Spring::NONE, &edge::NO_MASK, true, false);
    assert_eq!((t.h, t.exact_h(), t.v, t.mask), (0.0, 0.0, 0.0, 0.0));
    assert!(!t.moving());

    // Mid-flight switch from feathered growth (including scaled edge.duration and whole rows) lands immediately.
    let mut mid = GrowTrack {
        whole: true,
        ..GrowTrack::settled(20.0)
    };
    mid.duration = 0.25;
    mid.mask = 12.0;
    mid.retarget(180.0);
    let scaled_no_mask = StreamEdge {
        duration: 2.0,
        ..edge::NO_MASK
    };
    mid.step_by(1e-7, Spring::NONE, &scaled_no_mask, false, false);
    assert_eq!(
        (mid.h, mid.exact_h(), mid.v, mid.mask),
        (180.0, 180.0, 0.0, 0.0)
    );
    assert!(!mid.moving());

    // Already at rest with a residual feather snaps mask to 0 so moving() clears immediately.
    let mut rest = GrowTrack::settled(100.0);
    rest.mask = 12.0;
    assert!(rest.moving());
    rest.step_by(SUBSTEP, Spring::NONE, &edge::NO_MASK, false, false);
    assert_eq!((rest.h, rest.v, rest.mask), (100.0, 0.0, 0.0));
    assert!(!rest.moving());

    // Already at rest with a real spring or feathered edge keeps decaying the residual feather.
    let mut rest_keep = GrowTrack::settled(100.0);
    rest_keep.mask = 12.0;
    rest_keep.step_by(SUBSTEP, GROWTH, &edge::NO_MASK, false, false);
    assert!(rest_keep.mask > 0.0 && rest_keep.moving());
}

#[test]
fn spring_none_preserves_streaming_feathered_fold_and_real_springs() {
    // Non-NONE spring with NO_MASK stays velocity-capped.
    let mut capped = GrowTrack::settled(0.0);
    capped.retarget(240.0);
    capped.step_by(SUBSTEP, GROWTH, &edge::NO_MASK, false, false);
    assert!(
        capped.h < 5.0 && capped.moving(),
        "expected capped ramp, got h={}",
        capped.h
    );

    // Spring::NONE with a feathered edge still ramps instead of snapping.
    let mut feathered = GrowTrack::settled(0.0);
    feathered.retarget(240.0);
    feathered.step_by(SUBSTEP, Spring::NONE, &edge::FEATHER, false, false);
    assert!(
        feathered.h < 5.0 && feathered.moving(),
        "expected feathered ramp, got h={}",
        feathered.h
    );

    // Streaming rows (both paced via set_kind and raw streaming flag) still animate.
    let mut paced = GrowTrack::settled(0.0);
    paced.set_kind(true, false, None);
    paced.retarget(240.0);
    paced.step_by(SUBSTEP, Spring::NONE, &edge::NO_MASK, false, false);
    assert!(
        paced.h < 240.0 && paced.moving(),
        "expected paced stream, got h={}",
        paced.h
    );

    let mut raw_stream = GrowTrack {
        streaming: true,
        ..GrowTrack::settled(0.0)
    };
    raw_stream.retarget(240.0);
    raw_stream.step_by(SUBSTEP, Spring::NONE, &edge::NO_MASK, false, false);
    assert!(
        raw_stream.h < 5.0 && raw_stream.moving(),
        "expected streaming ramp, got h={}",
        raw_stream.h
    );

    // A fold's own spring still glides even when the stack passes Spring::NONE.
    let mut fold = GrowTrack::settled(40.0);
    fold.set_kind(
        false,
        false,
        Some((
            FoldGlide {
                spring: Spring::new(0.18, 0.0),
                feather: None,
            },
            f32::INFINITY,
        )),
    );
    fold.retarget(240.0);
    fold.step_by(SUBSTEP, Spring::NONE, &edge::NO_MASK, false, false);
    assert!(
        fold.h > 40.0 && fold.h < 240.0 && fold.moving(),
        "expected fold glide, got h={}",
        fold.h
    );
}

fn assert_track_bits_eq(a: &GrowTrack, b: &GrowTrack, label: &str) {
    assert_eq!(a.h.to_bits(), b.h.to_bits(), "{label}: h");
    assert_eq!(a.v.to_bits(), b.v.to_bits(), "{label}: v");
    assert_eq!(a.target.to_bits(), b.target.to_bits(), "{label}: target");
    assert_eq!(a.age.to_bits(), b.age.to_bits(), "{label}: age");
    assert_eq!(a.mask.to_bits(), b.mask.to_bits(), "{label}: mask");
    assert_eq!(a.a.to_bits(), b.a.to_bits(), "{label}: a");
    assert_eq!(a.rate.to_bits(), b.rate.to_bits(), "{label}: rate");
    assert_eq!(a.raw_rate.to_bits(), b.raw_rate.to_bits(), "{label}: raw_rate");
    assert_eq!(a.rest_age.to_bits(), b.rest_age.to_bits(), "{label}: rest_age");
    assert_eq!(a.h_exact.to_bits(), b.h_exact.to_bits(), "{label}: h_exact");
    assert_eq!(a.restore.to_bits(), b.restore.to_bits(), "{label}: restore");
    assert_eq!(a.rested_at.map(f64::to_bits), b.rested_at.map(f64::to_bits), "{label}: rested_at");
    assert_eq!(a.give.map(f32::to_bits), b.give.map(f32::to_bits), "{label}: give");
    assert_eq!(a.lift_cap.map(f32::to_bits), b.lift_cap.map(f32::to_bits), "{label}: lift_cap");
    assert_eq!((a.pace, a.stage, a.lift, a.motion), (b.pace, b.stage, b.lift, b.motion), "{label}: enums");
    assert_eq!((a.streaming, a.whole, a.linear_edge, a.was_moving), (b.streaming, b.whole, b.linear_edge, b.was_moving), "{label}: flags");
}

#[test]
fn is_fully_idle_and_exp_guard_preserve_bit_exact_step_by() {
    for h in [0.0_f32, 1e-5, 32.0] {
        let mut t = GrowTrack::settled(h);
        assert!(t.is_fully_idle(), "settled({h}) must be fully idle");
        let before = t;
        t.step_by(SUBSTEP, GROWTH, &edge::FEATHER, false, false);
        assert_track_bits_eq(&t, &before, "settled noop");
    }

    // Matching -0.0 h/target/h_exact stays idle; mixed +0.0/-0.0 or -0.0 zero fields must normalize.
    let mut neg_zero_h = GrowTrack::settled(0.0);
    (neg_zero_h.h, neg_zero_h.target, neg_zero_h.h_exact) = (-0.0, -0.0, -0.0);
    assert!(neg_zero_h.is_fully_idle());
    let mut mixed_zero = GrowTrack::settled(0.0);
    mixed_zero.target = -0.0;
    assert!(!mixed_zero.is_fully_idle());
    mixed_zero.step_by(SUBSTEP, GROWTH, &edge::FEATHER, false, false);
    assert_eq!(mixed_zero.h.to_bits(), (-0.0_f32).to_bits());

    for (label, mutate) in [
        ("v=-0", (|t: &mut GrowTrack| t.v = -0.0) as fn(&mut GrowTrack)),
        ("a=-0", |t| t.a = -0.0),
        ("mask=-0", |t| t.mask = -0.0),
        ("raw_rate=-0", |t| t.raw_rate = -0.0),
        ("rate=-0", |t| t.rate = -0.0),
        ("rest_age=-0", |t| t.rest_age = -0.0),
        ("age<0", |t| t.age = -0.1),
        ("age=nan", |t| t.age = f32::NAN),
        ("target=nan", |t| t.target = f32::NAN),
        ("h=nan", |t| t.h = f32::NAN),
        ("h_exact=sub-ulp", |t| t.h_exact = 32.0 + 1e-12),
        ("tiny_target_diff", |t| t.target = 32.0 + 1e-5),
        ("tiny_h_growing", |t| { t.set_exact_h(1e-5); t.target = 32.0; }),
        ("rested_at", |t| t.rested_at = Some(1.0)),
        ("paced", |t| t.begin_pace()),
        ("staged", |t| t.stage = Stage::StopAt(32.0)),
        ("lift", |t| t.lift = Lift::Easing { a: 1.0, b: 0.0 }),
        ("lift_cap", |t| t.lift_cap = Some(2.0)),
    ] {
        let mut t = GrowTrack::settled(32.0);
        mutate(&mut t);
        assert!(!t.is_fully_idle(), "{label}: must not report idle");
    }

    // A shut fold retains its lift at rest, whereas an unshut fold clears it.
    let mut shut_fold = GrowTrack::settled(32.0);
    shut_fold.motion = Motion::Fold { spring: GROWTH, feather: None, limit: f32::INFINITY, shut: true };
    shut_fold.lift = Lift::Riding { pinned: 60.0 };
    assert!(shut_fold.is_fully_idle());
    let before_shut = shut_fold;
    shut_fold.step_by(SUBSTEP, GROWTH, &edge::FEATHER, false, false);
    assert_track_bits_eq(&shut_fold, &before_shut, "shut fold idle");

    // Non-paced rate decay (streaming=true keeps finish_at_rest from calling reset_pace) matches
    // the exact two-exp formula, preserves -0.0 normalization, propagates NaN, and returns to idle.
    let mut dec = GrowTrack { streaming: true, raw_rate: 120.0, rate: 45.0, ..GrowTrack::settled(32.0) };
    assert!(!dec.is_fully_idle());
    let mut exp_raw = 120.0_f32;
    let mut exp_rate = 45.0_f32;
    for _ in 0..8 {
        dec.step_by(SUBSTEP, GROWTH, &edge::FEATHER, false, false);
        exp_raw *= (-SUBSTEP / pace::TAU_RATE).exp();
        exp_rate += (exp_raw - exp_rate) * (1.0 - (-SUBSTEP / pace::TAU_SMOOTH).exp());
        assert_eq!(dec.raw_rate.to_bits(), exp_raw.to_bits());
        assert_eq!(dec.rate.to_bits(), exp_rate.to_bits());
    }
    for _ in 0..16 {
        dec.step_by(100.0, GROWTH, &edge::FEATHER, false, false);
    }
    assert_eq!((dec.raw_rate.to_bits(), dec.rate.to_bits()), (0, 0));
    assert!(dec.is_fully_idle(), "decayed rates must return to idle");

    let mut nz_rate = GrowTrack { streaming: true, raw_rate: -0.0, rate: -0.0, ..GrowTrack::settled(32.0) };
    nz_rate.step_by(SUBSTEP, GROWTH, &edge::FEATHER, false, false);
    assert_eq!(nz_rate.raw_rate.to_bits(), (-0.0_f32).to_bits());
    assert_eq!(nz_rate.rate.to_bits(), 0.0_f32.to_bits());

    let mut nan_rate = GrowTrack { streaming: true, raw_rate: f32::NAN, ..GrowTrack::settled(32.0) };
    nan_rate.step_by(SUBSTEP, GROWTH, &edge::FEATHER, false, false);
    assert!(nan_rate.raw_rate.is_nan() && nan_rate.rate.is_nan());

    // Negative edge.shrink must not be skipped by the idle fast return.
    let mut neg_shrink_t = GrowTrack::settled(32.0);
    let neg_edge = StreamEdge { shrink: -10.0, ..edge::FEATHER };
    neg_shrink_t.step_by(SUBSTEP, GROWTH, &neg_edge, false, false);
    assert_eq!(neg_shrink_t.mask.to_bits(), (10.0 * SUBSTEP).to_bits());

    // Retargeting after settling clears idle until the track lands again.
    let mut rt = GrowTrack::settled(32.0);
    rt.retarget(64.0);
    assert!(!rt.is_fully_idle());
    for _ in 0..480 {
        rt.step_by(SUBSTEP, GROWTH, &edge::FEATHER, false, false);
        if !rt.moving() {
            break;
        }
    }
    assert!(rt.is_fully_idle());
    assert_eq!(rt.h, 64.0);
}
