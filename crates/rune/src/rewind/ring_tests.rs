//! Unit tests for the segmented `16 KiB`-chunk zigzag-LEB128 [`DeltaRing`], `8 B` [`Mark`],
//! sparse-anchor [`FrameClock`](super::tape::FrameClock), active 30 s dead-ID compaction in
//! [`Tape::trim_unused`], and bit-identical [`Clip`] decoding.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;

use super::clip::Shot;
use super::tape::ring::{CHUNK_SIZE, DeltaRing, zigzag_decode, zigzag_encode};
use super::tape::{FIELDS, MASK_BITS, Mark, Q, REWIND_GAUGE, StableKey, Tape, quantize};
use super::{Clip, Rewind};

#[test]
fn zigzag_leb128_round_trips_full_i32_and_u32_extremes() {
    let mut values = vec![
        0i32,
        1,
        -1,
        2,
        -2,
        63,
        -64,
        64,
        -65,
        127,
        -128,
        128,
        -129,
        8191,
        -8192,
        8192,
        -8193,
        i16::MIN as i32,
        i16::MAX as i32,
        i32::MIN,
        i32::MIN + 1,
        i32::MIN + 2,
        i32::MAX - 2,
        i32::MAX - 1,
        i32::MAX,
    ];
    for shift in 0..31u32 {
        let p = 1i32 << shift;
        values.push(p);
        values.push(p.wrapping_neg());
        values.push(p - 1);
        values.push((p - 1).wrapping_neg());
    }
    for &v in &values {
        assert_eq!(
            zigzag_decode(zigzag_encode(v)),
            v,
            "zigzag round-trip failed for {v}"
        );
    }
    assert_eq!(zigzag_encode(0), 0);
    assert_eq!(zigzag_encode(-1), 1);
    assert_eq!(zigzag_encode(1), 2);
    assert_eq!(zigzag_encode(i32::MAX), u32::MAX - 1);
    assert_eq!(zigzag_encode(i32::MIN), u32::MAX);

    // Exhaustive header/id/mask + wrapping delta round-trip through `DeltaRing`, covering
    // extreme `u32` IDs and full `i32::MIN <-> i32::MAX` wrap transitions.
    let extreme_ids = [
        0u32,
        1,
        3,
        4,
        511,
        512,
        65_535,
        65_536,
        1 << 20,
        u32::MAX - 1,
        u32::MAX,
    ];
    let transitions: &[(Q, Q)] = &[
        ([0; FIELDS], [i32::MIN, i32::MAX, -1, 1, 0]),
        (
            [i32::MIN, i32::MAX, -1, 1, 0],
            [i32::MAX, i32::MIN, i32::MAX, i32::MIN, -1],
        ),
        (
            [i32::MAX, i32::MIN, i32::MAX, i32::MIN, -1],
            [i32::MIN + 1, i32::MAX - 1, 0, 0, i32::MIN],
        ),
        ([i32::MIN + 1, i32::MAX - 1, 0, 0, i32::MIN], [0; FIELDS]),
    ];

    let mut ring = DeltaRing::new();
    let mut expected = Vec::new();
    for &id in &extreme_ids {
        for mask in 0u32..32 {
            // Compute index in `u64` so `u32::MAX + mask` never overflows on 32-bit targets.
            let idx = ((u64::from(id) + u64::from(mask)) % transitions.len() as u64) as usize;
            let (prev, next) = transitions[idx];
            let mut deltas = [0i32; FIELDS];
            for f in 0..FIELDS {
                if mask & (1 << f) != 0 {
                    deltas[f] = next[f].wrapping_sub(prev[f]);
                }
            }
            ring.push_entry(id, mask, &deltas);
            expected.push((id, mask, prev, next, deltas));
        }
    }

    let total_bytes = ring.len();
    let mut decoded_cursor = Vec::new();
    ring.cursor().decode_frame(total_bytes, |id, mask, deltas| {
        decoded_cursor.push((id, mask, *deltas));
    });
    assert_eq!(decoded_cursor.len(), expected.len());
    for ((id, mask, deltas), &(exp_id, exp_mask, prev, exp_next, exp_deltas)) in
        decoded_cursor.iter().zip(&expected)
    {
        assert_eq!((*id, *mask, *deltas), (exp_id, exp_mask, exp_deltas));
        if exp_mask != 0 {
            let mut rebuilt = prev;
            for f in 0..FIELDS {
                if exp_mask & (1 << f) != 0 {
                    rebuilt[f] = rebuilt[f].wrapping_add(deltas[f]);
                    assert_eq!(
                        rebuilt[f], exp_next[f],
                        "bit-identical Q mismatch on field {f}"
                    );
                }
            }
        }
    }

    // Drain path must match cursor path bit-for-bit and leave zero allocated chunks.
    let mut decoded_drain = Vec::new();
    ring.drain_decode_prefix(total_bytes, |id, mask, deltas| {
        decoded_drain.push((id, mask, *deltas));
    });
    assert_eq!(decoded_drain, decoded_cursor);
    assert!(ring.is_empty());
    assert_eq!(ring.chunk_count(), 0);
}

