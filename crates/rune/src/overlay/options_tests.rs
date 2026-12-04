use super::*;

#[test]
fn a_frame_takes_the_scale_of_the_display_holding_most_of_it() {
    // A 2x laptop with a 1x monitor to its right, in one global space.
    let displays = [([0.0, 0.0, 1512.0, 982.0], 2.0), ([1512.0, 0.0, 1920.0, 1080.0], 1.0)];
    assert_eq!(scale_under([100.0, 100.0, 400.0, 300.0], &displays), Some(2.0));
    assert_eq!(scale_under([1400.0, 100.0, 400.0, 300.0], &displays), Some(1.0), "mostly on the monitor");
    assert_eq!(scale_under([1400.0, 100.0, 200.0, 300.0], &displays), Some(2.0), "mostly on the laptop");
    assert_eq!(scale_under([-900.0, 0.0, 400.0, 300.0], &displays), None, "on no display");
}

#[test]
fn display_selection_handles_negative_origins_shared_edges_and_disconnects() {
    // Native pixels, so a 2x display can have a larger rectangle than the primary.
    let bounds = [[-3840.0, -200.0, 0.0, 1960.0], [0.0, 0.0, 1920.0, 1080.0]];
    assert_eq!(choose_display(&bounds, Some(1), None, Some((-100.0, 0.0))), Some(0));
    assert_eq!(choose_display(&bounds, Some(1), None, Some((0.0, 0.0))), Some(1));
    assert_eq!(choose_display(&bounds, Some(1), Some(0), None), Some(0));
    assert_eq!(choose_display(&bounds, Some(1), Some(4), None), Some(1));
    assert_eq!(choose_display(&bounds, None, None, None), Some(0));
    assert_eq!(choose_display(&[], None, None, None), None);
}

#[test]
fn edge_and_rect_use_display_local_points() {
    let at = crate::overlay::Placement { size: (300.0, 80.0), edge: ScreenEdge::Bottom, margin: 24.0, align: Align::End, inset: 12.0 };
    assert_eq!(local_rect(at, None, (960.0, 540.0)), [648.0, 436.0, 300.0, 80.0]);
    assert_eq!(local_rect(at, Some(OverlayPlacement::FullScreen), (960.0, 540.0)), [0.0, 0.0, 960.0, 540.0]);
    assert_eq!(local_rect(at, Some(OverlayPlacement::Rect { x: -10.0, y: 20.0, width: 100.0, height: 50.0 }), (960.0, 540.0)), [-10.0, 20.0, 100.0, 50.0]);
    // A 2x display left of primary: scale local offsets, never the desktop origin.
    let r = local_rect(at, None, (960.0, 540.0));
    assert_eq!((-1920 + (r[0] * 2.0) as i32, -100 + (r[1] * 2.0) as i32), (-624, 772));
}

#[test]
fn overlay_options_default_enables_stall_release_and_allows_opt_out() {
    let default = OverlayOptions::default();
    assert!(default.release_keys_on_stall);
    let exclusive = OverlayOptions { keys: KeyPolicy::Exclusive, ..Default::default() };
    assert!(exclusive.release_keys_on_stall);
    let opted_out = OverlayOptions {
        keys: KeyPolicy::Exclusive,
        release_keys_on_stall: false,
        ..Default::default()
    };
    assert!(!opted_out.release_keys_on_stall);
}
