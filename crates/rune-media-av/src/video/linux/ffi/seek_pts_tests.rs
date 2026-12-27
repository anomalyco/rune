use super::unclip_seek_pts;

fn approx_eq(actual: Option<f64>, expected: f64) {
    let v = actual.expect("expected Some timestamp");
    assert!((v - expected).abs() < 1e-9, "expected {expected}, got {v}");
}

#[test]
fn recovers_unclipped_cfr_frame_start_after_accurate_seek() {
    let step = Some(0.25);
    // 4 fps clip (frames at 0.0, 0.25, 0.5, 0.75) clipped to each seek target.
    approx_eq(unclip_seek_pts(Some(0.10), Some(0.15), step, Some(0.10)), 0.0);
    approx_eq(unclip_seek_pts(Some(0.30), Some(0.20), step, Some(0.30)), 0.25);
    approx_eq(unclip_seek_pts(Some(0.60), Some(0.15), step, Some(0.60)), 0.50);
    approx_eq(unclip_seek_pts(Some(0.90), Some(0.10), step, Some(0.90)), 0.75);
    // Virtual-clock mid-frame seek.
    approx_eq(unclip_seek_pts(Some(0.625), Some(0.125), step, Some(0.625)), 0.50);
    // Clamps to 0.0 when end < frame_duration.
    approx_eq(unclip_seek_pts(Some(0.05), Some(0.05), step, Some(0.05)), 0.0);
}

#[test]
fn leaves_unclipped_vfr_and_non_seek_buffers_unchanged() {
    let step = Some(0.25);
    assert_eq!(unclip_seek_pts(None, Some(0.10), step, Some(0.10)), None);
    // Exact frame boundary (full duration).
    approx_eq(unclip_seek_pts(Some(0.50), Some(0.25), step, Some(0.50)), 0.50);
    // Missing or zero buffer duration.
    approx_eq(unclip_seek_pts(Some(0.30), None, step, Some(0.30)), 0.30);
    approx_eq(unclip_seek_pts(Some(0.30), Some(0.0), step, Some(0.30)), 0.30);
    // Variable frame rate (no nominal frame duration).
    approx_eq(unclip_seek_pts(Some(0.30), Some(0.20), None, Some(0.30)), 0.30);
    // No active exact seek, or a later naturally short frame away from the seek target.
    approx_eq(unclip_seek_pts(Some(0.30), Some(0.20), step, None), 0.30);
    approx_eq(unclip_seek_pts(Some(0.75), Some(0.10), step, Some(0.10)), 0.75);
}
