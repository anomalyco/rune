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
