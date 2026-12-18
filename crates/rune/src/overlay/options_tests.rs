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

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[test]
fn display_id_stays_stable_across_mode_changes_and_distinguishes_outputs() {
    use std::cmp::Ordering;
    use std::collections::{BTreeMap, HashMap, hash_map::DefaultHasher};
    use std::hash::{Hash, Hasher};

    use winit::dpi::{PhysicalPosition, PhysicalSize};
    use winit::monitor::{MonitorHandle, MonitorInfo, MonitorNativeId, VideoModeInfo};

    use crate::overlay::lifetime::{WaylandOutputTarget, resolve_wayland_output};

    let hash_of = |id: &DisplayId| {
        let mut h = DefaultHasher::new();
        id.hash(&mut h);
        h.finish()
    };
    let make_id = |handle: MonitorHandle, native: Option<NativeDisplayId>| {
        DisplayId(DisplayIdInner::Monitor { handle, native })
    };

    let before_info = MonitorInfo {
        name: Some("OUT-1".into()),
        size: PhysicalSize::new(1558, 858),
        position: PhysicalPosition::new(0, 0),
        scale_factor: 1.0,
        refresh_rate_millihertz: Some(60_000),
        native_id: MonitorNativeId::Wayland(48),
        video_modes: Vec::new(),
    };
    let after_info = MonitorInfo {
        name: Some("OUT-1".into()),
        size: PhysicalSize::new(1878, 1038),
        position: PhysicalPosition::new(120, 40),
        scale_factor: 2.0,
        refresh_rate_millihertz: Some(120_000),
        native_id: MonitorNativeId::Wayland(48),
        video_modes: vec![VideoModeInfo {
            size: PhysicalSize::new(1878, 1038),
            bit_depth: 32,
            refresh_rate_millihertz: 120_000,
        }],
    };
    // Distinct wl_output global name reusing the exact same connector name and geometry.
    let reused_name_info = MonitorInfo {
        native_id: MonitorNativeId::Wayland(49),
        ..before_info.clone()
    };

    let before_mon = MonitorHandle::new(before_info);
    let after_mon = MonitorHandle::new(after_info);
    let reused_mon = MonitorHandle::new(reused_name_info);
    // Underlying MonitorHandle remains a snapshot comparison.
    assert_ne!(before_mon, after_mon);

    let stored = make_id(before_mon.clone(), Some(NativeDisplayId::Wayland(48)));
    let updated = make_id(after_mon.clone(), Some(NativeDisplayId::Wayland(48)));
    let reused = make_id(reused_mon.clone(), Some(NativeDisplayId::Wayland(49)));

    assert_eq!(stored, updated);
    assert_eq!(stored.cmp(&updated), Ordering::Equal);
    assert_eq!(hash_of(&stored), hash_of(&updated));
    assert_eq!(DisplayTarget::Id(stored.clone()), DisplayTarget::Id(updated.clone()));
    assert!(stored.matches_monitor(&after_mon));
    assert!(same_monitor(&before_mon, &after_mon));

    assert_ne!(stored, reused);
    assert!(stored < reused);
    assert!(!stored.matches_monitor(&reused_mon));
    assert!(!same_monitor(&before_mon, &reused_mon));

    // Per-display maps keyed by the pre-change DisplayId resolve with the post-change DisplayId.
    #[allow(clippy::mutable_key_type)]
    let mut btree = BTreeMap::new();
    btree.insert(stored.clone(), "main");
    assert_eq!(btree.get(&updated), Some(&"main"));
    assert_eq!(btree.get(&reused), None);

    #[allow(clippy::mutable_key_type)]
    let mut hmap = HashMap::new();
    hmap.insert(stored.clone(), "main");
    assert_eq!(hmap.get(&updated), Some(&"main"));
    assert_eq!(hmap.get(&reused), None);

    // Wayland overlay target still resolves to output 48 after mode change, and Gone after replug.
    let live = [after_mon.clone()];
    let resolved = resolve_wayland_output(
        &DisplayTarget::Id(stored.clone()),
        |id| live.iter().find(|m| id.matches_monitor(m)).and_then(|m| match *m.native_id_info() {
            MonitorNativeId::Wayland(n) => Some(n),
            _ => None,
        }),
        |n| n == 48,
        None,
    );
    assert_eq!(resolved, WaylandOutputTarget::Output(48));

    let replugged = [reused_mon.clone()];
    let gone = resolve_wayland_output(
        &DisplayTarget::Id(stored.clone()),
        |id| replugged.iter().find(|m| id.matches_monitor(m)).and_then(|m| match *m.native_id_info() {
            MonitorNativeId::Wayland(n) => Some(n),
            _ => None,
        }),
        |n| n == 49,
        Some(49),
    );
    assert_eq!(gone, WaylandOutputTarget::Gone);

    // Same X11 CRTC stays stable across mode changes and never collides with Wayland/synthetic IDs.
    let x11_before = MonitorHandle::new(MonitorInfo {
        name: Some("DP-1".into()),
        size: PhysicalSize::new(1920, 1080),
        position: PhysicalPosition::new(0, 0),
        scale_factor: 1.0,
        refresh_rate_millihertz: Some(60_000),
        native_id: MonitorNativeId::X11(48),
        video_modes: Vec::new(),
    });
    let x11_after = MonitorHandle::new(MonitorInfo {
        name: Some("DP-1".into()),
        size: PhysicalSize::new(2560, 1440),
        position: PhysicalPosition::new(1920, 0),
        scale_factor: 1.5,
        refresh_rate_millihertz: Some(144_000),
        native_id: MonitorNativeId::X11(48),
        video_modes: Vec::new(),
    });
    let x11_id_a = make_id(x11_before.clone(), Some(NativeDisplayId::X11Crtc(48)));
    let x11_id_b = make_id(x11_after.clone(), Some(NativeDisplayId::X11Crtc(48)));
    let synth = DisplayId::from_raw(48);
    assert_eq!(x11_id_a, x11_id_b);
    assert_eq!(hash_of(&x11_id_a), hash_of(&x11_id_b));
    assert!(x11_id_a.matches_monitor(&x11_after));
    assert!(same_monitor(&x11_before, &x11_after));
    assert_ne!(stored, x11_id_a);
    assert_ne!(stored, synth);
    assert!(!stored.matches_monitor(&x11_before));
    assert!(!synth.matches_monitor(&after_mon));

    // Sentinel 0 / absent native IDs fall back to snapshot comparison and never collide.
    let fb_a = MonitorHandle::new(MonitorInfo {
        name: None,
        size: PhysicalSize::new(1920, 1080),
        position: PhysicalPosition::new(0, 0),
        scale_factor: 1.0,
        refresh_rate_millihertz: None,
        native_id: MonitorNativeId::X11(0),
        video_modes: Vec::new(),
    });
    let fb_b = MonitorHandle::new(MonitorInfo {
        name: None,
        size: PhysicalSize::new(1280, 720),
        position: PhysicalPosition::new(0, 0),
        scale_factor: 1.0,
        refresh_rate_millihertz: None,
        native_id: MonitorNativeId::X11(0),
        video_modes: Vec::new(),
    });
    let fb_id_a = make_id(fb_a.clone(), Some(NativeDisplayId::X11Crtc(0)));
    let fb_id_b = make_id(fb_b.clone(), Some(NativeDisplayId::X11Crtc(0)));
    assert_ne!(fb_id_a, fb_id_b);
    assert!(!fb_id_a.matches_monitor(&fb_b));
    assert!(!same_monitor(&fb_a, &fb_b));
    assert_eq!(fb_id_a, make_id(fb_a.clone(), None));
    assert!(fb_id_a.matches_monitor(&fb_a));

    // DisplayEvent::Changed carries a DisplayId equal to the pre-change DisplayId.
    let d_before = crate::Display {
        id: Some(stored.clone()),
        name: Some("OUT-1".into()),
        position: (0, 0),
        size: (1558, 858),
        scale: 1.0,
        primary: true,
    };
    let d_after = crate::Display {
        id: Some(updated),
        size: (1878, 1038),
        ..d_before.clone()
    };
    let events = crate::window::displays::watch::diff_displays(&[d_before], &[d_after]);
    match events.as_slice() {
        [crate::DisplayEvent::Changed(changed)] => assert_eq!(changed.id.as_ref(), Some(&stored)),
        other => panic!("expected single Changed event, got {other:?}"),
    }

    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
    {
        assert_eq!(
            DisplayId::from_monitor(before_mon.clone(), true),
            DisplayId::from_monitor(after_mon.clone(), true),
        );
        #[cfg(feature = "x11")]
        assert_eq!(
            DisplayId::from_monitor(x11_before.clone(), false),
            DisplayId::from_monitor(x11_after.clone(), false),
        );
    }
}