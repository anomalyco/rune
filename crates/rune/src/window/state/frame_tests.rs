use super::*;
use crate::ResizeAnchor;

#[test]
fn a_scale_change_keeps_the_logical_size() {
    // 980 x 760 points, dragged from a 150% laptop to a 100% display and back.
    assert_eq!(rescaled((1470, 1140), 1.5, 1.0), (980, 760));
    assert_eq!(rescaled((980, 760), 1.0, 1.5), (1470, 1140));
    // Odd scales round to the nearest pixel, and a round trip lands where it began.
    assert_eq!(rescaled((1225, 950), 1.25, 1.75), (1715, 1330));
    assert_eq!(rescaled(rescaled((1225, 950), 1.25, 1.75), 1.75, 1.25), (1225, 950));
    assert_eq!(rescaled((1001, 777), 1.0, 1.25), (1251, 971));
}

#[test]
fn a_maximized_or_fullscreen_scale_change_keeps_its_size() {
    // Normal window rescales from old DPI to new DPI.
    assert_eq!(scale_change_size((1470, 1140), 1.5, 1.0, false, false), (980, 760));
    assert_eq!(scale_change_size((980, 760), 1.0, 1.5, false, false), (1470, 1140));
    // Maximised window moved from 200% to 100% and back already carries the target monitor's size.
    assert_eq!(scale_change_size((2560, 1392), 2.0, 1.0, true, false), (2560, 1392));
    assert_eq!(scale_change_size((3840, 2064), 1.0, 2.0, true, false), (3840, 2064));
    // Full-screen window is also not resized by winit on WM_DPICHANGED.
    assert_eq!(scale_change_size((2560, 1440), 2.0, 1.0, false, true), (2560, 1440));
    assert_eq!(scale_change_size((2560, 1440), 1.0, 1.5, true, true), (2560, 1440));
}

const SCREEN: [f32; 4] = [0.0, 33.0, 1728.0, 1084.0];
const NO_MIN: (f32, f32) = (0.0, 0.0);

#[test]
fn a_resize_keeps_the_top_edge_and_stays_on_screen() {
    let window = [100.0, 200.0, 400.0, 432.0];
    assert_eq!(target(window, Some((400.0, 632.0)), NO_MIN, false, SCREEN, ResizeAnchor::TopLeft, None), [100.0, 200.0, 400.0, 632.0]);
    // Growing past the bottom of the screen lifts the window just enough.
    assert_eq!(target(window, Some((400.0, 1000.0)), NO_MIN, false, SCREEN, ResizeAnchor::TopLeft, None), [100.0, 117.0, 400.0, 1000.0]);
    // Taller than the screen: height clamps to the usable height and top pins to the visible top.
    assert_eq!(target(window, Some((400.0, 2000.0)), NO_MIN, false, SCREEN, ResizeAnchor::TopLeft, None), [100.0, 33.0, 400.0, 1084.0]);
}

#[test]
fn bottom_anchor_keeps_bottom_edge_fixed_when_growing_and_shrinking() {
    let window = [100.0, 700.0, 400.0, 300.0]; // bottom = 1000.0
    // Growing moves the top upward while bottom stays at 1000.0.
    assert_eq!(target(window, Some((400.0, 500.0)), NO_MIN, false, SCREEN, ResizeAnchor::Bottom, None), [100.0, 500.0, 400.0, 500.0]);
    assert_eq!(target(window, Some((400.0, 500.0)), NO_MIN, false, SCREEN, ResizeAnchor::BottomLeft, None), [100.0, 500.0, 400.0, 500.0]);
    assert_eq!(target(window, Some((400.0, 500.0)), NO_MIN, false, SCREEN, ResizeAnchor::BottomRight, None), [100.0, 500.0, 400.0, 500.0]);
    // Shrinking moves the top downward while bottom stays at 1000.0.
    assert_eq!(target(window, Some((400.0, 120.0)), NO_MIN, false, SCREEN, ResizeAnchor::Bottom, None), [100.0, 880.0, 400.0, 120.0]);
    // Growing past the visible top clamps top to SCREEN[1] (33.0) without moving above the menu bar.
    assert_eq!(target(window, Some((400.0, 1050.0)), NO_MIN, false, SCREEN, ResizeAnchor::Bottom, None), [100.0, 33.0, 400.0, 1050.0]);
    // Taller than the screen: height clamps to usable height (1084) so the whole window stays inside SCREEN.
    assert_eq!(target(window, Some((400.0, 2000.0)), NO_MIN, false, SCREEN, ResizeAnchor::Bottom, None), [100.0, 33.0, 400.0, 1084.0]);
}

