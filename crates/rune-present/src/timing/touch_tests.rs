//! Pure unit tests for [`TouchLatencyTracker`], batch anchor pairing, clock-domain validation,
//! post-latch rollover, skip retirement, and exact nanosecond duration coherence.

use std::time::Duration;

use rune_core::time::now;

use super::encoded::{FrameOutcome, FrameSkip};
use super::touch::{
    MAX_EVENT_DISPATCH_SKEW_NS, TouchEncodeSample, TouchEncodedTiming, TouchLatencyTracker,
    TouchPresentStatus, TouchPresentTiming, past_instant_to_mono_ns,
};

#[test]
fn idle_and_gate_epoch_reset_drop_stale_touch() {
    let mut tracker = TouchLatencyTracker::new();
    let t0 = now();
    let mono0 = 1_000_000_000_000u64;
    assert!(tracker.is_idle());
    assert!(!tracker.would_emit_drawn(0));

    // Touch recorded under epoch 0 is discarded when epoch rotates to 1 before latch.
    tracker.on_touch(0, (mono0 - 2_000_000) as i64, t0, mono0);
    assert!(!tracker.is_idle());
    assert!(tracker.would_emit_drawn(0));
    assert!(!tracker.would_emit_drawn(1));
    tracker.on_runtime_latch(1);
    assert!(
        tracker
            .on_drawn(
                1,
                0,
                t0 + Duration::from_millis(5),
                t0 + Duration::from_millis(5),
                mono0 + 5_000_000
            )
            .is_none()
    );
    assert!(tracker.is_idle());

    // Touch recorded & latched under epoch 1 is discarded if epoch rotates to 2 before drawn.
    tracker.on_touch(1, (mono0 - 1_000_000) as i64, t0, mono0);
    tracker.on_runtime_latch(1);
    assert!(
        tracker
            .on_drawn(
                2,
                1,
                t0 + Duration::from_millis(5),
                t0 + Duration::from_millis(5),
                mono0 + 5_000_000
            )
            .is_none()
    );
    assert!(tracker.is_idle());

    // Explicit clear resets pending and latched state.
    tracker.on_touch(2, (mono0 - 1_000_000) as i64, t0, mono0);
    tracker.clear();
    assert!(tracker.is_idle());
    assert!(tracker.on_unchanged(2, 2).is_none());
}

