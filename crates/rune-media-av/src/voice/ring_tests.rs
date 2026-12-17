use super::ring::{SpscRing, StreamRings};

#[test]
fn capacity_rounds_up_to_power_of_two() {
    let r1 = SpscRing::new(1, 1);
    assert_eq!(r1.capacity_frames(), 1);
    assert_eq!(r1.channels(), 1);

    let r5 = SpscRing::new(5, 2);
    assert_eq!(r5.capacity_frames(), 8);
    assert_eq!(r5.channels(), 2);

    let r16 = SpscRing::new(16, 1);
    assert_eq!(r16.capacity_frames(), 16);
}

#[test]
fn push_pop_wraparound_mono() {
    let ring = SpscRing::new(4, 1);
    assert_eq!(ring.capacity_frames(), 4);
    assert_eq!(ring.free_frames(), 4);
    assert_eq!(ring.queued_frames(), 0);

    assert_eq!(ring.push(&[1.0, 2.0, 3.0]), 3);
    assert_eq!(ring.queued_frames(), 3);
    assert_eq!(ring.free_frames(), 1);

    let mut out = [0.0_f32; 2];
    assert_eq!(ring.pop(&mut out), 2);
    assert_eq!(out, [1.0, 2.0]);
    assert_eq!(ring.queued_frames(), 1);
    assert_eq!(ring.free_frames(), 3);

    // Wraps across the physical end of the 4-frame buffer.
    assert_eq!(ring.push(&[4.0, 5.0, 6.0, 7.0]), 3);
    assert_eq!(ring.queued_frames(), 4);
    assert_eq!(ring.free_frames(), 0);

    let mut all = [0.0_f32; 4];
    assert_eq!(ring.pop(&mut all), 4);
    assert_eq!(all, [3.0, 4.0, 5.0, 6.0]);
    assert_eq!(ring.queued_frames(), 0);
    assert_eq!(ring.pop(&mut all), 0);
}

#[test]
fn push_pop_stereo_frame_alignment() {
    let ring = SpscRing::new(4, 2);
    // Odd sample tail (5 samples = 2 whole stereo frames + 1 trailing sample) ignores tail.
    assert_eq!(ring.push(&[1.0, -1.0, 2.0, -2.0, 99.0]), 2);
    assert_eq!(ring.queued_frames(), 2);

    // Destination with 3 samples can only hold 1 whole stereo frame.
    let mut partial = [0.0_f32; 3];
    assert_eq!(ring.pop(&mut partial), 1);
    assert_eq!(partial, [1.0, -1.0, 0.0]);

    let mut rest = [0.0_f32; 4];
    assert_eq!(ring.pop(&mut rest), 1);
    assert_eq!(&rest[..2], &[2.0, -2.0]);
}

#[test]
fn clear_producer_drops_queued_frames_and_reclaims_capacity_immediately() {
    let ring = SpscRing::new(4, 1);
    assert_eq!(ring.push(&[10.0, 20.0, 30.0, 40.0]), 4);
    assert_eq!(ring.free_frames(), 0);

    // Barge-in clear while idle reclaims all 4 frames immediately.
    ring.clear_producer();
    assert_eq!(ring.queued_frames(), 0);
    assert_eq!(ring.free_frames(), 4);

    // Immediately push fresh utterance and verify old audio is never yielded.
    assert_eq!(ring.push(&[77.0, 88.0]), 2);
    let mut out = [0.0_f32; 4];
    assert_eq!(ring.pop(&mut out), 2);
    assert_eq!(&out[..2], &[77.0, 88.0]);
}

#[test]
fn clear_consumer_skips_queued_frames() {
    let ring = SpscRing::new(8, 1);
    assert_eq!(ring.push(&[1.0, 2.0, 3.0, 4.0, 5.0]), 5);
    assert_eq!(ring.clear_consumer(), 5);
    assert_eq!(ring.queued_frames(), 0);
    assert_eq!(ring.free_frames(), 8);

    let mut out = [0.0_f32; 4];
    assert_eq!(ring.pop(&mut out), 0);
}