#[test]
fn all_nine_resize_anchors_pin_their_edges_or_centers() {
    let window = [400.0, 400.0, 200.0, 100.0]; // right=600, bottom=500, center=(500, 450)
    let next = Some((300.0, 200.0));
    assert_eq!(target(window, next, NO_MIN, false, SCREEN, ResizeAnchor::TopLeft, None), [400.0, 400.0, 300.0, 200.0]);
    assert_eq!(target(window, next, NO_MIN, false, SCREEN, ResizeAnchor::Top, None), [350.0, 400.0, 300.0, 200.0]);
    assert_eq!(target(window, next, NO_MIN, false, SCREEN, ResizeAnchor::TopRight, None), [300.0, 400.0, 300.0, 200.0]);
    assert_eq!(target(window, next, NO_MIN, false, SCREEN, ResizeAnchor::Left, None), [400.0, 350.0, 300.0, 200.0]);
    assert_eq!(target(window, next, NO_MIN, false, SCREEN, ResizeAnchor::Center, None), [350.0, 350.0, 300.0, 200.0]);
    assert_eq!(target(window, next, NO_MIN, false, SCREEN, ResizeAnchor::Right, None), [300.0, 350.0, 300.0, 200.0]);
    assert_eq!(target(window, next, NO_MIN, false, SCREEN, ResizeAnchor::BottomLeft, None), [400.0, 300.0, 300.0, 200.0]);
    assert_eq!(target(window, next, NO_MIN, false, SCREEN, ResizeAnchor::Bottom, None), [350.0, 300.0, 300.0, 200.0]);
    assert_eq!(target(window, next, NO_MIN, false, SCREEN, ResizeAnchor::BottomRight, None), [300.0, 300.0, 300.0, 200.0]);
    // Right-anchored wider than screen clamps width to usable width (1728.0) and lands flush at x = 0.0.
    assert_eq!(target(window, Some((2000.0, 100.0)), NO_MIN, false, SCREEN, ResizeAnchor::TopRight, None), [0.0, 400.0, 1728.0, 100.0]);
}

#[test]
fn oversized_resize_clamps_width_height_and_position_to_usable_area() {
    // 1512x982 display with a 38-pt menu bar at top and 70-pt Dock at bottom -> usable [0, 38, 1512, 874].
    let usable = [0.0, 38.0, 1512.0, 874.0];
    let window = [300.0, 200.0, 600.0, 400.0];
    // Oversized height (issue #2830 repro): height clamps to 874 and top pins to 38 (below menu bar).
    assert_eq!(target(window, Some((900.0, 1400.0)), (320.0, 240.0), false, usable, ResizeAnchor::TopLeft, None), [300.0, 38.0, 900.0, 874.0]);
    // Oversized width: width clamps to 1512 and left pins to 0.
    assert_eq!(target(window, Some((2000.0, 500.0)), (320.0, 240.0), false, usable, ResizeAnchor::TopLeft, None), [0.0, 200.0, 1512.0, 500.0]);
    // Both axes oversized + centered: fills the exact usable area.
    assert_eq!(target(window, Some((2000.0, 1400.0)), (320.0, 240.0), true, usable, ResizeAnchor::Center, None), [0.0, 38.0, 1512.0, 874.0]);
    // Left-docked inset (64 pt left, 38 pt top) shifts the origin when clamping an oversized frame.
    let left_dock = [64.0, 38.0, 1448.0, 944.0];
    let on_left_dock = [200.0, 100.0, 500.0, 400.0];
    assert_eq!(target(on_left_dock, Some((1800.0, 1200.0)), (320.0, 240.0), false, left_dock, ResizeAnchor::TopLeft, None), [64.0, 38.0, 1448.0, 944.0]);
}

#[test]
fn clamping_respects_min_size_when_usable_area_is_smaller() {
    let small_usable = [0.0, 38.0, 500.0, 400.0];
    let window = [50.0, 80.0, 400.0, 300.0];
    let min_outer = (600.0, 520.0);
    // Clamps down to min_outer, never smaller than min_outer.
    assert_eq!(target(window, Some((900.0, 900.0)), min_outer, false, small_usable, ResizeAnchor::TopLeft, None), [0.0, 38.0, 600.0, 520.0]);
    // Bottom-anchored still pins the bottom edge to usable bottom (38 + 400 = 438) when min_outer > usable.
    assert_eq!(target(window, Some((900.0, 900.0)), min_outer, false, small_usable, ResizeAnchor::Bottom, None), [0.0, 438.0 - 520.0, 600.0, 520.0]);
    // Right-anchored still pins the right edge to usable right (500) when min_outer > usable.
    assert_eq!(target(window, Some((900.0, 900.0)), min_outer, false, small_usable, ResizeAnchor::TopRight, None), [500.0 - 600.0, 38.0, 600.0, 520.0]);
    // Center-only (outer = None) never alters the window's size even if larger than usable.
    let big_window = [10.0, 50.0, 700.0, 600.0];
    assert_eq!(target(big_window, None, NO_MIN, true, small_usable, ResizeAnchor::TopLeft, None)[2..4], [700.0, 600.0]);
    // Degenerate zero-sized usable area leaves requested dimensions untouched.
    assert_eq!(clamp_outer_to_visible((900.0, 700.0), (320.0, 240.0), (0.0, 0.0), None), (900.0, 700.0));
}

