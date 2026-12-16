use super::*;

#[test]
fn a_nested_resize_keeps_the_visible_part_of_a_lifted_fold_on_its_path() {
    const FOLD: Spring = Spring::new(0.18, 0.0);
    let mut opening = GrowTrack::settled(40.0);
    opening.set_kind(false, false, Some((FoldGlide { spring: FOLD, feather: None }, f32::INFINITY)));
    opening.retarget(1040.0);
    opening.ride_up_within(1200.0, 320.0, 200.0);
    let mut closing = GrowTrack::settled(640.0);
    closing.set_kind(false, false, Some((FoldGlide { spring: FOLD, feather: None }, f32::INFINITY)));
    closing.retarget(120.0);
    closing.hide_above(100.0);

    for mut original in [opening, closing] {
        let mut shifted = original;
        for tick in 0..120 {
            if tick == 14 {
                shifted.shift_nested_height(32.0);
            } else if tick == 34 {
                shifted.shift_nested_height(-32.0);
            }
            let delta = if (14..34).contains(&tick) { 32.0 } else { 0.0 };
            assert!((shifted.h - delta - original.h).abs() < 0.001, "height at {tick}");
            assert!((shifted.lift() - original.lift()).abs() < 0.001, "lift at {tick}");
            for t in [&mut original, &mut shifted] {
                t.step(GROWTH, &edge::FEATHER, false);
                t.step(GROWTH, &edge::FEATHER, false);
            }
        }
    }
}

#[test]
fn a_shrinking_child_moves_the_held_folds_clip_limit_with_the_spring() {
    let mut fold = GrowTrack::settled(240.0);
    fold.set_kind(false, false, Some((FoldGlide { spring: GROWTH, feather: None }, 200.0)));
    fold.shift_nested_height(-80.0);
    fold.retarget(30.0);
    // Exactly 40 points were below the clip, so only those can be cut on close.
    assert_eq!(fold.h + 80.0, 200.0);
}
