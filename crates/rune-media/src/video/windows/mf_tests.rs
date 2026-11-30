use super::{Anchor, clamp_aperture, nv12_luma_rows};
use std::time::Duration;

#[test]
fn anchor_when_handles_tiny_nonfinite_and_out_of_range_inputs_without_panicking() {
    let at = rune_core::time::now();
    let normal = Anchor { at, pos: 2.0, rate: 2.0 };
    assert_eq!(normal.when(5.0), at + Duration::from_millis(1_500));

    for rate in [1e-22, 0.0, -1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let anchor = Anchor { at, pos: 1.0, rate };
        for pos in [0.0, 2.0, -1e20, 1e20, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let _ = anchor.when(pos);
        }
    }
    let anchor = Anchor { at, pos: 1.0, rate: 1.0 };
    assert_eq!(anchor.when(f64::NAN), at);
    assert_eq!(anchor.when(f64::INFINITY), at);
    assert_eq!(anchor.when(-1e20), at);
}

#[test]
fn mf_aperture_clamps_out_of_range_offsets_without_underflow_and_preserves_even_crop() {
    // Neighbouring valid apertures stay exact.
    assert_eq!(clamp_aperture((1920, 1088), 0, 0, 1920, 1080), (0, 0, 1920, 1080));
    assert_eq!(clamp_aperture((1920, 1088), 16, 8, 1280, 720), (16, 8, 1280, 720));

    // Offsets past coded size clamp inside coded without u32 underflow.
    assert_eq!(clamp_aperture((640, 480), 2000, 3000, 640, 480), (638, 478, 2, 2));
    assert_eq!(clamp_aperture((641, 481), 640, 480, 1, 1), (638, 478, 2, 2));
    assert_eq!(clamp_aperture((2, 2), i16::MAX, i16::MAX, i32::MAX, i32::MAX), (0, 0, 2, 2));
    assert_eq!(clamp_aperture((640, 480), -12, -8, 320, 240), (0, 0, 320, 240));
    assert_eq!(clamp_aperture((640, 480), 0, 0, 0, 480), (0, 0, 640, 480));
}

#[test]
fn mf_nv12_luma_rows_checks_pitch_and_buffer_length_before_raw_slice_reads() {
    // Valid 1080-row and 1088-row NV12 buffers pass with exact luma row counts.
    assert_eq!(
        nv12_luma_rows(1920, 1920 * 1080 * 3 / 2, 1088, (0, 0, 1920, 1080)),
        Some(1080)
    );
    assert_eq!(
        nv12_luma_rows(1920, 1920 * 1088 * 3 / 2, 1088, (0, 0, 1920, 1080)),
        Some(1088)
    );

    // Truncated buffer (missing chroma or smaller than crop) is rejected.
    assert_eq!(nv12_luma_rows(640, 640 * 480, 480, (0, 0, 640, 480)), None);
    assert_eq!(nv12_luma_rows(640, 128, 480, (0, 0, 640, 480)), None);

    // Crop wider than pitch, odd crop, or non-positive pitch is rejected.
    assert_eq!(nv12_luma_rows(320, 1_000_000, 480, (0, 0, 640, 480)), None);
    assert_eq!(nv12_luma_rows(640, 1_000_000, 480, (322, 0, 320, 480)), None);
    assert_eq!(nv12_luma_rows(0, 1_000_000, 480, (0, 0, 640, 480)), None);
    assert_eq!(nv12_luma_rows(-640, 1_000_000, 480, (0, 0, 640, 480)), None);
}