#[test]
fn a_window_already_off_screen_is_not_pulled_back() {
    let window = [-200.0, 900.0, 400.0, 400.0];
    // Shrinking leaves it where the user put it.
    assert_eq!(target(window, Some((400.0, 300.0)), NO_MIN, false, SCREEN, ResizeAnchor::TopLeft, None), [-200.0, 900.0, 400.0, 300.0]);
    // Growing may go no further off than it already was.
    assert_eq!(target(window, Some((400.0, 600.0)), NO_MIN, false, SCREEN, ResizeAnchor::TopLeft, None), [-200.0, 700.0, 400.0, 600.0]);
    // Bottom-anchored off-screen window preserves its existing bottom edge (1300.0).
    assert_eq!(target(window, Some((400.0, 300.0)), NO_MIN, false, SCREEN, ResizeAnchor::Bottom, None), [-200.0, 1000.0, 400.0, 300.0]);
    assert_eq!(target(window, Some((400.0, 600.0)), NO_MIN, false, SCREEN, ResizeAnchor::Bottom, None), [-200.0, 700.0, 400.0, 600.0]);
}

#[test]
fn centring_matches_appkit_regardless_of_resize_anchor() {
    // Measured from NSWindow.center on a 1728 x 1084 visible frame: a quarter of the spare
    // height above, three quarters below.
    for anchor in [ResizeAnchor::TopLeft, ResizeAnchor::Bottom, ResizeAnchor::BottomRight, ResizeAnchor::Center] {
        assert_eq!(target([0.0, 0.0, 400.0, 100.0], Some((400.0, 332.0)), NO_MIN, true, [0.0, 0.0, 1728.0, 1084.0], anchor, None), [664.0, 188.0, 400.0, 332.0]);
        assert_eq!(target([0.0, 0.0, 400.0, 100.0], Some((300.0, 932.0)), NO_MIN, true, [0.0, 0.0, 1728.0, 1084.0], anchor, None), [714.0, 38.0, 300.0, 932.0]);
        assert_eq!(target([5.0, 5.0, 800.0, 132.0], None, NO_MIN, true, SCREEN, anchor, None), [464.0, 33.0 + 238.0, 800.0, 132.0]);
    }
}

#[test]
fn snap_anchored_eliminates_one_pixel_jitter_on_pinned_edges_across_spring_animation() {
    // At scale 2.0, 650.25 + 349.75 == 1000.0 exactly, yet naive snap rounds both half-pixels up
    // (650.5 + 350.0 = 1000.5). snap_anchored must keep bottom == 1000.0 and right == 500.0.
    let naive = snap([100.25, 650.25, 399.75, 349.75], 2.0);
    assert_eq!(naive[1] + naive[3], 1000.5, "naive snap jitters bottom edge by 1 device pixel");

    let bottom = snap_anchored([100.25, 650.25, 399.75, 349.75], 2.0, ResizeAnchor::Bottom);
    assert_eq!(bottom[1] + bottom[3], 1000.0, "Bottom anchor keeps bottom pixel exact");

    let br = snap_anchored([100.25, 650.25, 399.75, 349.75], 2.0, ResizeAnchor::BottomRight);
    assert_eq!(br[0] + br[2], 500.0, "BottomRight anchor keeps right pixel exact");
    assert_eq!(br[1] + br[3], 1000.0, "BottomRight anchor keeps bottom pixel exact");

    // Walk an entire spring resize + mid-flight retarget at 120 Hz on 1x, 1.5x, and 2x displays:
    // the bottom edge must never drift by even a subpixel on any frame.
    let spring = Some(Spring::new(0.3, 0.0));
    for scale in [1.0f32, 1.5, 2.0] {
        let from = snap_anchored([100.0, 700.0, 400.0, 300.0], scale, ResizeAnchor::Bottom);
        let to1 = snap_anchored(target(from, Some((400.0, 520.0)), NO_MIN, false, SCREEN, ResizeAnchor::Bottom, None), scale, ResizeAnchor::Bottom);
        let anim1 = FrameAnim::retarget(None, spring, 0.0, from, to1);
        for step in 0..12 {
            let rect = snap_anchored(anim1.sample(step as f64 / 120.0).0, scale, ResizeAnchor::Bottom);
            assert!(((rect[1] + rect[3]) - 1000.0).abs() < 1e-4, "scale {scale} step {step}: {rect:?}");
        }
        // Retarget mid-flight to a shorter height (simulating fast typing in a launcher).
        let to2 = snap_anchored(target(anim1.to, Some((400.0, 180.0)), NO_MIN, false, SCREEN, ResizeAnchor::Bottom, None), scale, ResizeAnchor::Bottom);
        let anim2 = FrameAnim::retarget(Some(&anim1), spring, 0.1, [0.0; 4], to2);
        for step in 12..140 {
            let rect = snap_anchored(anim2.sample(step as f64 / 120.0).0, scale, ResizeAnchor::Bottom);
            assert!(((rect[1] + rect[3]) - 1000.0).abs() < 1e-4, "scale {scale} retarget step {step}: {rect:?}");
        }
    }
}