#[test]
fn batching_multitouch_history_out_of_order_and_exact_nanosecond_identity() {
    let mut tracker = TouchLatencyTracker::new();
    let base_inst = now();
    let base_mono = 5_000_000_000_000u64;

    // Historical sample 1 (sub-ms API 34 ns timestamp).
    let ev1 = base_mono + 1_234_567;
    let disp1 = base_mono + 3_000_000;
    tracker.on_touch(
        0,
        ev1 as i64,
        base_inst + Duration::from_nanos(3_000_000),
        disp1,
    );

    // Out-of-order earlier sample 2 (must update `earliest`, MUST NOT overwrite `latest`!).
    let ev2 = base_mono + 900_111;
    let disp2 = base_mono + 3_500_000;
    tracker.on_touch(
        0,
        ev2 as i64,
        base_inst + Duration::from_nanos(3_500_000),
        disp2,
    );

    // Sample 3: latest timestamp.
    let ev3 = base_mono + 4_100_222;
    let disp3 = base_mono + 5_000_000;
    tracker.on_touch(
        0,
        ev3 as i64,
        base_inst + Duration::from_nanos(5_000_000),
        disp3,
    );

    // Sample 4: second multi-touch pointer sharing `ev3` (not strictly earlier -> updates latest).
    let disp4 = base_mono + 5_120_000;
    tracker.on_touch(
        0,
        ev3 as i64,
        base_inst + Duration::from_nanos(5_120_000),
        disp4,
    );

    tracker.on_runtime_latch(0);

    // Encode completed at +9.25 ms, settle reads paired clock at +10.0 ms (0.75 ms after encode).
    let enc_inst = base_inst + Duration::from_nanos(9_250_000);
    let settle_inst = base_inst + Duration::from_nanos(10_000_000);
    let settle_mono = base_mono + 10_000_000;
    let drawn = tracker
        .on_drawn(0, 7, enc_inst, settle_inst, settle_mono)
        .expect("touch-attributed drawn frame");

    assert_eq!(drawn.encoded.seq, 7);
    assert_eq!(drawn.encoded.outcome, FrameOutcome::Drawn);
    assert_eq!(drawn.encoded.skipped, None);
    assert_eq!(drawn.encoded.sample_count, 4);

    // Earliest anchored on sample 2 (ev2, disp2).
    assert_eq!(
        drawn.encoded.earliest.event_to_dispatch,
        Some(Duration::from_nanos(disp2 - ev2))
    );
    assert_eq!(
        drawn.encoded.earliest.dispatch_to_encode,
        Some(Duration::from_nanos(9_250_000 - 3_500_000))
    );
    // Latest anchored on sample 4 (ev3, disp4).
    assert_eq!(
        drawn.encoded.latest.event_to_dispatch,
        Some(Duration::from_nanos(disp4 - ev3))
    );
    assert_eq!(
        drawn.encoded.latest.dispatch_to_encode,
        Some(Duration::from_nanos(9_250_000 - 5_120_000))
    );

    // Resolve against actual presentation time: verify exact nanosecond identity for both anchors.
    let actual_present = base_mono + 17_777_888;
    let presented = drawn.pending.into_presented(actual_present);
    assert_eq!(presented.seq, 7);
    assert_eq!(presented.status, TouchPresentStatus::Presented);
    assert_eq!(presented.sample_count, 4);
    let e2p = presented.encode_to_present.expect("encode_to_present");
    assert_eq!(
        e2p,
        Duration::from_nanos(actual_present - (base_mono + 9_250_000))
    );
    assert_eq!(
        drawn.encoded.earliest.event_to_dispatch.unwrap()
            + drawn.encoded.earliest.dispatch_to_encode.unwrap()
            + e2p,
        presented.earliest_event_to_present.unwrap()
    );
    assert_eq!(
        drawn.encoded.latest.event_to_dispatch.unwrap()
            + drawn.encoded.latest.dispatch_to_encode.unwrap()
            + e2p,
        presented.latest_event_to_present.unwrap()
    );

    // When actual_present < encode_mono_ns, encode_to_present stays None (never clamped to 0).
    let early = drawn.pending.into_presented(base_mono + 9_000_000);
    assert_eq!(early.status, TouchPresentStatus::Presented);
    assert_eq!(early.encode_to_present, None);
    assert_eq!(
        early.earliest_event_to_present,
        Some(Duration::from_nanos(9_000_000 - 900_111))
    );
}

#[test]
fn invalid_future_and_skewed_timestamps_become_none_but_still_count_samples() {
    let mut tracker = TouchLatencyTracker::new();
    let t0 = now();
    let disp = 100_000_000_000u64;

    // Negative (-1), zero (0), future (+1 ns), and skewed (> 60 s).
    tracker.on_touch(0, -1, t0, disp);
    tracker.on_touch(0, 0, t0 + Duration::from_millis(1), disp + 1_000_000);
    tracker.on_touch(
        0,
        (disp + 2_000_001) as i64,
        t0 + Duration::from_millis(2),
        disp + 2_000_000,
    );
    tracker.on_touch(
        0,
        (disp + 3_000_000 - MAX_EVENT_DISPATCH_SKEW_NS - 1) as i64,
        t0 + Duration::from_millis(3),
        disp + 3_000_000,
    );
    tracker.on_runtime_latch(0);
    let drawn = tracker
        .on_drawn(
            0,
            1,
            t0 + Duration::from_millis(8),
            t0 + Duration::from_millis(8),
            disp + 8_000_000,
        )
        .expect("invalid-timestamp samples still count");
    assert_eq!(drawn.encoded.sample_count, 4);
    assert_eq!(drawn.encoded.earliest.event_to_dispatch, None);
    assert_eq!(
        drawn.encoded.earliest.dispatch_to_encode,
        Some(Duration::from_millis(8))
    );
    assert_eq!(drawn.encoded.latest.event_to_dispatch, None);
    assert_eq!(
        drawn.encoded.latest.dispatch_to_encode,
        Some(Duration::from_millis(5))
    );
    let pt = drawn.pending.into_presented(disp + 16_000_000);
    assert_eq!(pt.encode_to_present, Some(Duration::from_millis(8)));
    assert_eq!(pt.earliest_event_to_present, None);
    assert_eq!(pt.latest_event_to_present, None);

    // Exact boundary values: `disp - 60 s` (accepted) and `disp` (0 ns, accepted).
    tracker.on_touch(0, (disp - MAX_EVENT_DISPATCH_SKEW_NS) as i64, t0, disp);
    tracker.on_touch(0, disp as i64, t0 + Duration::from_millis(1), disp);
    tracker.on_runtime_latch(0);
    let boundary = tracker
        .on_drawn(
            0,
            2,
            t0 + Duration::from_millis(2),
            t0 + Duration::from_millis(2),
            disp + 2_000_000,
        )
        .unwrap();
    assert_eq!(
        boundary.encoded.earliest.event_to_dispatch,
        Some(Duration::from_secs(60))
    );
    assert_eq!(
        boundary.encoded.latest.event_to_dispatch,
        Some(Duration::ZERO)
    );
}

