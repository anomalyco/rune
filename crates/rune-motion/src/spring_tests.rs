//! Unit tests for word-chunked `Fx::write`, `SpringTrack`, and `Decay` sampling helpers.

use std::hash::Hasher;

use crate::{Anim, AnimExt, Curve, Decay, Easing, Fx, Spring, SpringTrack};

fn fx_bytes(bytes: &[u8]) -> u64 {
    let mut h = Fx::default();
    h.write(bytes);
    h.finish()
}

#[test]
fn fx_write_chunks_and_tails_distinguish_lengths_and_positions() {
    // 0..=24 zero-filled slices must all hash distinctly (length framing breaks the Fx(0) fixed point).
    let mut hashes = std::collections::HashSet::new();
    for len in 0..=24 {
        let buf = vec![0u8; len];
        assert!(
            hashes.insert(fx_bytes(&buf)),
            "zero-filled slice of len {len} collided with an earlier length"
        );
    }
    // Tail-padded and aligned words sharing identical prefixes must never collide.
    let short = [0x41u8];
    let padded_80 = [0x41u8, 0x80, 0, 0, 0, 0, 0, 0];
    let padded_00 = [0x41u8, 0, 0, 0, 0, 0, 0, 0];
    assert_ne!(fx_bytes(&short), fx_bytes(&padded_80));
    assert_ne!(fx_bytes(&short), fx_bytes(&padded_00));
    assert_ne!(fx_bytes(&padded_80), fx_bytes(&padded_00));

    // Single-bit flips in full 8-byte chunks and in every tail byte must change the hash.
    let base: Vec<u8> = (0..23u8).collect();
    let base_hash = fx_bytes(&base);
    for i in 0..base.len() {
        let mut flipped = base.clone();
        flipped[i] ^= 1;
        assert_ne!(fx_bytes(&flipped), base_hash, "bit flip at byte {i} did not change Fx hash");
    }
}

#[test]
fn spring_track_matches_spring_sample_and_preserves_retarget_velocity() {
    let sp = Spring::new(0.4, 0.2);
    let mut track = SpringTrack::at_rest(0.0);
    assert_eq!(track.sample(0.0), (0.0, 0.0, false));

    track.retarget(1.0, 100.0, Some(sp), 0.05);
    assert!(track.is_moving(1.0));
    let expected_dur = f64::from(sp.settling_duration_from(0.0, 0.0, 100.0, 0.05));
    assert!(track.is_moving(1.0 + expected_dur - 1e-6));
    assert!(!track.is_moving(1.0 + expected_dur));

    let (x_mid, v_mid, moving) = track.sample(1.1);
    assert!(moving);
    let (ref_x, ref_v) = sp.sample(0.0, 0.0, 100.0, 0.1);
    assert!((x_mid - ref_x).abs() < 1e-4);
    assert!((v_mid - ref_v).abs() < 1e-3);

    // Mid-flight retarget keeps exact (x_mid, v_mid) at t = 1.1.
    track.retarget(1.1, 20.0, Some(sp), 0.05);
    let (x_after, v_after, moving_after) = track.sample(1.1);
    assert!(moving_after);
    assert!((x_after - x_mid).abs() < 1e-4);
    assert!((v_after - v_mid).abs() < 1e-3);

    // Collapses to rest once past settle time.
    let (x_done, v_done, m_done) = track.sample_and_settle(10.0);
    assert_eq!((x_done, v_done, m_done), (20.0, 0.0, false));
    assert!(!track.is_moving(1.2));
}

#[test]
fn decay_helpers_match_analytic_exponential_coast() {
    let d = Decay::IOS_NORMAL;
    let dur = d.settling_duration(1000.0, 1.0, 120.0);
    assert!(dur > 3.0 && dur < 4.0);
    assert_eq!(d.settling_duration(0.5, 1.0, 120.0), 0.0);
    assert_eq!(d.settling_duration(f64::NAN, 1.0, 120.0), 0.0);

    let (pos0, vel0) = d.sample_from(10.0, 500.0, 0.0);
    assert!((pos0 - 10.0).abs() < 1e-9);
    assert!((vel0 - 500.0).abs() < 1e-9);

    let (pos1, vel1) = d.sample_from(10.0, 500.0, 0.5);
    let k = d.sanitized_rate();
    let expected_pos = 10.0 + (500.0 / k) * (1.0 - (-k * 0.5).exp());
    let expected_vel = 500.0 * (-k * 0.5).exp();
    assert!((pos1 - expected_pos).abs() < 1e-9);
    assert!((vel1 - expected_vel).abs() < 1e-9);
}

#[test]
fn curve_and_anim_is_instant_covers_none_instant_and_zero_duration() {
    assert!(Curve::Instant.is_instant());
    assert!(Curve::Spring(Spring::NONE).is_instant());
    assert!(Curve::tween(0.0, Easing::EASE_OUT).is_instant());
    assert!(Curve::tween(-0.1, Easing::EASE_OUT).is_instant());
    assert!(Curve::tween(f32::NAN, Easing::EASE_OUT).is_instant());
    assert!(!Curve::Spring(Spring::new(0.2, 0.0)).is_instant());
    assert!(!Curve::tween(0.2, Easing::EASE_OUT).is_instant());

    assert!(Anim::INSTANT.is_instant());
    assert!(Anim::from(Spring::NONE).is_instant());
    assert!(!Anim::INSTANT.delay(0.1).is_instant());
    assert!(Anim::INSTANT.delay(f32::NAN).is_instant());
    assert!(!Anim::from(Spring::new(0.2, 0.0)).is_instant());
}