#[test]
fn the_spring_lands_on_the_target_and_retargets_with_its_speed() {
    let spring = Some(Spring::new(0.3, 0.0));
    let anim = FrameAnim::new(spring, 1.0, [0.0, 0.0, 400.0, 400.0], [0.0; 4], [0.0, 0.0, 400.0, 600.0]);
    let (mid, v) = anim.sample(1.1);
    assert!(mid[3] > 400.0 && mid[3] < 600.0 && v[3] > 0.0, "{mid:?} {v:?}");
    assert_eq!(mid[0..3], [0.0, 0.0, 400.0]);
    assert!(!anim.done(1.1));
    assert!(anim.done(2.0));
    assert_eq!(anim.sample(2.0).0, anim.to);
    let back = FrameAnim::retarget(Some(&anim), spring, 1.1, [9.0; 4], [0.0, 0.0, 400.0, 400.0]);
    assert_eq!(back.sample(1.1).0, mid);
    assert!(back.sample(1.11).0[3] > mid[3], "keeps moving the way it was going for a moment");
    let jump = FrameAnim::retarget(Some(&anim), None, 1.1, [9.0; 4], [1.0; 4]);
    assert!(jump.done(1.1));
    assert_eq!(jump.sample(1.1).0, [1.0; 4]);
}

#[test]
fn a_drag_mid_flight_keeps_the_new_origin_and_the_size_carries_on() {
    let spring = Some(Spring::new(0.3, 0.0));
    let mut anim = FrameAnim::new(spring, 0.0, [10.0, 20.0, 400.0, 400.0], [0.0; 4], [10.0, 20.0, 400.0, 600.0]);
    let before = anim.sample(0.1).0;
    anim.shift(50.0, -5.0);
    let after = anim.sample(0.1).0;
    assert_eq!(after, [before[0] + 50.0, before[1] - 5.0, before[2], before[3]]);
    assert_eq!(anim.to, [60.0, 15.0, 400.0, 600.0]);
}

#[test]
fn requested_sizes_stay_inside_the_window_limits() {
    assert_eq!(clamp_size((300.0, 900.0), (420.0, 0.0), Some((800.0, 700.0))), (420.0, 700.0));
    assert_eq!(clamp_size((500.0, 100.0), (420.0, 200.0), None), (500.0, 200.0));
}

#[test]
fn later_sizes_win_and_centring_sticks() {
    let a = FrameRequest { origin: None, size: Some((1.0, 2.0)), animate: true, spring: None, center: true, resize_drag: None, automatic: false };
    let b = FrameRequest { origin: None, size: Some((3.0, 4.0)), animate: false, spring: None, center: false, resize_drag: None, automatic: false };
    assert_eq!(a.merge(b), FrameRequest { origin: None, size: Some((3.0, 4.0)), animate: false, spring: None, center: true, resize_drag: None, automatic: false });
    assert_eq!(b.merge(FrameRequest { center: true, ..Default::default() }), FrameRequest { center: true, ..b });
}

#[test]
fn resize_drag_merges_with_size_and_center_and_later_edge_wins() {
    let resize = FrameRequest { resize_drag: Some(crate::ResizeEdge::SouthEast), ..Default::default() };
    let sized = FrameRequest { size: Some((500.0, 400.0)), animate: true, center: true, ..Default::default() };
    assert_eq!(resize.merge(sized), FrameRequest { resize_drag: Some(crate::ResizeEdge::SouthEast), ..sized });
    assert_eq!(sized.merge(resize), FrameRequest { resize_drag: Some(crate::ResizeEdge::SouthEast), ..sized });
    let newer = FrameRequest { resize_drag: Some(crate::ResizeEdge::NorthWest), ..Default::default() };
    assert_eq!(resize.merge(newer).resize_drag, Some(crate::ResizeEdge::NorthWest));
}