#[test]
fn encode_mono_conversion_fallback_when_encode_after_now_or_underflow() {
    let t0 = now();
    assert_eq!(
        past_instant_to_mono_ns(t0 + Duration::from_millis(1), t0, 10_000_000),
        None
    );
    assert_eq!(
        past_instant_to_mono_ns(t0, t0 + Duration::from_millis(10), 5_000_000),
        None
    );
    assert_eq!(
        past_instant_to_mono_ns(t0, t0 + Duration::from_millis(2), 10_000_000),
        Some(8_000_000)
    );

    let mut tracker = TouchLatencyTracker::new();
    let disp = 10_000_000u64;
    tracker.on_touch(0, (disp - 1_000_000) as i64, t0, disp);
    tracker.on_runtime_latch(0);
    // `encode_at > now` makes `encode_mono_ns = None`, so `dispatch_to_encode` falls back to `Instant`.
    let drawn = tracker
        .on_drawn(
            0,
            9,
            t0 + Duration::from_millis(4),
            t0 + Duration::from_millis(2),
            disp + 2_000_000,
        )
        .unwrap();
    assert_eq!(drawn.pending.encode_mono_ns, None);
    assert_eq!(
        drawn.encoded.earliest.event_to_dispatch,
        Some(Duration::from_millis(1))
    );
    assert_eq!(
        drawn.encoded.earliest.dispatch_to_encode,
        Some(Duration::from_millis(4))
    );
    let pt = drawn.pending.into_presented(disp + 15_000_000);
    assert_eq!(pt.encode_to_present, None);
    assert_eq!(
        pt.earliest_event_to_present,
        Some(Duration::from_millis(16))
    );

    // Exact helper constructors preserve None durations.
    assert_eq!(
        TouchPresentTiming::discarded(9, 1),
        TouchPresentTiming::new(9, TouchPresentStatus::Discarded, 1, None, None, None)
    );
    assert_eq!(
        TouchPresentTiming::unavailable(9, 1),
        TouchPresentTiming::new(9, TouchPresentStatus::Unavailable, 1, None, None, None)
    );
    assert_eq!(
        TouchEncodedTiming::new(
            9,
            FrameOutcome::Unchanged,
            None,
            1,
            TouchEncodeSample::new(Some(Duration::from_millis(1)), None),
            TouchEncodeSample::default(),
        )
        .sample_count,
        1
    );
}

