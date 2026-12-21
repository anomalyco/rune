use super::{live_csd_corner_radius_points, radius_in_device_pixels, surface_has_csd_alpha};
use crate::{Cx, El, Env, Runtime, el};

#[test]
fn wayland_corner_radius_uses_window_scale_under_zoom() {
    fn view(zoom: &f32, cx: &mut Cx<f32>) -> El {
        cx.zoom(*zoom);
        el().w_full().h_full()
    }
    let mut rt = Runtime::new(1.5f32, view, (800.0, 600.0), Env { scale: 2.0, system_dark: false });
    rt.frame(0.0);
    assert_eq!(rt.window_scale(), 2.0);
    assert_eq!(rt.env.scale, 3.0);
    assert_eq!(radius_in_device_pixels(12.0, rt.core()), 24.0);
    assert_eq!(radius_in_device_pixels(0.0, rt.core()), 0.0);

    // Zooming out leaves the frame's corner arc at the window's backing scale too.
    rt.update(|z, _| *z = 0.75);
    rt.frame(0.0);
    assert_eq!(rt.window_scale(), 2.0);
    assert_eq!(rt.env.scale, 1.5);
    assert_eq!(radius_in_device_pixels(12.0, rt.core()), 24.0);

    // A display scale change updates the corner radius while zoom stays active.
    rt.set_viewport((800.0, 600.0), 1.5);
    rt.frame(0.0);
    assert_eq!(rt.window_scale(), 1.5);
    assert_eq!(radius_in_device_pixels(12.0, rt.core()), 18.0);
}

#[test]
fn linux_system_csd_corner_radius_scales_when_floating_and_zeros_when_square() {
    use crate::titlebar::linux::{SYSTEM_CORNER_RADIUS, Sides, system_csd_corner_radius};
    fn view(_: &(), _: &mut Cx<()>) -> El { el().w_full().h_full() }

    let mut rt = Runtime::new((), view, (800.0, 600.0), Env { scale: 1.5, system_dark: false });
    rt.frame(0.0);

    let floating = system_csd_corner_radius(true, false, false, Sides::NONE);
    assert_eq!(floating, SYSTEM_CORNER_RADIUS);
    assert_eq!(radius_in_device_pixels(floating, rt.core()), SYSTEM_CORNER_RADIUS * 1.5);
    assert_eq!(radius_in_device_pixels(system_csd_corner_radius(true, true, false, Sides::NONE), rt.core()), 0.0);
    assert_eq!(radius_in_device_pixels(system_csd_corner_radius(true, false, true, Sides::NONE), rt.core()), 0.0);
    assert_eq!(
        radius_in_device_pixels(
            system_csd_corner_radius(true, false, false, Sides { bottom: true, ..Sides::NONE }),
            rt.core(),
        ),
        0.0
    );
    assert_eq!(
        radius_in_device_pixels(
            system_csd_corner_radius(true, false, false, Sides { top: true, ..Sides::NONE }),
            rt.core(),
        ),
        0.0
    );
}

#[test]
fn wayland_csd_corners_opt_in_for_both_system_and_custom_titlebar_own_frame() {
    use crate::Titlebar;
    use crate::titlebar::linux::uses_wayland_csd_corners;

    // SSD-less Wayland (e.g. GNOME): both default system headerbar and custom App::titlebar opt in.
    assert!(uses_wayland_csd_corners(true, None, false, None, || true));
    assert!(uses_wayland_csd_corners(true, Some(Titlebar::new(40.0)), false, None, || true));
    assert!(uses_wayland_csd_corners(true, Some(Titlebar::new(40.0).controls(false)), false, None, || true));

    // SSD Wayland (e.g. KDE/Sway): only explicit own_frame(true) or RUNE_LINUX_FRAME=1 opts in.
    assert!(!uses_wayland_csd_corners(true, None, false, None, || false));
    assert!(!uses_wayland_csd_corners(true, Some(Titlebar::new(40.0)), false, None, || false));
    assert!(uses_wayland_csd_corners(true, Some(Titlebar::new(40.0).own_frame(true)), false, None, || false));
    assert!(uses_wayland_csd_corners(true, Some(Titlebar::new(40.0)), false, Some(true), || false));
    assert!(!uses_wayland_csd_corners(true, Some(Titlebar::new(40.0).own_frame(true)), false, Some(false), || true));

    // Borderless and X11 never opt into Wayland CSD corner rounding.
    assert!(!uses_wayland_csd_corners(true, None, true, Some(true), || true));
    assert!(!uses_wayland_csd_corners(true, Some(Titlebar::new(40.0).own_frame(true)), true, None, || true));
    assert!(!uses_wayland_csd_corners(false, None, false, Some(true), || true));
    assert!(!uses_wayland_csd_corners(false, Some(Titlebar::new(40.0).own_frame(true)), false, None, || true));
}

