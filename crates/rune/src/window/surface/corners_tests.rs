use super::radius_in_device_pixels;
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