#[test]
fn post_latch_rollover_unchanged_skipped_and_clear_unlatched() {
    let mut tracker = TouchLatencyTracker::new();
    let t0 = now();
    let m0 = 2_000_000_000u64;

    // 1. LatchedNone rolls post-latch arrival to next frame.
    tracker.on_runtime_latch(0);
    tracker.on_touch(0, (m0 + 1_000) as i64, t0, m0 + 2_000);
    assert!(
        tracker
            .on_drawn(
                0,
                0,
                t0 + Duration::from_millis(1),
                t0 + Duration::from_millis(1),
                m0 + 1_000_000
            )
            .is_none()
    );
    tracker.on_runtime_latch(0);
    let f1 = tracker
        .on_drawn(
            0,
            1,
            t0 + Duration::from_millis(2),
            t0 + Duration::from_millis(2),
            m0 + 2_000_000,
        )
        .unwrap();
    assert_eq!(f1.encoded.sample_count, 1);

    // 2. Drawn with post-latch arrival emits only latched, rolls next to following frame.
    tracker.on_touch(0, (m0 + 10_000) as i64, t0, m0 + 11_000);
    tracker.on_runtime_latch(0);
    tracker.on_touch(0, (m0 + 20_000) as i64, t0, m0 + 22_000);
    tracker.on_touch(0, (m0 + 30_000) as i64, t0, m0 + 33_000);
    let f2 = tracker.on_unchanged(0, 2).unwrap();
    assert_eq!(f2.outcome, FrameOutcome::Unchanged);
    assert_eq!(f2.skipped, None);
    assert_eq!(f2.sample_count, 1);
    assert_eq!(
        f2.earliest.event_to_dispatch,
        Some(Duration::from_nanos(1_000))
    );
    assert_eq!(f2.earliest.dispatch_to_encode, None);

    // 3. Double latch merges `latched` and `next` cleanly.
    tracker.on_runtime_latch(0);
    tracker.on_touch(0, (m0 + 40_000) as i64, t0, m0 + 44_000);
    tracker.on_runtime_latch(0);
    // 4. `clear_unlatched` drops post-latch `next` without losing already-latched 3 samples.
    tracker.on_touch(0, (m0 + 50_000) as i64, t0, m0 + 55_000);
    tracker.clear_unlatched();
    let f3 = tracker.on_unchanged(0, 3).unwrap();
    assert_eq!(f3.sample_count, 3);
    assert!(tracker.is_idle());

    // 5. `Skipped` coalesces latched + post-latch and retires all state to Idle.
    tracker.on_touch(0, (m0 + 100_000) as i64, t0, m0 + 101_000);
    tracker.on_runtime_latch(0);
    tracker.on_touch(0, (m0 + 200_000) as i64, t0, m0 + 205_000);
    let skip = tracker.on_skipped(0, 4, FrameSkip::Surface).unwrap();
    assert_eq!(skip.outcome, FrameOutcome::Skipped);
    assert_eq!(skip.skipped, Some(FrameSkip::Surface));
    assert_eq!(skip.sample_count, 2);
    assert_eq!(
        skip.earliest.event_to_dispatch,
        Some(Duration::from_nanos(1_000))
    );
    assert_eq!(
        skip.latest.event_to_dispatch,
        Some(Duration::from_nanos(5_000))
    );
    assert_eq!(skip.earliest.dispatch_to_encode, None);
    assert!(tracker.is_idle());
    assert!(tracker.on_skipped(0, 5, FrameSkip::Covered).is_none());

    // 6. `clear_unlatched` drops `Pending` back to `Idle`.
    tracker.on_touch(0, (m0 + 300_000) as i64, t0, m0 + 301_000);
    tracker.clear_unlatched();
    assert!(tracker.is_idle());
}