#[test]
fn aspect_ratio_clamp_scales_portrait_overflow_proportionally_for_issue_3091() {
    // Issue #3091 exact repro: 9:19.5 window requesting 900x1950 on a 1728x1084 usable area.
    let aspect = Some(AspectConstraint { ratio: (9.0, 19.5), chrome: (0.0, 0.0) });
    let (w, h) = clamp_outer_to_visible((900.0, 1950.0), NO_MIN, (1728.0, 1084.0), aspect);
    let expected_w = (1084.0_f64 * 9.0 / 19.5) as f32;
    assert_eq!(h, 1084.0);
    assert!((w - expected_w).abs() < 1e-3, "expected ~500.31, got {w}");
    assert!(((w / h) - (9.0 / 19.5)).abs() < 1e-5, "ratio drift: {w}/{h}");

    // Through target(): fits inside SCREEN [0, 33, 1728, 1084] with top pinned to 33.
    let window = [200.0, 100.0, 360.0, 780.0];
    let rect = target(window, Some((900.0, 1950.0)), NO_MIN, false, SCREEN, ResizeAnchor::TopLeft, aspect);
    assert_eq!(rect[1], 33.0);
    assert_eq!(rect[3], 1084.0);
    assert!((rect[2] - expected_w).abs() < 1e-3);
    assert!(rect[0] >= SCREEN[0] && rect[0] + rect[2] <= SCREEN[0] + SCREEN[2]);
    assert!(rect[1] >= SCREEN[1] && rect[1] + rect[3] <= SCREEN[1] + SCREEN[3]);

    // Centered: lands horizontally centred on SCREEN at the exact scaled size.
    let centered = target(window, Some((900.0, 1950.0)), NO_MIN, true, SCREEN, ResizeAnchor::TopLeft, aspect);
    assert_eq!(centered[1], 33.0);
    assert_eq!(centered[3], 1084.0);
    assert!((centered[2] - expected_w).abs() < 1e-3);
    assert_eq!(centered[0], ((1728.0 - centered[2]) / 2.0).floor());
}

#[test]
fn aspect_ratio_clamp_handles_landscape_and_both_axes_overflow() {
    // Landscape width overflow: 16:9 requesting 2400x1350 in 1728x1084 -> 1728x972.
    let wide = Some(AspectConstraint { ratio: (16.0, 9.0), chrome: (0.0, 0.0) });
    let (w, h) = clamp_outer_to_visible((2400.0, 1350.0), (320.0, 240.0), (1728.0, 1084.0), wide);
    assert_eq!((w, h), (1728.0, 972.0));

    // Both axes overflow, width-limited: 16:9 requesting 3200x1800 in 1200x900 -> 1200x675.
    let (w, h) = clamp_outer_to_visible((3200.0, 1800.0), (320.0, 240.0), (1200.0, 900.0), wide);
    assert_eq!((w, h), (1200.0, 675.0));

    // Both axes overflow, height-limited: 9:19.5 requesting 1800x3900 in 1200x900 -> ~415.38x900.
    let tall = Some(AspectConstraint { ratio: (9.0, 19.5), chrome: (0.0, 0.0) });
    let (w, h) = clamp_outer_to_visible((1800.0, 3900.0), (200.0, 200.0), (1200.0, 900.0), tall);
    let expected_w = (900.0_f64 * 9.0 / 19.5) as f32;
    assert_eq!(h, 900.0);
    assert!((w - expected_w).abs() < 1e-3);
    assert!(((w / h) - (9.0 / 19.5)).abs() < 1e-5);
}

#[test]
fn aspect_ratio_clamp_preserves_content_ratio_with_chrome_delta() {
    // macOS standard 28pt titlebar: content 900x1950 -> outer 900x1978 into 1728x1084.
    // Available content height = 1084 - 28 = 1056; content width = 1056 * 9 / 19.5 ~= 487.38.
    let mac = Some(AspectConstraint { ratio: (9.0, 19.5), chrome: (0.0, 28.0) });
    let (ow, oh) = clamp_outer_to_visible((900.0, 1978.0), (200.0, 228.0), (1728.0, 1084.0), mac);
    assert_eq!(oh, 1084.0);
    let (cw, ch) = (ow, oh - 28.0);
    assert_eq!(ch, 1056.0);
    assert!(((cw / ch) - (9.0 / 19.5)).abs() < 1e-5, "content ratio drift: {cw}/{ch}");

    // Win32 standard frame (16px horizontal, 39px vertical): 16:9 content 3200x1800 in 1200x900.
    // Available content = 1184x861 -> width-limited content 1184x666 -> outer 1200x705.
    let win = Some(AspectConstraint { ratio: (16.0, 9.0), chrome: (16.0, 39.0) });
    let (ow, oh) = clamp_outer_to_visible((3216.0, 1839.0), (336.0, 279.0), (1200.0, 900.0), win);
    assert_eq!((ow, oh), (1200.0, 705.0));
    assert!((((ow - 16.0) / (oh - 39.0)) - (16.0 / 9.0)).abs() < 1e-5);
}

