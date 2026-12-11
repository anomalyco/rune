use crate::native_surface::Orient;
use crate::video::{Clock, Video};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

fn fixture(name: &str) -> PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../rune/tests/fixtures")
        .join(name)
}

#[test]
fn sequential_reader_scales_to_drawn_size_and_grows_only_on_expansion() {
    let v = Video::file(fixture("rgbw.mp4"));
    let wake = rune_core::live::Wake::new(Arc::new(|| {}));

    // Draw at half natural size (32x18 vs 64x36): first frame decodes at 32x18.
    let p0 = v
        .surface()
        .pull_video(Clock::Virtual(0.0), &wake, Some((32, 18)))
        .unwrap();
    assert_eq!(v.natural_size(), Some((64, 36)));
    let f0 = v.surface().latest().expect("frame 0 pushed");
    assert_eq!(f0.size, [32, 18], "must decode capped at drawn size");
    assert!(p0.decode > Duration::ZERO, "initial open+decode reports timing");

    // Cached same frame does zero decode work.
    let p0_cached = v
        .surface()
        .pull_video(Clock::Virtual(0.0), &wake, Some((32, 18)))
        .unwrap();
    assert_eq!(p0_cached.decode, Duration::ZERO);

    // Advance while shrinking to 16x9: grow-only cap keeps 32x18 without reconfiguring.
    v.play();
    v.surface().pull_video(Clock::Virtual(0.0), &wake, Some((16, 9)));
    v.surface().pull_video(Clock::Virtual(0.3), &wake, Some((16, 9)));
    let f1 = v.surface().latest().expect("frame 1 pushed");
    assert_eq!(f1.size, [32, 18], "shrinking must keep existing decode bounds");

    // Grow to 64x36: next new frame index reconfigures to 64x36.
    v.surface().pull_video(Clock::Virtual(0.6), &wake, Some((64, 36)));
    let f2 = v.surface().latest().expect("frame 2 pushed");
    assert_eq!(f2.size, [64, 36], "growing must reconfigure from next new frame index");
}

#[test]
fn sequential_play_and_direct_seek_land_on_same_exact_pts_across_loops_and_rates() {
    let v = Video::file(fixture("rgbw.mp4"));
    let wake = rune_core::live::Wake::new(Arc::new(|| {}));
    v.play();

    // Sequential play across all 4 frames (0.0, 0.25, 0.50, 0.75).
    let mut seq_pts = Vec::new();
    for &t in &[0.0, 0.3, 0.6, 0.9] {
        v.surface().pull_video(Clock::Virtual(t), &wake, Some((64, 36)));
        seq_pts.push(v.presented_time().expect("presented PTS"));
    }
    for (got, want) in seq_pts.iter().zip([0.0, 0.25, 0.50, 0.75]) {
        assert!((got - want).abs() < 1e-2, "sequential play PTS: got {got}, want {want}");
    }

    // Direct backward seek and 2x looped wrap land on exact frames.
    v.pause();
    for &(seek_t, want) in &[(0.3, 0.25), (0.9, 0.75), (0.0, 0.0), (0.6, 0.50)] {
        v.seek(seek_t);
        v.surface().pull_video(Clock::Virtual(2.0), &wake, Some((64, 36)));
        let got = v.presented_time().expect("seek PTS");
        assert!((got - want).abs() < 1e-2, "seek({seek_t}): got {got}, want {want}");
    }

    v.set_looping(true);
    v.set_rate(2.0);
    v.play();
    v.surface().pull_video(Clock::Virtual(3.0), &wake, Some((64, 36)));
    v.surface().pull_video(Clock::Virtual(3.4), &wake, Some((64, 36)));
    // 0.6 + 2.0 * 0.4 = 1.4 -> wraps modulo 1.0 to 0.4 (frame 1, PTS 0.25).
    let looped = v.presented_time().expect("looped PTS");
    assert!((looped - 0.25).abs() < 1e-2, "looped 2x PTS: got {looped}, want 0.25");
}

#[test]
fn rotated_clip_virtual_reader_preserves_orient_and_drawn_scale() {
    let v = Video::file(fixture("quadrants-rot90.mp4"));
    let wake = rune_core::live::Wake::new(Arc::new(|| {}));
    v.surface()
        .pull_video(Clock::Virtual(0.0), &wake, Some((16, 32)));
    let frame = v.surface().latest().expect("rotated frame");
    assert_eq!(frame.orient, Orient::ROTATE_90_CW);
    assert_eq!(frame.orient.upright(frame.size), [16, 32]);
}