#[test]
fn mixed_valid_and_invalid_timestamps_preserve_valid_extrema_and_merge() {
    let mut tracker = TouchLatencyTracker::new();
    let t0 = now();
    let base = 10_000_000_000u64;
    let enc = t0 + Duration::from_millis(20);
    let enc_ns = base + 20_000_000;

    // 1. [100, invalid, 90] -> earliest = 90, latest = 100, count = 3 (invalid must not erase 100).
    let ev100 = base + 100_000;
    let ev90 = base + 90_000;
    tracker.on_touch(
        0,
        ev100 as i64,
        t0 + Duration::from_millis(1),
        base + 1_000_000,
    );
    tracker.on_touch(0, -1, t0 + Duration::from_millis(2), base + 2_000_000);
    tracker.on_touch(
        0,
        ev90 as i64,
        t0 + Duration::from_millis(3),
        base + 3_000_000,
    );
    tracker.on_runtime_latch(0);
    let d1 = tracker.on_drawn(0, 1, enc, enc, enc_ns).unwrap();
    assert_eq!(d1.encoded.sample_count, 3);
    assert_eq!(d1.pending.earliest_event_mono_ns, Some(ev90));
    assert_eq!(d1.pending.latest_event_mono_ns, Some(ev100));
    assert_eq!(
        d1.encoded.earliest.event_to_dispatch,
        Some(Duration::from_nanos((base + 3_000_000) - ev90))
    );
    assert_eq!(
        d1.encoded.latest.event_to_dispatch,
        Some(Duration::from_nanos((base + 1_000_000) - ev100))
    );

    // 2. [invalid, 100, invalid] -> earliest = 100, latest = 100, count = 3.
    tracker.on_touch(0, 0, t0 + Duration::from_millis(1), base + 1_000_000);
    tracker.on_touch(
        0,
        ev100 as i64,
        t0 + Duration::from_millis(2),
        base + 2_000_000,
    );
    tracker.on_touch(
        0,
        (base + 5_000_000) as i64,
        t0 + Duration::from_millis(3),
        base + 3_000_000,
    );
    tracker.on_runtime_latch(0);
    let d2 = tracker.on_drawn(0, 2, enc, enc, enc_ns).unwrap();
    assert_eq!(d2.encoded.sample_count, 3);
    assert_eq!(d2.pending.earliest_event_mono_ns, Some(ev100));
    assert_eq!(d2.pending.latest_event_mono_ns, Some(ev100));
    assert_eq!(
        d2.encoded.earliest.dispatch_to_encode,
        Some(Duration::from_millis(18))
    );
    assert_eq!(
        d2.encoded.latest.dispatch_to_encode,
        Some(Duration::from_millis(18))
    );

    // 3. [invalid1, invalid2] -> earliest = invalid1, latest = invalid2, count = 2.
    tracker.on_touch(0, -1, t0 + Duration::from_millis(1), base + 1_000_000);
    tracker.on_touch(0, -2, t0 + Duration::from_millis(4), base + 4_000_000);
    tracker.on_runtime_latch(0);
    let d3 = tracker.on_drawn(0, 3, enc, enc, enc_ns).unwrap();
    assert_eq!(d3.encoded.sample_count, 2);
    assert_eq!(d3.pending.earliest_event_mono_ns, None);
    assert_eq!(d3.pending.latest_event_mono_ns, None);
    assert_eq!(
        d3.encoded.earliest.dispatch_to_encode,
        Some(Duration::from_millis(19))
    );
    assert_eq!(
        d3.encoded.latest.dispatch_to_encode,
        Some(Duration::from_millis(16))
    );

    // 4. Tie on equal valid timestamps: earliest keeps first arrival, latest takes last arrival.
    tracker.on_touch(
        0,
        ev100 as i64,
        t0 + Duration::from_millis(1),
        base + 1_000_000,
    );
    tracker.on_touch(
        0,
        ev100 as i64,
        t0 + Duration::from_millis(5),
        base + 5_000_000,
    );
    tracker.on_runtime_latch(0);
    let d4 = tracker.on_drawn(0, 4, enc, enc, enc_ns).unwrap();
    assert_eq!(
        d4.encoded.earliest.dispatch_to_encode,
        Some(Duration::from_millis(19))
    );
    assert_eq!(
        d4.encoded.latest.dispatch_to_encode,
        Some(Duration::from_millis(15))
    );

    // 5. Merge of mixed batches: [100, invalid] merged with [invalid, 90] via double latch.
    tracker.on_touch(
        0,
        ev100 as i64,
        t0 + Duration::from_millis(1),
        base + 1_000_000,
    );
    tracker.on_touch(0, -1, t0 + Duration::from_millis(2), base + 2_000_000);
    tracker.on_runtime_latch(0);
    tracker.on_touch(0, 0, t0 + Duration::from_millis(3), base + 3_000_000);
    tracker.on_touch(
        0,
        ev90 as i64,
        t0 + Duration::from_millis(4),
        base + 4_000_000,
    );
    tracker.on_runtime_latch(0);
    let d5 = tracker.on_drawn(0, 5, enc, enc, enc_ns).unwrap();
    assert_eq!(d5.encoded.sample_count, 4);
    assert_eq!(d5.pending.earliest_event_mono_ns, Some(ev90));
    assert_eq!(d5.pending.latest_event_mono_ns, Some(ev100));

    // 6. Merge of [invalid1] with [invalid2, 100] via `on_skipped` adopts valid anchor 100.
    tracker.on_touch(0, -1, t0 + Duration::from_millis(1), base + 1_000_000);
    tracker.on_runtime_latch(0);
    tracker.on_touch(0, -2, t0 + Duration::from_millis(2), base + 2_000_000);
    tracker.on_touch(
        0,
        ev100 as i64,
        t0 + Duration::from_millis(3),
        base + 3_000_000,
    );
    let skip = tracker.on_skipped(0, 6, FrameSkip::Surface).unwrap();
    assert_eq!(skip.sample_count, 3);
    assert_eq!(
        skip.earliest.event_to_dispatch,
        Some(Duration::from_nanos((base + 3_000_000) - ev100))
    );
    assert_eq!(
        skip.latest.event_to_dispatch,
        skip.earliest.event_to_dispatch
    );
}
