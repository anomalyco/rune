//! `Binding::rest_within` builder semantics, order independence, and threshold sanitization.
use super::*;

#[test]
fn defaults_leave_rest_within_unset() {
    let live = Live::new([0.0f32, 0.0]);
    let s = Spring::new(0.3, 0.0);
    let b = Bound::new(live.smooth(s), Property::Offset);
    assert_eq!(b.enter.unwrap().rest_within, None);
    assert_eq!(b.leave, None);

    let b2 = Bound::new(live.smooth(s).rest(Spring::SNAPPY), Property::Offset);
    assert_eq!(b2.enter.unwrap().rest_within, None);
    assert_eq!(b2.leave.unwrap().rest_within, None);

    let unsmoothed = Bound::new(&live, Property::Offset);
    assert_eq!(unsmoothed.enter, None);
    assert_eq!(unsmoothed.leave, None);
}

#[test]
fn rest_within_applies_to_enter_and_leave_in_either_order() {
    let live = Live::new(0.0f32);
    let enter = Spring::new(0.3, 0.0);
    let leave = Spring::new(0.2, 0.0);

    let single = Bound::new(live.smooth(enter).rest_within(0.25), Property::Opacity);
    assert_eq!(single.enter.unwrap().rest_within, Some(0.25));
    assert_eq!(single.leave, None);

    let after_rest = Bound::new(live.smooth(enter).rest(leave).rest_within(0.25), Property::Opacity);
    assert_eq!(after_rest.enter.unwrap().rest_within, Some(0.25));
    assert_eq!(after_rest.leave.unwrap().rest_within, Some(0.25));

    let before_rest = Bound::new(live.smooth(enter).rest_within(0.25).rest(leave), Property::Opacity);
    assert_eq!(before_rest.enter.unwrap().rest_within, Some(0.25));
    assert_eq!(before_rest.leave.unwrap().rest_within, Some(0.25));
}

#[test]
fn explicit_per_direction_thresholds_are_preserved() {
    let live = Live::new(0.0f32);
    let enter = Spring::new(0.3, 0.0);
    let leave = Spring::new(0.2, 0.0);

    let override_leave = Bound::new(
        live.smooth(enter).rest_within(0.25).rest_with(leave.rest_within(0.05)),
        Property::Opacity,
    );
    assert_eq!(override_leave.enter.unwrap().rest_within, Some(0.25));
    assert_eq!(override_leave.leave.unwrap().rest_within, Some(0.05));

    let enter_only = Bound::new(live.smooth_with(enter.rest_within(0.25)).rest(leave), Property::Opacity);
    assert_eq!(enter_only.enter.unwrap().rest_within, Some(0.25));
    assert_eq!(enter_only.leave.unwrap().rest_within, None);

    let last_wins = Bound::new(
        live.smooth(enter).rest_with(leave.rest_within(0.05)).rest_within(0.5),
        Property::Opacity,
    );
    assert_eq!(last_wins.enter.unwrap().rest_within, Some(0.5));
    assert_eq!(last_wins.leave.unwrap().rest_within, Some(0.5));
}

#[test]
fn invalid_thresholds_clear_to_default() {
    let live = Live::new(0.0f32);
    let s = Spring::new(0.3, 0.0);
    for bad in [0.0, -0.0, -0.25, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let b = Bound::new(live.smooth(s).rest(s).rest_within(0.25).rest_within(bad), Property::Opacity);
        assert_eq!(b.enter.unwrap().rest_within, None, "enter must clear for {bad:?}");
        assert_eq!(b.leave.unwrap().rest_within, None, "leave must clear for {bad:?}");
    }
}

#[test]
fn unsmoothed_and_tween_bindings_ignore_rest_within() {
    let live = Live::new(1.0f32);
    let b = Bound::new(Binding::from(&live).rest_within(0.25), Property::Opacity);
    assert_eq!(b.enter, None);
    assert_eq!(b.leave, None);

    let tween = Tween::linear(0.0f32, 1.0, std::time::Duration::from_millis(200));
    let bt = Bound::new(Binding::from(&tween).rest_within(0.25), Property::Opacity);
    assert_eq!(bt.enter, None);
    assert_eq!(bt.leave, None);
}