#[test]
fn aspect_ratio_clamp_never_violates_min_size_and_leaves_fitting_or_unconstrained_requests_alone() {
    let aspect = Some(AspectConstraint { ratio: (9.0, 19.5), chrome: (0.0, 0.0) });

    // Compatible min_size: scaled size (500.31x1084) stays above min (200x200) and keeps ratio.
    let (w, h) = clamp_outer_to_visible((900.0, 1950.0), (200.0, 200.0), (1728.0, 1084.0), aspect);
    assert!(w >= 200.0 && h >= 200.0 && w <= 1728.0 && h <= 1084.0);
    assert!(((w / h) - (9.0 / 19.5)).abs() < 1e-5);

    // Incompatible min_size: 9:19.5 at h=1084 wants w=500.31 < min_w=600. Floor wins so min_size
    // is never violated and the window still fits inside 1728x1084.
    let (w, h) = clamp_outer_to_visible((900.0, 1950.0), (600.0, 600.0), (1728.0, 1084.0), aspect);
    assert_eq!((w, h), (600.0, 1084.0));

    // Usable area smaller than min_outer: clamps down to min_outer without shrinking past it.
    let (w, h) = clamp_outer_to_visible((900.0, 1950.0), (600.0, 520.0), (500.0, 400.0), aspect);
    assert_eq!((w, h), (600.0, 520.0));

    // Request already fits inside usable area: returned untouched.
    assert_eq!(clamp_outer_to_visible((360.0, 780.0), (200.0, 200.0), (1728.0, 1084.0), aspect), (360.0, 780.0));

    // Degenerate zero usable area: untouched.
    assert_eq!(clamp_outer_to_visible((900.0, 1950.0), (200.0, 200.0), (0.0, 0.0), aspect), (900.0, 1950.0));

    // None and invalid ratios preserve the per-axis clamp.
    assert_eq!(clamp_outer_to_visible((900.0, 1950.0), NO_MIN, (1728.0, 1084.0), None), (900.0, 1084.0));
    for bad in [(0.0, 19.5), (-9.0, 19.5), (f32::NAN, 1.0), (f32::INFINITY, 1.0)] {
        let invalid = Some(AspectConstraint { ratio: bad, chrome: (0.0, 0.0) });
        assert_eq!(clamp_outer_to_visible((900.0, 1950.0), NO_MIN, (1728.0, 1084.0), invalid), (900.0, 1084.0));
    }
}

#[test]
fn clamp_size_with_aspect_scales_against_max_size_without_violating_min() {
    let (w, h) = clamp_size_with_aspect((900.0, 1950.0), (200.0, 200.0), Some((1728.0, 1084.0)), Some((9.0, 19.5)));
    assert_eq!(h, 1084.0);
    assert!(((w / h) - (9.0 / 19.5)).abs() < 1e-5);
    // Without aspect ratio, per-axis clamping is unchanged.
    assert_eq!(clamp_size_with_aspect((900.0, 1950.0), (200.0, 200.0), Some((1728.0, 1084.0)), None), (900.0, 1084.0));
}

#[test]
fn sanitize_frame_accepts_negative_origins_and_rejects_invalid_inputs() {
    assert_eq!(sanitize_frame([100.0, 200.0, 400.0, 300.0]), Some([100.0, 200.0, 400.0, 300.0]));
    assert_eq!(sanitize_frame([-1920.5, -420.25, 800.0, 600.0]), Some([-1920.5, -420.25, 800.0, 600.0]));
    for bad in [
        [f32::NAN, 0.0, 400.0, 300.0],
        [0.0, f32::INFINITY, 400.0, 300.0],
        [0.0, 0.0, 0.0, 300.0],
        [0.0, 0.0, 400.0, -10.0],
        [0.0, 0.0, f32::NAN, 300.0],
        [0.0, 0.0, 400.0, f32::NEG_INFINITY],
    ] {
        assert_eq!(sanitize_frame(bad), None, "expected {bad:?} to be rejected");
    }
}

#[test]
fn sanitize_spring_and_resolvers_handle_none_instant_and_reduced_motion() {
    assert_eq!(sanitize_spring(Spring::NONE), None);
    assert_eq!(sanitize_spring(Spring { duration: 0.0, bounce: 0.0 }), None);
    assert_eq!(sanitize_spring(Spring { duration: -0.2, bounce: 0.0 }), None);
    assert_eq!(sanitize_spring(Spring { duration: f32::NAN, bounce: 0.0 }), None);
    assert_eq!(sanitize_spring(Spring { duration: 1e4, bounce: 0.0 }), None);
    assert_eq!(sanitize_spring(Spring { duration: 0.4, bounce: 1.0 }), None);
    assert_eq!(sanitize_spring(Spring { duration: 0.4, bounce: -1.0 }), None);
    let custom = Spring::new(0.35, 0.15);
    assert_eq!(sanitize_spring(custom), Some(custom));

    let tx_req = FrameRequest { origin: Some((10.0, 20.0)), size: Some((300.0, 200.0)), animate: true, ..Default::default() };
    assert_eq!(tx_req.resolve_tx_spring(false, false, None), Some(crate::tok::motion::DEFAULT));
    assert_eq!(tx_req.resolve_tx_spring(false, false, Some(custom)), Some(custom));
    assert_eq!(tx_req.resolve_tx_spring(false, false, Some(Spring::NONE)), None);
    assert_eq!(tx_req.resolve_tx_spring(true, false, Some(custom)), None);
    assert_eq!(tx_req.resolve_tx_spring(false, true, Some(custom)), None);

    let handle_custom = FrameRequest { origin: Some((10.0, 20.0)), size: Some((300.0, 200.0)), animate: true, spring: Some(custom), ..Default::default() };
    assert_eq!(handle_custom.resolve_handle_spring(false), Some(custom));
    assert_eq!(handle_custom.resolve_handle_spring(true), None);

    let handle_default = FrameRequest { size: Some((300.0, 200.0)), animate: true, ..Default::default() };
    assert_eq!(handle_default.resolve_handle_spring(false), Some(crate::tok::motion::DEFAULT));
    assert_eq!(handle_default.resolve_handle_spring(true), None);

    let handle_jump = FrameRequest { origin: Some((10.0, 20.0)), size: Some((300.0, 200.0)), animate: false, ..Default::default() };
    assert_eq!(handle_jump.resolve_handle_spring(false), None);
}

