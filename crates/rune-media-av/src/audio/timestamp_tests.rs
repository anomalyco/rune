use super::*;
use crate::audio::render::RenderState;
use crate::audio::{AudioInputConfig, AudioInputInfo, AudioInputStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn base_instant() -> Instant {
    // Shift forward so `checked_sub` of a few seconds never underflows on a freshly booted host.
    rune_core::time::now() + Duration::from_secs(60)
}

#[test]
fn anchor_ticks_handles_timebases_monotonicity_and_invalid_inputs() {
    let now = base_instant();
    // Apple Silicon 24 MHz clock: 125 / 3 ns per tick -> 24_000 ticks == 1 ms.
    let tb = (125, 3);
    let now_ticks = 24_000_000u64;

    let earlier = anchor_ticks_to_instant(now_ticks - 24_000, now_ticks, now, tb).unwrap();
    let equal = anchor_ticks_to_instant(now_ticks, now_ticks, now, tb).unwrap();
    let later = anchor_ticks_to_instant(now_ticks + 48_000, now_ticks, now, tb).unwrap();

    assert_eq!(now.duration_since(earlier), Duration::from_millis(1));
    assert_eq!(equal, now);
    assert_eq!(later.duration_since(now), Duration::from_millis(2));
    assert!(earlier < equal && equal < later);

    // Intel 1:1 ns timebase.
    let intel = anchor_ticks_to_instant(1_500, 1_000, now, (1, 1)).unwrap();
    assert_eq!(intel.duration_since(now), Duration::from_nanos(500));

    // Invalid inputs and duration overflow/underflow return `None`.
    assert_eq!(anchor_ticks_to_instant(0, now_ticks, now, tb), None);
    assert_eq!(anchor_ticks_to_instant(now_ticks, now_ticks, now, (0, 1)), None);
    assert_eq!(anchor_ticks_to_instant(now_ticks, now_ticks, now, (1, 0)), None);
    assert_eq!(anchor_ticks_to_instant(1, u64::MAX, now, (u32::MAX, 1)), None);
    assert_eq!(anchor_ticks_to_instant(u64::MAX, 1, now, (u32::MAX, 1)), None);
}

#[test]
fn coreaudio_hardware_latency_combines_device_and_stream_frames() {
    assert_eq!(coreaudio_hardware_latency(0, 0, 48_000), None);
    assert_eq!(coreaudio_hardware_latency(64, 32, 0), None);
    assert_eq!(coreaudio_hardware_latency(24, 24, 48_000), Some(Duration::from_millis(1)));
}

#[test]
fn coreaudio_capture_time_checks_flags_and_subtracts_hardware_latency() {
    let now = base_instant();
    let tb = (125, 3);
    let now_ticks = 24_000_000u64;
    let host_time = now_ticks - 240_000; // 10 ms before `now`
    let lat = Duration::from_millis(3);

    // Missing HostTimeValid or zero host_time -> None.
    assert_eq!(coreaudio_capture_time(0, host_time, now_ticks, now, tb, Some(lat)), None);
    assert_eq!(
        coreaudio_capture_time(
            K_AUDIO_TIME_STAMP_SAMPLE_TIME_VALID,
            host_time,
            now_ticks,
            now,
            tb,
            Some(lat),
        ),
        None
    );
    assert_eq!(
        coreaudio_capture_time(
            K_AUDIO_TIME_STAMP_HOST_TIME_VALID,
            0,
            now_ticks,
            now,
            tb,
            Some(lat),
        ),
        None
    );

    // Valid flag without latency returns raw buffer time.
    let raw = coreaudio_capture_time(
        K_AUDIO_TIME_STAMP_HOST_TIME_VALID,
        host_time,
        now_ticks,
        now,
        tb,
        None,
    )
    .unwrap();
    assert_eq!(now.duration_since(raw), Duration::from_millis(10));

    // Valid flag with latency subtracts latency and can be backed out cleanly.
    let compensated = coreaudio_capture_time(
        K_AUDIO_TIME_STAMP_SAMPLE_TIME_VALID | K_AUDIO_TIME_STAMP_HOST_TIME_VALID,
        host_time,
        now_ticks,
        now,
        tb,
        Some(lat),
    )
    .unwrap();
    assert_eq!(now.duration_since(compensated), Duration::from_millis(13));
    assert_eq!(compensated.checked_add(lat), Some(raw));
}

#[test]
fn coreaudio_sample_time_discontinuity_tracks_gaps_and_invalid_values() {
    let valid = K_AUDIO_TIME_STAMP_SAMPLE_TIME_VALID;
    let (d0, exp) = coreaudio_sample_time_discontinuity(valid, 100.0, 256, f64::NAN);
    assert!(!d0);
    assert_eq!(exp, 356.0);

    // Contiguous with tiny sub-frame jitter.
    let (d1, exp) = coreaudio_sample_time_discontinuity(valid, 356.25, 256, exp);
    assert!(!d1);
    assert_eq!(exp, 612.25);

    // Missing flag and non-finite sample time do not trigger false positives.
    let (d2, exp) = coreaudio_sample_time_discontinuity(0, 9_999.0, 256, exp);
    assert!(!d2);
    assert_eq!(exp, 868.25);
    let (d3, exp) = coreaudio_sample_time_discontinuity(valid, f64::NAN, 256, exp);
    assert!(!d3);
    assert_eq!(exp, 1_124.25);

    // Dropped 128 frames -> discontinuity.
    let (d4, exp) = coreaudio_sample_time_discontinuity(valid, 1_252.25, 256, exp);
    assert!(d4);
    assert_eq!(exp, 1_508.25);
}

#[test]
fn coreaudio_presentation_time_projects_ahead_and_aligns_with_capture() {
    let now = base_instant();
    let tb = (1, 1);
    let now_ticks = 10_000_000_000u64;
    let both = K_AUDIO_TIME_STAMP_SAMPLE_TIME_VALID | K_AUDIO_TIME_STAMP_HOST_TIME_VALID;
    let out_lat = Duration::from_millis(4);

    // Reject missing flags, zero sample rate, and invalid sample times.
    for bad_flags in [0, K_AUDIO_TIME_STAMP_SAMPLE_TIME_VALID, K_AUDIO_TIME_STAMP_HOST_TIME_VALID] {
        assert_eq!(
            coreaudio_presentation_time(
                bad_flags, 0.0, now_ticks, 480, 48_000, now_ticks, now, tb, None
            ),
            None
        );
    }
    assert_eq!(
        coreaudio_presentation_time(both, 0.0, now_ticks, 480, 0, now_ticks, now, tb, None),
        None
    );
    assert_eq!(
        coreaudio_presentation_time(both, -1.0, now_ticks, 480, 48_000, now_ticks, now, tb, None),
        None
    );
    assert_eq!(
        coreaudio_presentation_time(
            both,
            f64::INFINITY,
            now_ticks,
            480,
            48_000,
            now_ticks,
            now,
            tb,
            None
        ),
        None
    );

    // 480 frames ahead at 48 kHz = 10 ms, plus 4 ms output hardware latency = 14 ms.
    let pres = coreaudio_presentation_time(
        both,
        1_000.0,
        now_ticks,
        1_480,
        48_000,
        now_ticks,
        now,
        tb,
        Some(out_lat),
    )
    .unwrap();
    assert_eq!(pres.duration_since(now), Duration::from_millis(14));

    // A mic buffer stamped 16 ms after `now` with 2 ms input latency was heard at `now + 14 ms`,
    // matching the backing frame's presentation time exactly.
    let cap = coreaudio_capture_time(
        K_AUDIO_TIME_STAMP_HOST_TIME_VALID,
        now_ticks + 16_000_000,
        now_ticks,
        now,
        tb,
        Some(Duration::from_millis(2)),
    )
    .unwrap();
    assert_eq!(cap, pres);

    // Queue sample time past `written_frames` clamps ahead duration to zero.
    let clamped = coreaudio_presentation_time(
        both,
        2_000.0,
        now_ticks,
        1_480,
        48_000,
        now_ticks,
        now,
        tb,
        Some(out_lat),
    )
    .unwrap();
    assert_eq!(clamped.duration_since(now), out_lat);
}

#[test]
fn wasapi_qpc_capture_and_presentation_timestamps() {
    let now = base_instant();
    // 24 MHz QPC (not 10 MHz) to exercise rational conversion to 100 ns units.
    let qpc_freq = 24_000_000i64;
    let now_qpc = 240_000_000i64; // 10.0 s == 100_000_000 * 100 ns
    let now_100ns = 100_000_000u64;

    // 5 ms earlier = 50_000 * 100 ns.
    let t = wasapi_capture_timing(0, now_100ns - 50_000, Some((now_qpc, qpc_freq, now)));
    assert_eq!(now.duration_since(t.capture_time.unwrap()), Duration::from_millis(5));
    assert_eq!(t.hardware_latency, None);
    assert!(!t.discontinuity);

    // TIMESTAMP_ERROR drops capture_time while preserving DATA_DISCONTINUITY.
    let err = wasapi_capture_timing(
        AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR | AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY,
        now_100ns - 50_000,
        Some((now_qpc, qpc_freq, now)),
    );
    assert_eq!(err.capture_time, None);
    assert!(err.discontinuity);

    // Invalid QPC values return None.
    assert_eq!(anchor_qpc_100ns_to_instant(0, now_qpc, qpc_freq, now), None);
    assert_eq!(anchor_qpc_100ns_to_instant(now_100ns, -1, qpc_freq, now), None);
    assert_eq!(anchor_qpc_100ns_to_instant(now_100ns, now_qpc, 0, now), None);

    // Output: clock read 2 ms ago (20_000 * 100 ns), 480 frames (10 ms) ahead of played position
    // -> presented 8 ms from `now`. Also test after 10 hours of frames for u128 precision.
    let ten_hours_frames = 10 * 3_600 * 48_000u64;
    let clock_freq = 48_000 * 8u64; // bytes/sec for stereo f32
    let clock_pos = ten_hours_frames * 8;
    let pres = wasapi_presentation_time(
        ten_hours_frames + 480,
        48_000,
        clock_pos,
        clock_freq,
        now_100ns - 20_000,
        now_qpc,
        qpc_freq,
        now,
    )
    .unwrap();
    assert_eq!(pres.duration_since(now), Duration::from_millis(8));

    assert_eq!(
        wasapi_presentation_time(480, 0, 0, clock_freq, now_100ns, now_qpc, qpc_freq, now),
        None
    );
    assert_eq!(
        wasapi_presentation_time(480, 48_000, 0, 0, now_100ns, now_qpc, qpc_freq, now),
        None
    );
}

#[test]
fn synthetic_info_callback_tracks_alignment_ordering_and_discontinuities() {
    let order: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));
    let seen: Arc<Mutex<Vec<(usize, AudioInputInfo)>>> = Arc::new(Mutex::new(Vec::new()));
    let (o1, o2, o3) = (Arc::clone(&order), Arc::clone(&order), Arc::clone(&order));
    let seen_cb = Arc::clone(&seen);

    // Tiny 4-sample (2 stereo frames) ring so pushes overflow without draining `try_read_samples`.
    let cfg = AudioInputConfig::new(48_000, 2)
        .buffer_capacity_samples(4)
        .on_samples(move |_| o1.lock().unwrap().push("plain"))
        .on_samples_with_info(move |samples, info| {
            o2.lock().unwrap().push("info");
            seen_cb.lock().unwrap().push((samples.len(), info));
        })
        .waker(Arc::new(move || o3.lock().unwrap().push("waker")));

    let (stream, feeder) = AudioInputStream::open_synthetic(cfg).unwrap();
    let t0 = base_instant();
    let t1 = t0 + Duration::from_millis(10);
    let lat = Duration::from_millis(2);

    // 7 samples -> 6 aligned samples (3 stereo frames); overflows 4-sample ring, NOT a capture
    // discontinuity.
    assert_eq!(feeder.push_samples_at(&[0.1; 7], Some(t0)), 6);
    assert_eq!(stream.dropped_samples(), 2);
    assert_eq!(*order.lock().unwrap(), vec!["plain", "info", "waker"]);

    // Empty push with discontinuity latches onto the next non-empty chunk, and combining with an
    // explicit `discontinuity: true` still clears the latch for the chunk after.
    assert_eq!(feeder.push_samples_with_timing(&[], None, None, true), 0);
    assert_eq!(feeder.push_samples_with_timing(&[0.2; 4], Some(t1), Some(lat), true), 4);
    assert_eq!(feeder.push_samples(&[0.3; 2]), 2);

    // Clearing the info callback stops further deliveries.
    stream.set_info_callback(None);
    assert_eq!(feeder.push_samples_at(&[0.4; 2], Some(t1)), 2);

    let entries = seen.lock().unwrap();
    assert_eq!(entries.len(), 3);

    assert_eq!(entries[0].0, 6);
    assert_eq!(entries[0].1.frame_index(), 0);
    assert_eq!(entries[0].1.timestamp(), Duration::ZERO);
    assert_eq!(entries[0].1.sample_rate(), 48_000);
    assert_eq!(entries[0].1.channels(), 2);
    assert_eq!(entries[0].1.capture_time(), Some(t0));
    assert_eq!(entries[0].1.hardware_latency(), None);
    assert!(!entries[0].1.discontinuity());

    assert_eq!(entries[1].0, 4);
    assert_eq!(entries[1].1.frame_index(), 3);
    assert_eq!(entries[1].1.capture_time(), Some(t1));
    assert_eq!(entries[1].1.hardware_latency(), Some(lat));
    assert!(entries[1].1.discontinuity());

    assert_eq!(entries[2].0, 2);
    assert_eq!(entries[2].1.frame_index(), 5);
    assert_eq!(entries[2].1.capture_time(), None);
    assert_eq!(entries[2].1.hardware_latency(), None);
    assert!(!entries[2].1.discontinuity());
}