#[test]
fn delta_ring_multi_chunk_boundary_wraps_immediate_release_and_truncate_tail() {
    let mut ring = DeltaRing::new();
    let mut frame_lens = Vec::new();
    let mut expected_frames: Vec<Vec<(u32, u32, Q)>> = Vec::new();

    // Write enough variable-width frames to cross at least 5 `16 KiB` chunk boundaries, including
    // multi-byte varints split directly across `CHUNK_SIZE` borders.
    let mut frame_idx = 0u32;
    while ring.len() < CHUNK_SIZE * 5 + 321 {
        let start = ring.len();
        let mut entries = Vec::new();
        for j in 0..37u32 {
            let id = frame_idx.wrapping_mul(13) + j;
            let mask = ((frame_idx + j) % 31) + 1;
            let raw = [
                (frame_idx as i32)
                    .wrapping_mul(100_003)
                    .wrapping_add(j as i32),
                -((frame_idx as i32).wrapping_mul(7_919) + j as i32),
                if (frame_idx + j) % 7 == 0 {
                    i32::MIN
                } else {
                    (j as i32) * 1234
                },
                if (frame_idx + j) % 11 == 0 {
                    i32::MAX
                } else {
                    -(j as i32) * 55
                },
                ((frame_idx + j) % 1001) as i32,
            ];
            let mut deltas = [0i32; FIELDS];
            for f in 0..FIELDS {
                if mask & (1 << f) != 0 {
                    deltas[f] = raw[f];
                }
            }
            ring.push_entry(id, mask, &deltas);
            entries.push((id, mask, deltas));
        }
        frame_lens.push(ring.len() - start);
        expected_frames.push(entries);
        frame_idx += 1;
    }

    let peak_chunks = ring.chunk_count();
    let peak_heap = ring.heap_bytes();
    assert!(peak_chunks >= 6, "expected >= 6 chunks, got {peak_chunks}");
    assert!(peak_heap >= peak_chunks * CHUNK_SIZE);

    // Non-consuming cursor decodes every frame identically across all chunk boundaries.
    let mut cursor = ring.cursor();
    for (k, (&byte_len, exp)) in frame_lens.iter().zip(&expected_frames).enumerate() {
        let mut got = Vec::new();
        cursor.decode_frame(byte_len, |id, mask, deltas| got.push((id, mask, *deltas)));
        assert_eq!(&got, exp, "cursor decode mismatch at frame {k}");
    }

    // Draining frames from the front releases each `16 KiB` chunk immediately on the exact frame
    // that crosses its `CHUNK_SIZE` boundary.
    let mut drained_bytes = 0usize;
    let total_bytes = ring.len();
    for (k, (&byte_len, exp)) in frame_lens.iter().zip(&expected_frames).enumerate() {
        let mut got = Vec::new();
        ring.drain_decode_prefix(byte_len, |id, mask, deltas| got.push((id, mask, *deltas)));
        assert_eq!(&got, exp, "drain decode mismatch at frame {k}");
        drained_bytes += byte_len;
        let expected_chunks = if drained_bytes == total_bytes {
            0
        } else {
            let first_chunk = drained_bytes / CHUNK_SIZE;
            let last_chunk = (total_bytes - 1) / CHUNK_SIZE;
            last_chunk - first_chunk + 1
        };
        assert_eq!(
            ring.chunk_count(),
            expected_chunks,
            "frame {k} (drained={drained_bytes}/{total_bytes}) must release drained chunks immediately"
        );
    }
    assert!(ring.is_empty());
    assert_eq!(ring.chunk_count(), 0);
    assert!(ring.heap_bytes() < CHUNK_SIZE);

    // Exact byte-boundary release + `truncate_tail` rollback across chunk boundaries:
    // each `id = 0, mask = 0` entry encodes to exactly 1 byte (`0x00`).
    let mut exact = DeltaRing::new();
    for _ in 0..(CHUNK_SIZE + 5) {
        exact.push_entry(0, 0, &[0; FIELDS]);
    }
    assert_eq!(exact.len(), CHUNK_SIZE + 5);
    assert_eq!(exact.chunk_count(), 2);
    let two_chunk_heap = exact.heap_bytes();
    // Draining CHUNK_SIZE - 1 bytes leaves 1 byte in chunk 0 -> still 2 chunks.
    exact.drain_decode_prefix(CHUNK_SIZE - 1, |_, _, _| {});
    assert_eq!(exact.chunk_count(), 2);
    // Draining the single remaining byte of chunk 0 immediately frees chunk 0!
    exact.drain_decode_prefix(1, |_, _, _| {});
    assert_eq!(exact.chunk_count(), 1);
    assert_eq!(exact.heap_bytes(), two_chunk_heap - CHUNK_SIZE);

    // Push past a second chunk boundary and roll back with `truncate_tail`.
    let mark_len = exact.len();
    for _ in 0..(CHUNK_SIZE + 123) {
        exact.push_entry(1, 0, &[0; FIELDS]);
    }
    assert!(exact.chunk_count() >= 2);
    exact.truncate_tail(mark_len);
    assert_eq!(exact.len(), mark_len);
    assert_eq!(exact.chunk_count(), 1);
    let mut remaining = Vec::new();
    exact.drain_decode_prefix(mark_len, |id, mask, _| remaining.push((id, mask)));
    assert_eq!(remaining, vec![(0, 0); 5]);
    assert_eq!(exact.chunk_count(), 0);
}