#[test]
fn frame_request_merge_resolves_origin_center_and_automatic_flags() {
    let centered = FrameRequest { size: Some((400.0, 300.0)), animate: true, center: true, ..Default::default() };
    let placed = FrameRequest { origin: Some((700.0, 400.0)), size: Some((800.0, 600.0)), animate: true, ..Default::default() };
    let after_place = centered.merge(placed);
    assert_eq!(after_place.origin, Some((700.0, 400.0)));
    assert_eq!(after_place.size, Some((800.0, 600.0)));
    assert!(!after_place.center, "explicit origin clears earlier center");
    assert!(after_place.notifies());

    let recentered = after_place.merge(FrameRequest { center: true, ..Default::default() });
    assert_eq!(recentered.origin, None, "later center clears earlier origin");
    assert!(recentered.center);
    assert_eq!(recentered.size, Some((800.0, 600.0)));
    assert!(recentered.animate);

    let resized = after_place.merge(FrameRequest { size: Some((500.0, 350.0)), animate: false, ..Default::default() });
    assert_eq!(resized.origin, Some((700.0, 400.0)));
    assert_eq!(resized.size, Some((500.0, 350.0)));
    assert!(!resized.animate);

    let auto_fit = FrameRequest { size: Some((400.0, 240.0)), animate: true, automatic: true, ..Default::default() };
    assert!(auto_fit.has_frame_change());
    assert!(!auto_fit.notifies(), "automatic fit_content_height does not notify on_frame_landed");
    assert!(auto_fit.merge(placed).notifies(), "explicit request overrides automatic flag");
    assert!(placed.merge(auto_fit).notifies(), "automatic fit in same commit keeps explicit notification");
    assert!(!auto_fit.merge(auto_fit).notifies(), "two automatic fits stay silent");

    let drag_only = FrameRequest { resize_drag: Some(crate::ResizeEdge::SouthEast), ..Default::default() };
    assert!(!drag_only.has_frame_change());
    assert!(!drag_only.notifies());
    assert!(!drag_only.merge(auto_fit).notifies());
}

#[test]
fn target_with_origin_clamps_to_usable_area_and_bypasses_resize_anchor() {
    let current = [100.0, 100.0, 400.0, 300.0];
    // Exact in-bounds move + resize bypasses BottomRight anchor.
    assert_eq!(
        target_with_origin(current, Some((700.0, 400.0)), Some((800.0, 600.0)), NO_MIN, false, SCREEN, ResizeAnchor::BottomRight, None),
        [700.0, 400.0, 800.0, 600.0],
    );
    // Overflow right/bottom clamps inside SCREEN [0, 33, 1728, 1084] (bottom = 1117).
    assert_eq!(
        target_with_origin(current, Some((1500.0, 900.0)), Some((800.0, 600.0)), NO_MIN, false, SCREEN, ResizeAnchor::TopLeft, None),
        [928.0, 517.0, 800.0, 600.0],
    );
    // Overflow left/top clamps strictly to usable area even when current started off-screen.
    let offscreen = [-200.0, 10.0, 400.0, 300.0];
    assert_eq!(
        target_with_origin(offscreen, Some((-50.0, 0.0)), Some((400.0, 300.0)), NO_MIN, false, SCREEN, ResizeAnchor::TopLeft, None),
        [0.0, 33.0, 400.0, 300.0],
    );
    // Negative-origin secondary display work area preserves negative coordinates.
    let left_display = [-1920.0, 0.0, 1920.0, 1040.0];
    assert_eq!(
        target_with_origin(current, Some((-1200.0, 120.0)), Some((600.0, 400.0)), NO_MIN, false, left_display, ResizeAnchor::TopLeft, None),
        [-1200.0, 120.0, 600.0, 400.0],
    );
    // Aspect ratio is respected when oversized explicit frame clamps to usable area.
    let aspect = Some(AspectConstraint { ratio: (16.0, 9.0), chrome: (0.0, 0.0) });
    let clamped = target_with_origin(current, Some((50.0, 50.0)), Some((2400.0, 1350.0)), (320.0, 180.0), false, SCREEN, ResizeAnchor::TopLeft, aspect);
    assert_eq!(clamped, [0.0, 50.0, 1728.0, 972.0]);
}

