//! Unit tests for the segmented `16 KiB`-chunk zigzag-LEB128 [`DeltaRing`], `8 B` [`Mark`],
//! active 30 s dead-ID compaction in [`Tape::trim_unused`], and bit-identical [`Clip`] decoding.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;

use super::clip::Shot;
use super::tape::ring::{CHUNK_SIZE, DeltaRing, zigzag_decode, zigzag_encode};
use super::tape::{FIELDS, MASK_BITS, Mark, Q, REWIND_GAUGE, Tape, quantize};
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
            let (prev, next) = transitions[(id as usize + mask as usize) % transitions.len()];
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
fn delta_ring_multi_chunk_boundary_wraps_and_immediate_chunk_release() {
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

    // Draining frames from the front releases each `16 KiB` chunk immediately once consumed.
    let mut saw_chunk_drop = 0usize;
    let mut prev_chunks = peak_chunks;
    for (k, (&byte_len, exp)) in frame_lens.iter().zip(&expected_frames).enumerate() {
        let mut got = Vec::new();
        ring.drain_decode_prefix(byte_len, |id, mask, deltas| got.push((id, mask, *deltas)));
        assert_eq!(&got, exp, "drain decode mismatch at frame {k}");
        let now_chunks = ring.chunk_count();
        if now_chunks < prev_chunks {
            saw_chunk_drop += prev_chunks - now_chunks;
            prev_chunks = now_chunks;
        }
    }
    assert_eq!(saw_chunk_drop, peak_chunks);
    assert!(ring.is_empty());
    assert_eq!(ring.chunk_count(), 0);
    assert!(ring.heap_bytes() < CHUNK_SIZE);
}

#[test]
fn mark_is_8_bytes_and_handles_long_pauses_without_overflow() {
    assert_eq!(std::mem::size_of::<Mark>(), 8);

    // 1. 7,200 frames at 120 Hz (60 s): microsecond timestamps stay drift-free (<= 1 us error).
    let mut t = Tape::new(60.0, 8 << 20);
    let q0 = quantize([10.0, 20.0, 100.0, 24.0], 1.0);
    t.begin(1000.0, (800.0, 600.0));
    t.sample_tagged(1, q0, false, Some("clock_anchor"), || unreachable!());
    t.end_for(1);
    for step in 1..=7200u32 {
        let now = 1000.0 + f64::from(step) / 120.0;
        assert!(t.record_unchanged(1, now, (800.0, 600.0)));
    }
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

    // 2. Pause exceeding `u32::MAX` us (~4,294.96 s) with normal 60 s window: all prior frames
    //    fold cleanly into `base` and `base_t` rebases directly to the wake-up timestamp.
    let q1 = quantize([42.5, 88.25, 100.0, 24.0], 0.75);
    let wake_t = 1060.0 + 10_000.0;
    t.begin(wake_t, (800.0, 600.0));
    t.sample_tagged(1, q1, false, Some("clock_anchor"), || unreachable!());
    t.end_for(1);
    assert_eq!(t.frames.len(), 1);
    let wake_clip = Clip::from_tape(&t);
    assert_eq!(wake_clip.len(), 1);
    assert_eq!(wake_clip.raw_times(), &[wake_t]);
    assert_eq!(wake_clip.frame(0), vec![(0, Shot::of(&q1))]);
    assert_eq!(wake_clip.initial_quantized(), &[(0, q0)]);

    // 3. Pause exceeding `u32::MAX` us when window is larger than the pause: saturates `dt_us`
    //    cleanly without overflow or panic while keeping all frames and exact `Q` values.
    let mut wide = Tape::new(100_000.0, 8 << 20);
    wide.begin(0.0, (400.0, 300.0));
    wide.sample_tagged(1, q0, false, Some("wide"), || unreachable!());
    wide.end_for(1);
    wide.begin(10_000.0, (400.0, 300.0));
    wide.sample_tagged(1, q1, false, Some("wide"), || unreachable!());
    wide.end_for(1);
    assert_eq!(wide.frames.len(), 2);
    assert_eq!(wide.frames[1].dt_us, u32::MAX);
    let wide_clip = Clip::from_tape(&wide);
    assert_eq!(wide_clip.frame(0), vec![(0, Shot::of(&q0))]);
    assert_eq!(wide_clip.frame(1), vec![(0, Shot::of(&q1))]);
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
    let expected_first = Shot::of(&quantize(
        [39.0 * 2.5, (39 % 97) as f32 * 4.0, 84.0, 20.0],
        0.8,
    ));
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
    assert!(t.dead_slots() >= 512);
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
fn trim_unused_compacts_dead_ids_past_thresholds_and_tightens_slack() {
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
    // All 610 nodes are currently on screen -> `dead_slots == 0` (no false-positive compaction).
    assert_eq!(t.dead_slots(), 0);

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
    assert_eq!(t.dead_slots(), 600);
    let heap_before = t.heap_bytes();
    t.trim_unused();
    assert_eq!(
        t.names.len(),
        10,
        "dead_slots >= 512 must compact inside trim_unused()"
    );
    assert_eq!(t.live_base_count(), 10);
    assert_eq!(t.dead_slots(), 0);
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
    assert_eq!(t_ratio.dead_slots(), 320); // < 512, but 320 * 4 == 1280 >= 1220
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
    assert_eq!(t_below.dead_slots(), 200);
    t_below.trim_unused();
    assert_eq!(
        t_below.names.len(),
        1100,
        "below both thresholds must skip compaction"
    );
}