#[test]
fn mark_is_8_bytes_with_sparse_anchors_for_long_pauses_backwards_clocks_and_nan() {
    assert_eq!(std::mem::size_of::<Mark>(), 8);

    // 1. 7,200 frames at 120 Hz (60 s): monotonic runs keep `anchors` empty (`0 B` overhead) and
    //    stay drift-free (<= 1 us error).
    let mut t = Tape::new(60.0, 8 << 20);
    let q0 = quantize([10.0, 20.0, 100.0, 24.0], 1.0);
    t.begin(1000.0, (800.0, 600.0));
    t.sample_tagged(1, q0, false, Some("clock_anchor"), || unreachable!());
    t.end_for(1);
    for step in 1..=7200u32 {
        let now = 1000.0 + f64::from(step) / 120.0;
        assert!(t.record_unchanged(1, now, (800.0, 600.0)));
    }
    assert_eq!(
        t.clock.anchor_count(),
        0,
        "monotonic 60 s runs must allocate zero sparse anchors"
    );
    let clip = Clip::from_tape(&t);
    let raw = clip.raw_times();
    assert!(!raw.is_empty());
    let last_t = *raw.last().unwrap();
    assert!(
        (last_t - 1060.0).abs() <= 1e-6,
        "120 Hz 60 s clip drifted: last_t={last_t}, expected 1060.0"
    );
    assert!(
        (clip.duration() - 60.0).abs() <= 0.02,
        "duration={}",
        clip.duration()
    );

    // 2. Long pause survival (`window = 6000.0`, frames at `0.0`, `5000.0`, `10500.0`):
    //    Frame at `5000.0` is within 6000 s of `10500.0` and MUST NOT be evicted prematurely;
    //    frame at `0.0` evicts cleanly and `base_t` rebases to exact `5000.0`.
    let q1 = quantize([42.5, 88.25, 100.0, 24.0], 0.75);
    let q2 = quantize([90.0, 12.0, 100.0, 24.0], 0.5);
    let mut wide = Tape::new(6000.0, 8 << 20);
    wide.begin(0.0, (400.0, 300.0));
    wide.sample_tagged(1, q0, false, Some("wide"), || unreachable!());
    wide.end_for(1);
    wide.begin(5000.0, (400.0, 300.0));
    wide.sample_tagged(1, q1, false, Some("wide"), || unreachable!());
    wide.end_for(1);
    wide.begin(10_500.0, (400.0, 300.0));
    wide.sample_tagged(1, q2, false, Some("wide"), || unreachable!());
    wide.end_for(1);

    assert_eq!(
        wide.frames.len(),
        2,
        "frame at 5000.0 must survive within 6000 s of 10500.0"
    );
    assert_eq!(wide.clock.base_t, 5000.0);
    let wide_clip = Clip::from_tape(&wide);
    assert_eq!(wide_clip.raw_times(), &[5000.0, 10_500.0]);
    assert_eq!(wide_clip.initial_quantized(), &[(0, q0)]);
    assert_eq!(wide_clip.frame(0), vec![(0, Shot::of(&q1))]);
    assert_eq!(wide_clip.frame(1), vec![(0, Shot::of(&q2))]);

    // 3. Backwards writer clock jump (`3600.0 -> 0.0 -> 1.0 -> 61.0` on a 60 s window):
    //    `0.0` evicts the stale future `3600.0` frame into `base`, leaving `[0.0, 1.0]` with a
    //    finite non-negative `duration()`, and `61.0` subsequently evicts `0.0` cleanly.
    let mut back = Tape::new(60.0, 8 << 20);
    back.begin(3600.0, (400.0, 300.0));
    back.sample_tagged(1, q0, false, Some("win_a"), || unreachable!());
    back.end_for(1);
    back.begin(0.0, (400.0, 300.0));
    back.sample_tagged(1, q1, false, Some("win_a"), || unreachable!());
    back.end_for(2);
    back.begin(1.0, (400.0, 300.0));
    back.sample_tagged(1, q2, false, Some("win_a"), || unreachable!());
    back.end_for(2);
    let back_clip = Clip::from_tape(&back);
    assert_eq!(back_clip.raw_times(), &[0.0, 1.0]);
    assert!(back_clip.duration().is_finite() && back_clip.duration() >= 0.0);
    assert_eq!(back_clip.duration(), 1.0);
    assert_eq!(back_clip.initial_quantized(), &[(0, q0)]);
    assert_eq!(back_clip.frame(0), vec![(0, Shot::of(&q1))]);
    assert_eq!(back_clip.frame(1), vec![(0, Shot::of(&q2))]);

    back.begin(61.0, (400.0, 300.0));
    back.sample_tagged(1, q0, false, Some("win_a"), || unreachable!());
    back.end_for(2);
    let back_after = Clip::from_tape(&back);
    assert_eq!(back_after.raw_times(), &[1.0, 61.0]);
    assert_eq!(back_after.duration(), 60.0);

    // 4. Interior backwards jump (`0.0 -> 50.0 -> 1.0`): folds both prior frames into `base`
    //    so neither front nor interior timestamps can ever be non-monotonic.
    let mut mid_back = Tape::new(60.0, 8 << 20);
    mid_back.begin(0.0, (400.0, 300.0));
    mid_back.sample_tagged(1, q0, false, Some("mid_back"), || unreachable!());
    mid_back.end_for(1);
    mid_back.begin(50.0, (400.0, 300.0));
    mid_back.sample_tagged(1, q1, false, Some("mid_back"), || unreachable!());
    mid_back.end_for(1);
    mid_back.begin(1.0, (400.0, 300.0));
    mid_back.sample_tagged(1, q2, false, Some("mid_back"), || unreachable!());
    mid_back.end_for(1);
    let mid_clip = Clip::from_tape(&mid_back);
    assert_eq!(mid_clip.raw_times(), &[1.0]);
    assert_eq!(mid_clip.initial_quantized(), &[(0, q1)]);
    assert_eq!(mid_clip.frame(0), vec![(0, Shot::of(&q2))]);
    assert!(mid_clip.duration().is_finite() && mid_clip.duration() >= 0.0);

    // 5. Sub-us rounding (`0.0 -> 1.0000006 -> 1.0000007` on a 1 s window): microsecond
    //    quantization (`1.000001` vs `1.0000007`) must NOT falsely evict or allocate an anchor.
    let mut sub_us = Tape::new(1.0, 8 << 20);
    sub_us.begin(0.0, (400.0, 300.0));
    sub_us.sample_tagged(1, q0, false, Some("sub_us"), || unreachable!());
    sub_us.end_for(1);
    sub_us.begin(1.000_000_6, (400.0, 300.0));
    sub_us.sample_tagged(1, q1, false, Some("sub_us"), || unreachable!());
    sub_us.end_for(1);
    sub_us.begin(1.000_000_7, (400.0, 300.0));
    sub_us.sample_tagged(1, q2, false, Some("sub_us"), || unreachable!());
    sub_us.end_for(1);
    assert_eq!(sub_us.clock.anchor_count(), 0);
    let sub_clip = Clip::from_tape(&sub_us);
    assert_eq!(sub_clip.raw_times(), &[1.000_001, 1.000_001]);
    assert_eq!(sub_clip.frame(0), vec![(0, Shot::of(&q1))]);
    assert_eq!(sub_clip.frame(1), vec![(0, Shot::of(&q2))]);

    // 6. Non-finite timestamps (front `NaN` and interior `0.0 -> NaN -> 1.0`) are sanitized at
    //    ingestion so every `Clip::raw_times()` / `time(k)` is finite and `.runecap` never sees `null`.
    let mut nan_tape = Tape::new(60.0, 8 << 20);
    nan_tape.begin(0.0, (400.0, 300.0));
    nan_tape.sample_tagged(1, q0, false, Some("nan"), || unreachable!());
    nan_tape.end_for(1);
    nan_tape.begin(f64::NAN, (400.0, 300.0));
    nan_tape.sample_tagged(1, q1, false, Some("nan"), || unreachable!());
    nan_tape.end_for(1);
    nan_tape.begin(1.0, (400.0, 300.0));
    nan_tape.sample_tagged(1, q2, false, Some("nan"), || unreachable!());
    nan_tape.end_for(1);
    let nan_clip = Clip::from_tape(&nan_tape);
    assert_eq!(nan_clip.raw_times(), &[0.0, 0.0, 1.0]);
    assert!(nan_clip.raw_times().iter().all(|t| t.is_finite()));
    assert_eq!(nan_clip.duration(), 1.0);
    assert_eq!(nan_clip.frame(0), vec![(0, Shot::of(&q0))]);
    assert_eq!(nan_clip.frame(1), vec![(0, Shot::of(&q1))]);
    assert_eq!(nan_clip.frame(2), vec![(0, Shot::of(&q2))]);

    let mut front_nan = Tape::new(60.0, 8 << 20);
    front_nan.begin(f64::NAN, (400.0, 300.0));
    front_nan.sample_tagged(1, q0, false, Some("nan0"), || unreachable!());
    front_nan.end_for(1);
    front_nan.begin(62.0, (400.0, 300.0));
    front_nan.sample_tagged(1, q1, false, Some("nan0"), || unreachable!());
    front_nan.end_for(1);
    let front_nan_clip = Clip::from_tape(&front_nan);
    assert_eq!(front_nan_clip.raw_times(), &[62.0]);
    assert_eq!(front_nan_clip.duration(), 0.0);
}