#[test]
fn combined_move_and_resize_spring_keeps_all_four_edges_within_half_point_and_retargets_smoothly() {
    let spring = crate::tok::motion::DEFAULT;
    let from = [100.0, 100.0, 400.0, 300.0];
    let to = [700.0, 400.0, 800.0, 600.0];
    let anim = FrameAnim::retarget(None, Some(spring), 0.0, from, to).with_meta(true, true);
    assert!(anim.notify && anim.explicit_origin);
    assert!(!anim.done(0.0));

    for scale in [1.0f32, 2.0f32] {
        let max_err = 0.5 / scale + 1e-4;
        let mut landed_at = None;
        for step in 0..480 {
            let t = f64::from(step) / 120.0;
            let (raw, _) = anim.sample(t);
            let snapped = anim.snap_rect(raw, scale, ResizeAnchor::BottomRight);
            // All four edges track the single shared analytical spring within 0.5 / scale pt.
            assert!((snapped[0] - raw[0]).abs() <= max_err, "left err at t={t}, scale={scale}");
            assert!((snapped[1] - raw[1]).abs() <= max_err, "top err at t={t}, scale={scale}");
            assert!(((snapped[0] + snapped[2]) - (raw[0] + raw[2])).abs() <= max_err, "right err at t={t}, scale={scale}");
            assert!(((snapped[1] + snapped[3]) - (raw[1] + raw[3])).abs() <= max_err, "bottom err at t={t}, scale={scale}");
            if anim.done(t) {
                assert_eq!(snapped, to, "final snapped frame matches request exactly");
                landed_at = Some(t);
                break;
            }
        }
        assert!(landed_at.is_some(), "spring must settle within 2.5s at scale={scale}");
    }

    // Mid-flight retarget preserves position and non-zero velocity across all 4 components.
    let (mid_pos, mid_vel) = anim.sample(0.08);
    assert!(mid_vel.iter().all(|&v| v > 1.0), "all 4 components moving positively: {mid_vel:?}");
    let retargeted = FrameAnim::retarget(Some(&anim), Some(spring), 0.08, [0.0; 4], [200.0, 150.0, 500.0, 350.0])
        .with_meta(true, true);
    let (start_pos, start_vel) = retargeted.sample(0.08);
    for i in 0..4 {
        assert!((start_pos[i] - mid_pos[i]).abs() < 1e-3, "component {i} position discontinuity");
        assert!((start_vel[i] - mid_vel[i]).abs() < 1e-2, "component {i} velocity discontinuity");
    }
}

#[test]
fn pick_visible_area_selects_display_by_intersection_then_nearest_center() {
    let primary = ([0.0, 0.0, 1920.0, 1080.0], [0.0, 32.0, 1920.0, 1000.0]);
    let right = ([1920.0, 0.0, 2560.0, 1440.0], [1920.0, 32.0, 2560.0, 1360.0]);
    let left = ([-1920.0, 0.0, 1920.0, 1080.0], [-1920.0, 0.0, 1920.0, 1040.0]);
    let screens = [primary, right, left];

    assert_eq!(pick_visible_area([2100.0, 200.0, 600.0, 400.0], &screens), Some(right.1));
    assert_eq!(pick_visible_area([-1200.0, 100.0, 600.0, 400.0], &screens), Some(left.1));
    // Straddling primary and right with majority on right chooses right.
    assert_eq!(pick_visible_area([1800.0, 100.0, 600.0, 400.0], &screens), Some(right.1));
    // Completely off-screen far to the right chooses right by nearest center distance.
    assert_eq!(pick_visible_area([5000.0, 200.0, 400.0, 300.0], &screens), Some(right.1));
    // Empty screen list returns None cleanly.
    assert_eq!(pick_visible_area([100.0, 100.0, 400.0, 300.0], &[]), None);
}

#[test]
fn content_and_outer_inset_conversion_round_trips_titled_and_borderless_rects() {
    let content = [100.0, 100.0, 400.0, 300.0];
    let mac_titled = [0.0, 28.0, 0.0, 0.0];
    let outer_mac = outer_rect_from_insets(content, mac_titled);
    assert_eq!(outer_mac, [100.0, 72.0, 400.0, 328.0]);
    assert_eq!(content_rect_from_insets(outer_mac, mac_titled), content);

    let win_framed = [8.0, 31.0, 8.0, 8.0];
    let outer_win = outer_rect_from_insets([-500.0, -200.0, 640.0, 480.0], win_framed);
    assert_eq!(outer_win, [-508.0, -231.0, 656.0, 519.0]);
    assert_eq!(content_rect_from_insets(outer_win, win_framed), [-500.0, -200.0, 640.0, 480.0]);
}

#[test]
fn frame_spring_api_preserves_el_and_tx_size_budgets() {
    assert_eq!(std::mem::size_of::<crate::El>(), 192, "El must remain strictly 192 bytes");
    assert!(
        std::mem::size_of::<crate::Tx>() <= 400,
        "Tx must remain <= 400 bytes, got {}",
        std::mem::size_of::<crate::Tx>()
    );
}