#[test]
fn render_info_exposes_optional_presentation_timing() {
    let rs = RenderState::default();
    let plain = rs.info(48_000, 2, 128);
    assert_eq!(plain.presentation_time(), None);
    assert_eq!(plain.hardware_latency(), None);

    let t = base_instant();
    let lat = Duration::from_millis(5);
    let timed = plain.with_timing(OutputTiming {
        presentation_time: Some(t),
        hardware_latency: Some(lat),
    });
    assert_eq!(timed.presentation_time(), Some(t));
    assert_eq!(timed.hardware_latency(), Some(lat));
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
#[test]
fn apple_mach_clock_anchor_is_valid_and_monotonic() {
    let (numer, denom) = mach_timebase().expect("mach_timebase_info should succeed");
    assert!(numer > 0 && denom > 0);
    let (t0, i0) = sample_mach_anchor();
    let (t1, i1) = sample_mach_anchor();
    assert!(t1 >= t0 && i1 >= i0);
}

#[cfg(all(target_os = "windows", feature = "windows-media"))]
#[test]
fn windows_qpc_clock_anchor_is_valid_and_monotonic() {
    let (t0, f0, i0) = sample_qpc_anchor().expect("QPC should succeed");
    let (t1, f1, i1) = sample_qpc_anchor().expect("QPC should succeed");
    assert!(f0 > 0 && f0 == f1);
    assert!(t1 >= t0 && i1 >= i0);
}