#[test]
fn maximize_then_restore_syncs_live_corner_radius_before_backdrop_region() {
    use crate::platform::wayland::backdrop::region::{RegionRect, RegionSpec, build_blur_rects};
    use crate::titlebar::linux::{SYSTEM_CORNER_RADIUS, Sides};

    // Floating -> maximized -> restored before the next draw: live radius immediately returns
    // SYSTEM_CORNER_RADIUS (never a stale 0.0 left behind by maximize).
    let floating = live_csd_corner_radius_points(true, true, true, false, false, Sides::NONE);
    assert_eq!(floating, SYSTEM_CORNER_RADIUS);

    let maximized = live_csd_corner_radius_points(true, true, true, true, false, Sides::NONE);
    assert_eq!(maximized, 0.0);
    let max_spec = RegionSpec::from_surface((1920, 1080), 1.0, maximized);
    assert!(max_spec.is_square());
    assert_eq!(build_blur_rects(max_spec), vec![RegionRect { x: 0, y: 0, width: 1920, height: 1080 }]);

    let restored = live_csd_corner_radius_points(true, true, true, false, false, Sides::NONE);
    assert_eq!(restored, SYSTEM_CORNER_RADIUS);
    let restored_spec = RegionSpec::from_surface((800, 600), 1.0, restored);
    assert_eq!(restored_spec.corner_radius, SYSTEM_CORNER_RADIUS as i32);
    let restored_rects = build_blur_rects(restored_spec);
    assert_eq!(restored_rects.len(), SYSTEM_CORNER_RADIUS as usize * 2 + 1);
    assert_eq!(
        restored_rects[SYSTEM_CORNER_RADIUS as usize],
        RegionRect { x: 0, y: 10, width: 800, height: 580 }
    );

    // Opaque, non-CSD, or non-own-frame windows always stay 0.0.
    assert_eq!(live_csd_corner_radius_points(false, true, true, false, false, Sides::NONE), 0.0);
    assert_eq!(live_csd_corner_radius_points(true, false, true, false, false, Sides::NONE), 0.0);
    assert_eq!(live_csd_corner_radius_points(true, true, false, false, false, Sides::NONE), 0.0);
}

#[test]
fn surface_has_csd_alpha_and_wayland_fallback_corner_radius_follow_mode_transitions() {
    use crate::DecorationMode;
    use crate::titlebar::linux::{SYSTEM_CORNER_RADIUS, Sides, effective_own_frame};
    use rune_gpu::CompositeAlphaMode::{Auto, Inherit, Opaque, PostMultiplied, PreMultiplied};

    assert!(!surface_has_csd_alpha(Opaque));
    assert!(!surface_has_csd_alpha(Auto));
    assert!(surface_has_csd_alpha(PreMultiplied));
    assert!(surface_has_csd_alpha(PostMultiplied));
    assert!(surface_has_csd_alpha(Inherit));

    let server = effective_own_frame(false, false, true, DecorationMode::Server);
    let client = effective_own_frame(false, false, true, DecorationMode::Client);
    assert_eq!(live_csd_corner_radius_points(true, true, server, false, false, Sides::NONE), 0.0);
    assert_eq!(live_csd_corner_radius_points(true, false, client, false, false, Sides::NONE), 0.0);
    assert_eq!(
        live_csd_corner_radius_points(true, surface_has_csd_alpha(PreMultiplied), client, false, false, Sides::NONE),
        SYSTEM_CORNER_RADIUS,
    );
    assert_eq!(live_csd_corner_radius_points(true, true, server, false, false, Sides::NONE), 0.0);
}
