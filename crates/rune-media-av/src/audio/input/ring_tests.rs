use super::ring::{MAX_INPUT_BUFFER_SAMPLES, SampleRing, chunk_rms_peak, decode_f32_le_into};

#[test]
fn ring_fifo_and_wraparound_preserve_order() {
    let mut ring = SampleRing::new(6, 1);
    assert_eq!(ring.capacity(), 6);
    assert_eq!(ring.push_drop_oldest(&[1.0, 2.0, 3.0, 4.0]), 0);
    assert_eq!(ring.len(), 4);

    let mut out = [0.0f32; 2];
    assert_eq!(ring.try_read(&mut out), 2);
    assert_eq!(out, [1.0, 2.0]);
    assert_eq!(ring.len(), 2);

    // Push 4 more so the write wraps past index 6 back to 0.
    assert_eq!(ring.push_drop_oldest(&[5.0, 6.0, 7.0, 8.0]), 0);
    assert_eq!(ring.len(), 6);

    let mut all = [0.0f32; 8];
    assert_eq!(ring.try_read(&mut all), 6);
    assert_eq!(&all[..6], &[3.0, 4.0, 5.0, 6.0, 7.0, 8.0]);
    assert_eq!(ring.len(), 0);
    assert_eq!(ring.dropped(), 0);
}

#[test]
fn ring_drops_oldest_frames_under_backpressure() {
    let mut ring = SampleRing::new(4, 1);
    assert_eq!(ring.push_drop_oldest(&[1.0, 2.0, 3.0]), 0);
    // Pushing 3 more exceeds capacity 4 by 2: oldest 2 samples (1.0, 2.0) drop.
    assert_eq!(ring.push_drop_oldest(&[4.0, 5.0, 6.0]), 2);
    assert_eq!(ring.dropped(), 2);
    assert_eq!(ring.len(), 4);

    let mut out = [0.0f32; 4];
    assert_eq!(ring.try_read(&mut out), 4);
    assert_eq!(out, [3.0, 4.0, 5.0, 6.0]);
}

#[test]
fn ring_push_larger_than_capacity_keeps_newest_tail() {
    let mut ring = SampleRing::new(4, 1);
    assert_eq!(ring.push_drop_oldest(&[10.0, 20.0]), 0);
    // Existing 2 + 6 incoming with capacity 4 -> 4 dropped, keeping [3.0, 4.0, 5.0, 6.0].
    assert_eq!(ring.push_drop_oldest(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]), 4);
    assert_eq!(ring.dropped(), 4);
    let mut out = [0.0f32; 4];
    assert_eq!(ring.try_read(&mut out), 4);
    assert_eq!(out, [3.0, 4.0, 5.0, 6.0]);
}

#[test]
fn ring_maintains_stereo_frame_alignment_and_bounds_capacity() {
    // Odd requested size rounds up to whole stereo frames.
    let mut ring = SampleRing::new(5, 2);
    assert_eq!(ring.capacity(), 6);

    // Trailing half-frame (5th sample) is ignored.
    assert_eq!(ring.push_drop_oldest(&[1.0, -1.0, 2.0, -2.0, 99.0]), 0);
    assert_eq!(ring.len(), 4);

    // Reading into a 1-sample buffer returns 0 rather than splitting a stereo frame.
    let mut tiny = [0.0f32; 1];
    assert_eq!(ring.try_read(&mut tiny), 0);

    // Reading into a 3-sample buffer reads 1 complete frame (2 samples).
    let mut odd = [0.0f32; 3];
    assert_eq!(ring.try_read(&mut odd), 2);
    assert_eq!(&odd[..2], &[1.0, -1.0]);

    // Huge requested capacity is strictly bounded.
    let bounded = SampleRing::new(usize::MAX, 2);
    assert!(bounded.capacity() <= MAX_INPUT_BUFFER_SAMPLES);
    assert_eq!(bounded.capacity() % 2, 0);
}

#[test]
fn chunk_rms_peak_handles_silence_signal_clipping_and_non_finite() {
    assert_eq!(chunk_rms_peak(&[]), (0.0, 0.0));
    assert_eq!(chunk_rms_peak(&[0.0, 0.0, 0.0]), (0.0, 0.0));

    let (rms, peak) = chunk_rms_peak(&[0.5, -0.5, 0.5, -0.5]);
    assert!((rms - 0.5).abs() < 1e-5, "rms={rms}");
    assert!((peak - 0.5).abs() < 1e-5, "peak={peak}");

    let (rms_clip, peak_clip) = chunk_rms_peak(&[2.0, -2.0]);
    assert_eq!(rms_clip, 1.0);
    assert_eq!(peak_clip, 1.0);

    let (rms_nan, peak_nan) = chunk_rms_peak(&[f32::NAN, f32::INFINITY, 0.5, 0.5]);
    assert!(rms_nan.is_finite() && rms_nan > 0.0 && rms_nan < 0.5);
    assert!((peak_nan - 0.5).abs() < 1e-5);
}

#[test]
fn decode_f32_le_into_handles_unaligned_and_trailing_bytes() {
    let mut bytes = vec![0xAAu8]; // force odd alignment offset
    bytes.extend_from_slice(&0.25f32.to_le_bytes());
    bytes.extend_from_slice(&(-0.75f32).to_le_bytes());
    bytes.extend_from_slice(&[0x01, 0x02]); // trailing partial sample

    let mut out = vec![99.0f32];
    decode_f32_le_into(&bytes[1..], &mut out);
    assert_eq!(out, vec![0.25, -0.75]);
}