#[test]
fn eviction_releases_chunks_and_drops_rewind_gauge() {
    let rewind = Rewind::new().seconds(0.5);
    {
        let mut t = rewind.lock();
        // Record 40 active frames with 300 moving elements (~4+ `16 KiB` chunks).
        for step in 0..40u32 {
            t.begin(f64::from(step) * 0.01, (1000.0, 800.0));
            for i in 0..300u64 {
                let x = (step as f32) * 2.5 + (i as f32) * 3.0;
                let y = ((step + i as u32) % 97) as f32 * 4.0;
                t.sample_tagged(
                    i + 1,
                    quantize(
                        [x, y, 80.0 + (step % 5) as f32, 20.0],
                        0.5 + (step % 4) as f32 * 0.1,
                    ),
                    false,
                    Some("moving_row"),
                    || unreachable!(),
                );
            }
            t.end_for(1);
        }
    }

    let peak_chunks = rewind.lock().ring.chunk_count();
    let peak_heap = rewind.heap_bytes();
    assert!(
        peak_chunks >= 4,
        "expected >= 4 chunks at burst peak, got {peak_chunks}"
    );
    if procwatch::gauges_enabled() {
        assert_eq!(rewind.gauge_bytes(), peak_heap);
        assert!(REWIND_GAUGE.get() >= peak_heap as i64);
    }

    // Advance past the 0.5 s retention window with unchanged frames so all burst delta frames
    // evict into `base` and release every drained `16 KiB` chunk immediately.
    {
        let mut t = rewind.lock();
        for step in 0..60u32 {
            let now = 0.40 + f64::from(step + 1) * 0.02;
            assert!(t.record_unchanged(1, now, (1000.0, 800.0)));
        }
    }

    let post_chunks = rewind.lock().ring.chunk_count();
    let post_heap = rewind.heap_bytes();
    assert_eq!(
        post_chunks, 0,
        "all drained chunks must be released on eviction"
    );
    assert!(
        peak_heap - post_heap >= 3 * CHUNK_SIZE,
        "evicting {peak_chunks} chunks must drop heap_bytes by >= 48 KiB (peak={peak_heap}, post={post_heap})"
    );
    assert_eq!(rewind.lock().live_base_count(), 300);
    if procwatch::gauges_enabled() {
        assert_eq!(rewind.gauge_bytes(), post_heap);
    }

    // Frozen clip still rebuilds all 300 elements at their exact final frame-39 state from `base`.
    let clip = rewind.freeze();
    let rebuilt = clip.frame(0);
    assert_eq!(rebuilt.len(), 300);
    let expected_first = Shot::of(&quantize([39.0 * 2.5, 39.0 * 4.0, 84.0, 20.0], 0.8));
    assert_eq!(rebuilt[0].1, expected_first);
}

