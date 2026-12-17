use super::{AudioPosition, FrameIndex, FrameRate, RationalTime, frames_to_duration};
use std::time::Duration;

#[test]
fn frame_rate_presets_and_reduction() {
    assert_eq!(FrameRate::NTSC_23_976.num(), 24_000);
    assert_eq!(FrameRate::NTSC_23_976.den(), 1_001);
    assert_eq!(FrameRate::NTSC_29_97.num(), 30_000);
    assert_eq!(FrameRate::NTSC_29_97.den(), 1_001);
    assert_eq!(FrameRate::NTSC_59_94.num(), 60_000);
    assert_eq!(FrameRate::NTSC_59_94.den(), 1_001);
    assert_eq!(FrameRate::FPS_24, FrameRate::from_integer(24).unwrap());
    assert_eq!(FrameRate::FPS_30, FrameRate::from_integer(30).unwrap());
    assert_eq!(FrameRate::FPS_60, FrameRate::from_integer(60).unwrap());

    assert_eq!(FrameRate::new(0, 1), None);
    assert_eq!(FrameRate::new(24, 0), None);
    assert_eq!(FrameRate::from_integer(0), None);

    assert_eq!(FrameRate::new(48, 2), Some(FrameRate::FPS_24));
    assert_eq!(FrameRate::new(48_000, 2_002), Some(FrameRate::NTSC_23_976));
    assert_eq!(FrameRate::new(60_000, 2_002), Some(FrameRate::NTSC_29_97));

    assert!(FrameRate::NTSC_23_976 < FrameRate::FPS_24);
    assert!(FrameRate::FPS_24 < FrameRate::FPS_25);
    assert!(FrameRate::NTSC_29_97 < FrameRate::FPS_30);
    assert!(FrameRate::FPS_30 < FrameRate::NTSC_59_94);
    assert!(FrameRate::NTSC_59_94 < FrameRate::FPS_60);

    assert_eq!(FrameRate::NTSC_23_976.to_string(), "24000/1001 fps");
    assert_eq!(FrameRate::FPS_60.to_string(), "60 fps");
}

#[test]
fn rational_time_reduction_ordering_and_overflow_safety() {
    assert_eq!(RationalTime::new(5, 0), None);
    assert_eq!(RationalTime::new(0, 999), Some(RationalTime::ZERO));
    assert_eq!(RationalTime::new(-6, 4), RationalTime::new(-3, 2));

    // Extreme i128::MIN edge cases must reduce cleanly without panic.
    let neg_one = RationalTime::new(i128::MIN, 1u128 << 127).unwrap();
    assert_eq!(neg_one, RationalTime::from_secs(-1));
    let min_int = RationalTime::new(i128::MIN, 1).unwrap();
    assert!(min_int.is_negative());
    assert_eq!(min_int.checked_neg(), None);

    // Wide 256-bit cross-multiplication ordering with values that would overflow i128.
    let big_a = RationalTime::new((1i128 << 100) + 1, 1u128 << 100).unwrap();
    let big_b = RationalTime::new((1i128 << 100) + 2, 1u128 << 100).unwrap();
    assert!(big_a < big_b);
    assert!(big_b.checked_neg().unwrap() < big_a.checked_neg().unwrap());

    // Exact arithmetic.
    let one_third = RationalTime::new(1, 3).unwrap();
    let one_sixth = RationalTime::new(1, 6).unwrap();
    assert_eq!(one_third.checked_add(one_sixth), RationalTime::new(1, 2));
    assert_eq!(one_third.checked_sub(one_sixth), RationalTime::new(1, 6));
    assert_eq!(one_sixth.abs_diff(one_third), RationalTime::new(1, 6));

    // Extreme frame conversion clamps rather than overflowing.
    let max_time = RationalTime::new(i128::MAX, 1).unwrap();
    assert_eq!(
        FrameRate::FPS_60.frame_at_time(max_time),
        FrameIndex(i64::MAX)
    );
    assert_eq!(
        FrameRate::FPS_60.frame_at_time(min_int),
        FrameIndex(i64::MIN)
    );
    assert_eq!(
        FrameRate::FPS_60.frame_at_duration(Duration::MAX),
        FrameIndex(i64::MAX)
    );
    assert_eq!(
        FrameRate::FPS_60.frame_at_audio_samples(u64::MAX, 1),
        Some(FrameIndex(i64::MAX))
    );
    assert_eq!(FrameRate::FPS_60.frame_at_audio_samples(100, 0), None);
}

#[test]
fn rational_frame_boundaries_exact_for_ntsc_and_integer_rates() {
    let rates = [
        FrameRate::NTSC_23_976,
        FrameRate::NTSC_29_97,
        FrameRate::NTSC_59_94,
        FrameRate::FPS_24,
        FrameRate::FPS_30,
        FrameRate::FPS_60,
    ];

    for rate in rates {
        for idx in [-5_i64, -1, 0, 1, 2, 23, 24, 29, 30, 1_000, 14_385, 17_982] {
            let frame = FrameIndex(idx);
            let exact = rate.frame_time(frame);
            assert_eq!(rate.frame_at_time(exact), frame);

            // Stepping back by 1 nanosecond before the exact boundary selects `frame - 1`.
            let just_before = exact.checked_sub(RationalTime::from_nanos(1)).unwrap();
            assert_eq!(rate.frame_at_time(just_before), frame.prev());

            // Non-negative ceiling Duration also recovers the exact integer frame.
            if idx >= 0 {
                let ceil_dur = exact.to_duration_ceil().unwrap();
                assert_eq!(rate.frame_at_duration(ceil_dur), frame);
            } else {
                assert_eq!(exact.to_duration_floor(), None);
            }
        }
    }
}

#[test]
fn audio_position_accessors_and_rational_conversion() {
    let pos = AudioPosition::new_raw(
        28_800_000,
        28_800_480,
        48_000,
        480,
        Duration::from_millis(10),
    );
    assert_eq!(pos.heard_frames(), 28_800_000);
    assert_eq!(pos.accepted_frames(), 28_800_480);
    assert_eq!(pos.queued_frames(), 480);
    assert_eq!(pos.latency(), Duration::from_millis(10));
    assert_eq!(pos.duration(), Duration::from_secs(600));
    assert_eq!(
        RationalTime::from_audio_position(pos),
        RationalTime::from_secs(600)
    );
    assert_eq!(frames_to_duration(0, 48_000), Duration::ZERO);
    assert_eq!(frames_to_duration(100, 0), Duration::ZERO);
    assert_eq!(frames_to_duration(480, 48_000), Duration::from_millis(10));

    let zero_rate = AudioPosition::new_raw(100, 100, 0, 0, Duration::ZERO);
    assert_eq!(
        RationalTime::from_audio_position(zero_rate),
        RationalTime::ZERO
    );
}