#[test]
fn push_drop_oldest_keeps_freshest_frames_and_counts_drops() {
    let ring = SpscRing::new(4, 1);
    assert_eq!(ring.push_drop_oldest(&[1.0, 2.0, 3.0]), (3, 0));
    assert_eq!(ring.push_drop_oldest(&[4.0, 5.0, 6.0]), (3, 2));
    assert_eq!(ring.dropped_frames(), 2);

    let mut out = [0.0_f32; 4];
    assert_eq!(ring.pop(&mut out), 4);
    assert_eq!(out, [3.0, 4.0, 5.0, 6.0]);

    // Single burst larger than full ring capacity keeps only the newest 4 frames.
    assert_eq!(ring.push_drop_oldest(&[10.0, 11.0, 12.0, 13.0, 14.0, 15.0]), (4, 2));
    assert_eq!(ring.dropped_frames(), 4);
    assert_eq!(ring.pop(&mut out), 4);
    assert_eq!(out, [12.0, 13.0, 14.0, 15.0]);
}

#[test]
fn stream_rings_stereo_drop_oldest_preserves_channel_pairing() {
    let rings = StreamRings::new(48_000, 2, 2, 4, false, true);
    assert_eq!(rings.mic.capacity_frames(), 2);
    let (w, d) = rings.push_mic(&[1.0, -1.0, 2.0, -2.0, 3.0, -3.0]);
    assert_eq!((w, d), (2, 1));
    let mut out = [0.0_f32; 4];
    assert_eq!(rings.mic.pop(&mut out), 2);
    assert_eq!(out, [2.0, -2.0, 3.0, -3.0]);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn concurrent_spsc_preserves_monotonic_sequence() {
    use std::sync::Arc;

    const TOTAL_FRAMES: usize = 50_000;
    let ring = Arc::new(SpscRing::new(256, 1));
    let prod = Arc::clone(&ring);

    let writer = std::thread::spawn(move || {
        let mut next = 0_usize;
        let mut chunk = [0.0_f32; 37];
        while next < TOTAL_FRAMES {
            let count = (TOTAL_FRAMES - next).min(chunk.len());
            for (i, slot) in chunk[..count].iter_mut().enumerate() {
                *slot = (next + i) as f32;
            }
            let wrote = prod.push(&chunk[..count]);
            if wrote == 0 {
                std::thread::yield_now();
            } else {
                next += wrote;
            }
        }
    });

    let mut seen = 0_usize;
    let mut buf = [0.0_f32; 53];
    while seen < TOTAL_FRAMES {
        let read = ring.pop(&mut buf);
        if read == 0 {
            std::thread::yield_now();
            continue;
        }
        for &sample in &buf[..read] {
            assert_eq!(sample, seen as f32, "corrupted sample at frame {seen}");
            seen += 1;
        }
    }
    writer.join().expect("producer thread completed");
    assert_eq!(ring.queued_frames(), 0);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn concurrent_clear_producer_and_pop_never_corrupts_or_duplicates() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let ring = Arc::new(SpscRing::new(64, 1));
    let done = Arc::new(AtomicBool::new(false));
    let prod = Arc::clone(&ring);
    let prod_done = Arc::clone(&done);

    let writer = std::thread::spawn(move || {
        let mut seq = 1_u32;
        let mut batch = [0.0_f32; 16];
        for round in 0..4_000_u32 {
            for slot in &mut batch {
                *slot = seq as f32;
                seq += 1;
            }
            let _wrote = prod.push(&batch);
            if round.is_multiple_of(7) {
                prod.clear_producer();
            }
            if round.is_multiple_of(31) {
                std::thread::yield_now();
            }
        }
        prod_done.store(true, Ordering::Release);
    });

    let mut last = 0.0_f32;
    let mut buf = [0.0_f32; 19];
    while !done.load(Ordering::Acquire) || ring.queued_frames() > 0 {
        let n = ring.pop(&mut buf);
        for &sample in &buf[..n] {
            assert!(
                sample > last,
                "expected strictly increasing sequence after clear, got {sample} after {last}"
            );
            last = sample;
        }
    }
    writer.join().expect("producer completed");
}