#[test]
fn clip_export_matches_exact_q_across_appear_move_disappear_reappear_evict_and_compact() {
    let mut t = Tape::new(0.5, 8 << 20);
    let mut history: Vec<(f64, BTreeMap<u64, Q>)> = Vec::new();

    // Intern 600 ephemeral nodes FIRST on frame 0 so the 30 live nodes receive high IDs
    // (`600..630`, 3-byte LEB128 headers) and later remap down to `0..30` (1-2 byte headers)
    // when compaction rewrites `DeltaRing` and shrinks every kept frame's `Mark::byte_len`.
    for frame in 0..45u32 {
        let now = f64::from(frame) * 0.02;
        let mut expected = BTreeMap::new();
        t.begin(now, (640.0, 480.0));
        if frame == 0 {
            for e in 1000..1600u64 {
                let q = [e as i32, -(e as i32), 100, 100, 1000];
                t.sample_tagged(e, q, false, Some("dead_ephemeral"), || unreachable!());
                expected.insert(e, q);
            }
        }
        for n in 1..=30u64 {
            // Nodes 1..=10 disappear on frames 22..26 and reappear on frame 26 (inside the kept
            // window) with both extreme `i32` wraps and identical pre-disappearance values.
            if n <= 10 && (22..26).contains(&frame) {
                continue;
            }
            let q: Q = if n == 1 && (frame == 10 || frame == 30) {
                [i32::MIN, i32::MAX, 0, -1, 1000]
            } else if n == 1 && (frame == 11 || frame == 31) {
                [i32::MAX, i32::MIN, 12345, i32::MAX, 0]
            } else if n == 2 && (frame < 22 || frame >= 26) {
                // Reappears on frame 26 with the exact same Q it had before disappearing on frame 22.
                [200, -400, 5000, 1200, 800]
            } else {
                [
                    (n as i32) * 100 + (frame as i32) * 7 - 500,
                    (n as i32) * -50 + ((frame % 5) as i32) * 33,
                    4000 + ((frame + n as u32) % 4) as i32 * 100,
                    2000,
                    ((frame * 25 + n as u32 * 10) % 1001) as i32,
                ]
            };
            t.sample_tagged(n, q, false, None, || format!("node-{n}"));
            expected.insert(n, q);
        }
        t.end_for(1);
        history.push((now, expected));
    }

    let ring_bytes_before_compact = t.ring.len();

    // Frame 0 aged out (> 0.5 s before frame 44 at 0.88 s), so all 600 ephemeral nodes are dead.
    assert!(t.dead_slots_upper_bound() >= 512);
    t.trim_unused();
    assert_eq!(
        t.names.len(),
        30,
        "compaction must reclaim all 600 dead ephemeral IDs"
    );
    assert!(
        t.ring.len() < ring_bytes_before_compact,
        "compacting IDs 600..630 -> 0..30 must shrink varint header bytes ({} < {ring_bytes_before_compact})",
        t.ring.len()
    );

    let clip = Clip::from_tape(&t);
    let kept = clip.len();
    assert!(kept >= 20 && kept < history.len());
    let first_kept = history.len() - kept;

    // Verify every kept frame's elements and `frame_words` decode to exact bit-identical `Q`s.
    let mut replay_state: BTreeMap<u32, Q> = clip.initial_quantized().iter().copied().collect();
    for k in 0..kept {
        let (_ref_t, ref_map) = &history[first_kept + k];
        Tape::decode(clip.frame_words(k), |id, mask, values| {
            let mask_bits = mask & ((1 << MASK_BITS) - 1);
            if mask_bits == 0 {
                replay_state.remove(&id);
            } else {
                let entry = replay_state.entry(id).or_insert([0; FIELDS]);
                for f in 0..FIELDS {
                    if mask_bits & (1 << f) != 0 {
                        entry[f] = values[f];
                    }
                }
            }
        });

        let by_node: BTreeMap<u64, Q> = replay_state
            .iter()
            .map(|(&cid, &q)| (clip.node_id(cid).unwrap(), q))
            .collect();
        assert_eq!(
            &by_node, ref_map,
            "frame {k} bit-identical Q mismatch after evict+compact"
        );

        let clip_shots: BTreeMap<u64, Shot> = clip
            .frame(k)
            .into_iter()
            .map(|(cid, shot)| (clip.node_id(cid).unwrap(), shot))
            .collect();
        let ref_shots: BTreeMap<u64, Shot> =
            ref_map.iter().map(|(&nid, q)| (nid, Shot::of(q))).collect();
        assert_eq!(clip_shots, ref_shots, "frame {k} Shot mismatch");
    }
}

