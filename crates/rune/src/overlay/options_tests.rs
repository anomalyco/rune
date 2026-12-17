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

#[test]
fn display_id_from_raw_is_distinct_ordered_and_safe_in_displays() {
    use std::collections::BTreeMap;

    const PRIMARY: DisplayId = DisplayId::from_raw(1);
    const SECONDARY: DisplayId = DisplayId::from_raw(7);

    assert_eq!(PRIMARY, DisplayId::from_raw(1));
    assert_ne!(PRIMARY, SECONDARY);
    assert!(PRIMARY < SECONDARY);
    assert_eq!(DisplayId::from_raw(0).raw(), Some(0));
    assert_eq!(SECONDARY.raw(), Some(7));
    assert_eq!(DisplayId::from_raw(u64::MAX).raw(), Some(u64::MAX));
    assert_eq!(PRIMARY.native_id(), None);
    assert!(PRIMARY.monitor().is_none());
    assert_eq!(PRIMARY.synthetic_id(), Some(1));
    assert_eq!(DisplayId::from_raw(7).virtual_id(), Some(7));
    assert_eq!(DisplayId::from_raw(u64::MAX).virtual_id(), None);

    assert_eq!(DisplayTarget::Id(PRIMARY.clone()), DisplayTarget::Id(DisplayId::from_raw(1)));
    assert_ne!(DisplayTarget::Id(PRIMARY.clone()), DisplayTarget::Id(SECONDARY.clone()));

    #[allow(clippy::mutable_key_type)]
    let mut routes = BTreeMap::new();
    routes.insert(PRIMARY.clone(), "left");
    routes.insert(SECONDARY.clone(), "right");
    assert_eq!(routes.get(&DisplayId::from_raw(1)), Some(&"left"));
    assert_eq!(routes.get(&DisplayId::from_raw(7)), Some(&"right"));
    assert_eq!(routes.get(&DisplayId::from_raw(99)), None);

    let synthetic_display = crate::Display {
        id: Some(SECONDARY),
        name: Some("DP-2".into()),
        position: (1512, -100),
        size: (3840, 2160),
        scale: 2.0,
        primary: false,
    };
    assert_eq!(synthetic_display.native_id(), None);
    assert_eq!(synthetic_display.work_area(), ((1512, -100), (3840, 2160)));
    assert!(!synthetic_display.wide_color());
    assert_eq!(synthetic_display.native_bounds(), [1512.0, -100.0, 3840.0, 2160.0]);
}

#[test]
fn placement_helpers_and_scale_under_guard_non_finite_and_overflow() {
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -5.0, 0.0] {
        assert_eq!(sanitize_dim(bad), 1.0);
    }
    assert_eq!(sanitize_dim(42.5), 42.5);
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(sanitize_coord(bad), 0.0);
    }
    assert_eq!(sanitize_coord(-12.5), -12.5);

    for policy in [PointerEdgePolicy::Clamp, PointerEdgePolicy::Flip] {
        let pos = place_at_pointer((10.0, 10.0), (f32::MAX, f32::MAX), Some((f32::MAX, f32::MAX)), (1000.0, 600.0), policy);
        assert_eq!(pos, (990.0, 590.0));
    }
    let overflow = place_at_pointer((10.0, 10.0), (f32::MAX, -f32::MAX), Some((f32::MAX, 0.0)), (f32::MAX, f32::MAX), PointerEdgePolicy::AllowOverflow);
    assert_eq!(overflow, (f32::MAX, f32::MIN));
    assert_eq!(
        place_at_pointer((20.0, 10.0), (f32::NAN, f32::INFINITY), Some((100.0, 50.0)), (400.0, 300.0), PointerEdgePolicy::Clamp),
        (100.0, 50.0),
    );

    let at = crate::overlay::Placement {
        size: (10.0, f32::NAN),
        edge: ScreenEdge::Top,
        margin: f32::INFINITY,
        align: Align::End,
        inset: -f32::MAX,
    };
    assert_eq!(local_rect(at, Some(OverlayPlacement::FullScreen), (f32::NAN, 0.0)), [0.0, 0.0, 1.0, 1.0]);
    assert_eq!(local_rect(at, Some(OverlayPlacement::FullScreen), (-10.0, f32::INFINITY)), [0.0, 0.0, 1.0, 1.0]);
    assert_eq!(
        local_rect(at, Some(OverlayPlacement::Rect { x: f32::NAN, y: f32::NEG_INFINITY, width: f32::INFINITY, height: -4.0 }), (800.0, 600.0)),
        [0.0, 0.0, 1.0, 1.0],
    );
    assert_eq!(local_rect(at, None, (f32::MAX, 100.0)), [f32::MAX, 0.0, 10.0, 1.0]);
    let ptr = local_rect_with_pointer_policy(
        crate::overlay::Placement { size: (f32::NAN, f32::INFINITY), ..at },
        Some(OverlayPlacement::AtPointer { offset: (f32::MAX, f32::NAN) }),
        (f32::MAX, f32::MAX),
        Some((f32::MAX, 50.0)),
        PointerEdgePolicy::AllowOverflow,
    );
    assert!(ptr.into_iter().all(f32::is_finite));
    assert_eq!((ptr[2], ptr[3]), (1.0, 1.0));

    let valid = [([0.0, 0.0, 100.0, 100.0], 2.0)];
    for bad in [[f64::NAN, 0.0, 10.0, 10.0], [0.0, 0.0, 0.0, 10.0], [0.0, 0.0, 10.0, -1.0], [0.0, 0.0, f64::INFINITY, 10.0]] {
        assert_eq!(scale_under(bad, &valid), None);
    }
    let mixed = [
        ([0.0, 0.0, 100.0, 100.0], f64::NAN),
        ([0.0, 0.0, 100.0, 100.0], 0.0),
        ([0.0, 0.0, 100.0, 100.0], -1.0),
        ([0.0, 0.0, 100.0, 100.0], f64::INFINITY),
        ([f64::NAN, 0.0, 100.0, 100.0], 3.0),
        ([0.0, 0.0, -50.0, 100.0], 3.0),
        ([50.0, 0.0, 100.0, 100.0], 1.5),
    ];
    assert_eq!(scale_under([0.0, 0.0, 100.0, 100.0], &mixed), Some(1.5));
    let huge = [([1.5e308, 1.5e308, 1.0e308, 1.0e308], 1.5), ([1.2e308, 1.2e308, 1.0e308, 1.0e308], 2.0)];
    assert_eq!(scale_under([1.0e308, 1.0e308, 1.0e308, 1.0e308], &huge), Some(2.0));
    assert_eq!(scale_under([-1.5e308, 0.0, 1.0e308, 100.0], &[([1.5e308, 0.0, 1.0e308, 100.0], 2.0)]), None);
    assert_eq!(scale_under([-1e20, 0.0, 1e20, 100.0], &[([-1920.0, 0.0, 1920.0, 1080.0], 2.0)]), Some(2.0));
    assert_eq!(scale_under([-1e20, 0.0, 1920.0, 100.0], &[([-1e20, 0.0, 1920.0, 1080.0], 1.5)]), Some(1.5));
    assert_eq!(scale_under([-1920.0, 0.0, 1e20, 100.0], &[([1e20, 0.0, 1920.0, 1080.0], 2.0)]), None);
    assert_eq!(scale_under([1920.0, 0.0, 1e20, 100.0], &[([1e20, 0.0, 1920.0, 1080.0], 2.0)]), Some(2.0));
}
