//! Public-API tests verifying root `rune::*` re-exports for `rune_motion` keyframe, velocity
//! tracking, and rubber-band overscroll primitives.

use rune::{
    Easing, Keyframe, Keyframes, Spring, Vec2, VelocityTracker, rubber_band, rubber_band_clamp,
    rubber_band_with,
};

#[test]
fn keyframes_and_keyframe_reexports() {
    let track = Keyframes::<f32>::new()
        .linear(0.5, 0.1)
        .eased(1.0, 0.2, Easing::EASE_OUT)
        .spring(0.0, Spring::SMOOTH);

    assert!(!track.is_empty());
    assert_eq!(track.frames().len(), 3);
    assert!((track.duration() - (0.1 + 0.2 + Spring::SMOOTH.duration)).abs() < 1e-6);

    match track.frames()[0] {
        Keyframe::Linear { value, duration, easing } => {
            assert_eq!(value, 0.5);
            assert_eq!(duration, 0.1);
            assert_eq!(easing, Easing::Linear);
        }
        other => panic!("expected first frame to be Keyframe::Linear, got {other:?}"),
    }
}

#[test]
fn velocity_tracker_reexport() {
    let mut tracker = VelocityTracker::<Vec2>::new();
    for step in 0..4 {
        let t = step as f64 * 0.02;
        tracker.add(t, Vec2::new(100.0 * t as f32, -50.0 * t as f32));
    }

    let velocity = tracker.velocity();
    assert!((velocity.x - 100.0).abs() < 1e-2, "expected vx ~ 100.0, got {}", velocity.x);
    assert!((velocity.y + 50.0).abs() < 1e-2, "expected vy ~ -50.0, got {}", velocity.y);

    // A 50 ms gap exceeds the 40 ms stop threshold and resets tracked velocity to zero.
    tracker.add(0.11, Vec2::new(6.0, -3.0));
    assert_eq!(tracker.velocity(), Vec2::ZERO);

    // A subsequent in-window sample restores velocity, and reset() clears it back to zero.
    tracker.add(0.13, Vec2::new(8.0, -4.0));
    assert!((tracker.velocity().x - 100.0).abs() < 1e-2);
    tracker.reset();
    assert_eq!(tracker.velocity(), Vec2::ZERO);
}

#[test]
fn rubber_band_reexports() {
    let damped = rubber_band(40.0, 200.0);
    assert!(damped > 0.0 && damped < 40.0);
    assert_eq!(rubber_band(-40.0, 200.0), -damped);
    assert_eq!(rubber_band(40.0, 0.0), 0.0);
    assert_eq!(rubber_band(40.0, -10.0), 0.0);
    assert_eq!(rubber_band_with(40.0, 200.0, 0.55), damped);

    // In-range values pass through unchanged.
    assert_eq!(rubber_band_clamp(50.0, 0.0, 100.0, 200.0), 50.0);

    // Out-of-range values are sublinearly damped on both ends.
    let below = rubber_band_clamp(-40.0, 0.0, 100.0, 200.0);
    assert!(below < 0.0 && below > -40.0);
    assert_eq!(below, -damped);

    let above = rubber_band_clamp(140.0, 0.0, 100.0, 200.0);
    assert!(above > 100.0 && above < 140.0);
    assert_eq!(above, 100.0 + damped);
}