#[test]
fn trim_unused_compacts_dead_ids_past_thresholds_and_skips_disjoint_live_false_positives() {
    let q_steady = quantize([10.0, 20.0, 120.0, 24.0], 1.0);
    let q_ephemeral = quantize([50.0, 60.0, 40.0, 16.0], 0.8);

    // Case A: `dead_slots >= 512` triggers active compaction in `trim_unused()`.
    let mut t = Tape::new(0.2, 8 << 20);
    t.begin(0.0, (400.0, 300.0));
    for i in 1..=10u64 {
        t.sample_tagged(i, q_steady, false, Some("steady"), || unreachable!());
    }
    for i in 100..700u64 {
        t.sample_tagged(i, q_ephemeral, false, None, || {
            format!("closed-tab-row-{i}")
        });
    }
    t.end_for(1);
    assert_eq!(t.names.len(), 610);
    assert_eq!(t.live_base_count(), 0);
    // All 610 nodes are currently on screen -> upper bound is 0.
    assert_eq!(t.dead_slots_upper_bound(), 0);

    // Ephemeral rows disappear on frame 1, then frames 0..=1 age out past 0.2 s window.
    t.begin(0.05, (400.0, 300.0));
    for i in 1..=10u64 {
        t.sample_tagged(i, q_steady, false, Some("steady"), || unreachable!());
    }
    t.end_for(1);
    for step in 1..=20u32 {
        assert!(t.record_unchanged(1, 0.05 + f64::from(step) * 0.02, (400.0, 300.0)));
    }
    assert_eq!(t.live_base_count(), 10);
    assert_eq!(t.dead_slots_upper_bound(), 600);
    let heap_before = t.heap_bytes();
    t.trim_unused();
    assert_eq!(
        t.names.len(),
        10,
        "dead_slots >= 512 must compact inside trim_unused()"
    );
    assert_eq!(t.live_base_count(), 10);
    assert_eq!(t.dead_slots_upper_bound(), 0);
    assert_eq!(t.name_heap_bytes(), 0);
    assert!(t.heap_bytes() < heap_before);
    if procwatch::gauges_enabled() {
        assert_eq!(t.gauge_bytes(), t.heap_bytes());
    }
    let clip_a = Clip::from_tape(&t);
    assert_eq!(clip_a.frame(0).len(), 10);

    // Case B: `names.len() >= 1024 && dead_slots * 4 >= names.len()` (with `dead_slots < 512`).
    let mut t_ratio = Tape::new(0.2, 8 << 20);
    t_ratio.begin(0.0, (400.0, 300.0));
    for i in 1..=900u64 {
        t_ratio.sample_tagged(i, q_steady, false, Some("steady"), || unreachable!());
    }
    for i in 2000..2320u64 {
        t_ratio.sample_tagged(i, q_ephemeral, false, Some("ephemeral"), || unreachable!());
    }
    t_ratio.end_for(1);
    t_ratio.begin(0.05, (400.0, 300.0));
    for i in 1..=900u64 {
        t_ratio.sample_tagged(i, q_steady, false, Some("steady"), || unreachable!());
    }
    t_ratio.end_for(1);
    for step in 1..=20u32 {
        assert!(t_ratio.record_unchanged(1, 0.05 + f64::from(step) * 0.02, (400.0, 300.0)));
    }
    assert_eq!(t_ratio.names.len(), 1220);
    assert_eq!(t_ratio.live_base_count(), 900);
    assert_eq!(t_ratio.dead_slots_upper_bound(), 320); // < 512, but 320 * 4 == 1280 >= 1220
    t_ratio.trim_unused();
    assert_eq!(
        t_ratio.names.len(),
        900,
        "25% dead ratio at >= 1024 names must compact"
    );
    assert_eq!(t_ratio.live_base_count(), 900);
    assert_eq!(t_ratio.compact_at(), 2048); // max(900 * 1.5 = 1350, COMPACT_AT = 2048)

    // Case C: Below both thresholds (`dead_slots = 200 < 512`, `200 * 4 < 1100`) skips compact().
    let mut t_below = Tape::new(0.2, 8 << 20);
    t_below.begin(0.0, (400.0, 300.0));
    for i in 1..=900u64 {
        t_below.sample_tagged(i, q_steady, false, Some("steady"), || unreachable!());
    }
    for i in 2000..2200u64 {
        t_below.sample_tagged(i, q_ephemeral, false, Some("ephemeral"), || unreachable!());
    }
    t_below.end_for(1);
    t_below.begin(0.05, (400.0, 300.0));
    for i in 1..=900u64 {
        t_below.sample_tagged(i, q_steady, false, Some("steady"), || unreachable!());
    }
    t_below.end_for(1);
    for step in 1..=20u32 {
        assert!(t_below.record_unchanged(1, 0.05 + f64::from(step) * 0.02, (400.0, 300.0)));
    }
    assert_eq!(t_below.names.len(), 1100);
    assert_eq!(t_below.dead_slots_upper_bound(), 200);
    t_below.trim_unused();
    assert_eq!(
        t_below.names.len(),
        1100,
        "below both thresholds must skip compaction"
    );

    // Case D: Disjoint live sets (`512` in `base` only + `512` in `present` only -> upper bound
    // is `512`, actual dead is `0`): `trim_unused()` must skip ring rewrite and retain all 1,024.
    let mut t_disjoint = Tape::new(0.2, 8 << 20);
    t_disjoint.begin(0.0, (400.0, 300.0));
    for i in 1..=512u64 {
        t_disjoint.sample_tagged(i, q_steady, false, Some("in_base"), || unreachable!());
    }
    t_disjoint.end_for(1);
    // Advance past 0.2 s while keeping `1..=512` on screen so frame 0 evicts into `base`.
    assert!(t_disjoint.record_unchanged(1, 0.25, (400.0, 300.0)));
    // Now swap the screen to a completely disjoint set `1001..=1512` inside the 0.2 s window.
    t_disjoint.begin(0.30, (400.0, 300.0));
    for i in 1001..=1512u64 {
        t_disjoint.sample_tagged(i, q_ephemeral, false, Some("on_screen"), || unreachable!());
    }
    t_disjoint.end_for(1);
    assert_eq!(t_disjoint.names.len(), 1024);
    assert_eq!(t_disjoint.live_base_count(), 512);
    assert_eq!(t_disjoint.dead_slots_upper_bound(), 512);
    let ring_len_before = t_disjoint.ring.len();
    t_disjoint.trim_unused();
    assert_eq!(
        t_disjoint.names.len(),
        1024,
        "disjoint live base+present sets have zero dead slots and must not compact"
    );
    assert_eq!(t_disjoint.ring.len(), ring_len_before);
}

#[test]
fn ring_refs_and_free_list_stay_exact_across_eviction_reuse_and_trailing_compaction() {
    let assert_refs_exact = |t: &Tape, label: &str| {
        let mut expected = vec![0u32; t.names.len()];
        let mut cursor = t.ring.cursor();
        for mark in &t.frames {
            cursor.decode_frame(mark.byte_len as usize, |id, _, _| {
                expected[id as usize] += 1;
            });
        }
        for (i, &want) in expected.iter().enumerate() {
            assert_eq!(t.ring_ref(i as u32), want, "{label}: ring_refs[{i}] mismatch");
        }
    };

    // 1. Steady-state ephemeral churn (20 steady + 60 ephemeral per frame, window 0.055 s):
    //    evicted ephemeral slots enter `free_slots`, immediately release dynamic names, and are
    //    reused by subsequent frames with 0 ring scans and 0 ring remaps.
    let mut t = Tape::new(0.055, 8 << 20);
    let mut history: Vec<BTreeMap<u64, Q>> = Vec::new();
    let mut names_at_warmup = 0usize;
    let mut next_eph = 10_000u64;
    for frame in 0..40u32 {
        let now = f64::from(frame) * 0.01;
        let mut expected = BTreeMap::new();
        t.begin(now, (640.0, 480.0));
        for n in 1..=20u64 {
            if n <= 4 && frame % 7 == 3 {
                continue;
            }
            let q = quantize(
                [(frame as f32) * 3.0 + (n as f32), (n as f32) * 12.0, 60.0, 20.0],
                1.0,
            );
            t.sample_tagged(n, q, false, Some("steady"), || unreachable!());
            expected.insert(n, q);
        }
        for k in 0..60u64 {
            let nid = next_eph + k;
            let q = quantize([(k as f32) * 10.0, (frame as f32) * 2.0, 40.0, 16.0], 0.8);
            t.sample_tagged(nid, q, false, None, || format!("eph-{nid}"));
            expected.insert(nid, q);
        }
        next_eph += 60;
        t.end_for(1);
        history.push(expected);
        assert_refs_exact(&t, &format!("churn frame {frame}"));
        if frame == 12 {
            names_at_warmup = t.names.len();
        }
    }
    assert!(names_at_warmup > 0 && names_at_warmup < 600);
    assert_eq!(
        t.names.len(),
        names_at_warmup,
        "steady-state churn must reuse free_slots without growing names"
    );
    assert_eq!(t.ring_live_scans(), 0);
    assert_eq!(t.ring_remaps(), 0);

    // Exercise `record_slot_deltas` and `record_unchanged` while keeping `ring_refs` exact.
    let mut last_expected = history.last().unwrap().clone();
    let moved_q = quantize([777.0, 333.0, 60.0, 20.0], 0.5);
    assert!(t.record_slot_deltas(1, 0.40, (640.0, 480.0), &[(10, moved_q, false)]));
    last_expected.insert(10, moved_q);
    history.push(last_expected.clone());
    assert_refs_exact(&t, "after record_slot_deltas");
    assert!(t.record_unchanged(1, 0.41, (640.0, 480.0)));
    history.push(last_expected);
    assert_refs_exact(&t, "after record_unchanged");

    // Stale `sample_cached_slot` pointing to an occupied or tombstone slot must never alias it.
    let stale_key = StableKey::from_raw_node(10_000);
    assert_eq!(t.lookup_slot(stale_key), None);
    t.begin(0.42, (640.0, 480.0));
    let mut expected_42 = BTreeMap::new();
    let q_stale = quantize([5.0, 6.0, 7.0, 8.0], 1.0);
    let resolved = t.sample_cached_slot(0, stale_key, q_stale, false, None, || "revived");
    expected_42.insert(10_000, q_stale);
    for n in 1..=20u64 {
        let q = quantize([42.0 + (n as f32), (n as f32) * 12.0, 60.0, 20.0], 1.0);
        t.sample_tagged(n, q, false, Some("steady"), || unreachable!());
        expected_42.insert(n, q);
    }
    t.end_for(1);
    history.push(expected_42);
    assert_ne!(resolved, 0, "stale slot 0 belongs to steady node 1 and must not be aliased");
    assert_eq!(t.element_keys[resolved as usize], stale_key);
    assert_refs_exact(&t, "after stale sample_cached_slot");

    // Clip export matches every kept frame bit-identically across free-list reuse.
    let clip = Clip::from_tape(&t);
    let first_kept = history.len() - clip.len();
    for k in 0..clip.len() {
        let got: BTreeMap<u64, Shot> = clip
            .frame(k)
            .into_iter()
            .map(|(cid, shot)| (clip.node_id(cid).unwrap(), shot))
            .collect();
        let want: BTreeMap<u64, Shot> = history[first_kept + k]
            .iter()
            .map(|(&nid, q)| (nid, Shot::of(q)))
            .collect();
        assert_eq!(got, want, "clip frame {k} mismatch after free-list reuse");
    }

    // 2. Compaction skips `remap_ids` when all dead slots are strictly trailing.
    let mut tail = Tape::new(0.055, 8 << 20);
    let q0 = quantize([10.0, 10.0, 20.0, 20.0], 1.0);
    tail.begin(0.0, (400.0, 300.0));
    for n in 1..=10u64 {
        tail.sample_tagged(n, q0, false, Some("steady"), || unreachable!());
    }
    for e in 100..700u64 {
        tail.sample_tagged(e, q0, false, None, || format!("tail-{e}"));
    }
    tail.end_for(1);
    tail.begin(0.01, (400.0, 300.0));
    for n in 1..=10u64 {
        tail.sample_tagged(n, q0, false, Some("steady"), || unreachable!());
    }
    tail.end_for(1);
    for step in 2..=12u32 {
        tail.begin(f64::from(step) * 0.01, (400.0, 300.0));
        for n in 1..=10u64 {
            tail.sample_tagged(
                n,
                quantize([step as f32, n as f32, 20.0, 20.0], 1.0),
                false,
                Some("steady"),
                || unreachable!(),
            );
        }
        tail.end_for(1);
    }
    assert_eq!(tail.free_slots_len(), 600);
    assert_eq!(tail.name_heap_bytes(), 0, "reclaimed trailing slots drop dynamic names immediately");
    assert_eq!(tail.element_keys[10], StableKey::free_slot(10));
    tail.trim_unused();
    assert_eq!(tail.names.len(), 10);
    assert_eq!(tail.free_slots_len(), 0);
    assert_eq!(tail.ring_remaps(), 0, "strictly trailing compaction must skip remap_ids");
    assert_refs_exact(&tail, "after trailing compaction");
}
