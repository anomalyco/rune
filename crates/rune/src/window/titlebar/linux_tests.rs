use super::*;
use crate::titlebar::Caption;

use CaptionButton::{Close, Maximize, Minimize};

const FLOATING: WindowState = WindowState { maximized: false, full_screen: false, resizable: true, minimizable: true, maximizable: true, tiled: Sides::NONE };

#[test]
fn the_layout_follows_gnomes_setting() {
    // GNOME's default: close alone, at the right.
    assert_eq!(ButtonLayout::parse("appmenu:close"), ButtonLayout { buttons: [Some(Close), None, None], leading: false });
    assert_eq!(ButtonLayout::parse("appmenu:minimize,maximize,close"), ButtonLayout::default());
    assert_eq!(ButtonLayout::parse(":minimize,maximize,close"), ButtonLayout::default());
    // At the left, listed towards the window's edge: drawn mirrored, close leftmost.
    assert_eq!(ButtonLayout::parse("close,minimize,maximize:appmenu"), ButtonLayout { buttons: [Some(Maximize), Some(Minimize), Some(Close)], leading: true });
    // Split across both sides: the side that holds close.
    assert_eq!(ButtonLayout::parse("close:minimize,maximize"), ButtonLayout { buttons: [Some(Close), None, None], leading: true });
    assert_eq!(ButtonLayout::parse("minimize:close"), ButtonLayout { buttons: [Some(Close), None, None], leading: false });
    // No close anywhere: the side with more buttons.
    assert_eq!(ButtonLayout::parse("minimize,maximize:"), ButtonLayout { buttons: [Some(Maximize), Some(Minimize), None], leading: true });
    // Nothing named, a button named twice, spaces and names that aren't buttons.
    assert_eq!(ButtonLayout::parse(""), ButtonLayout { buttons: [None; 3], leading: false });
    assert_eq!(ButtonLayout::parse("appmenu:"), ButtonLayout { buttons: [None; 3], leading: false });
    assert_eq!(ButtonLayout::parse(":close,close, minimize ,icon,spacer"), ButtonLayout { buttons: [Some(Close), Some(Minimize), None], leading: false });
    // Without a colon it is the left side.
    assert_eq!(ButtonLayout::parse("close"), ButtonLayout { buttons: [Some(Close), None, None], leading: true });
}

#[test]
fn the_frame_can_be_forced_either_way() {
    assert_eq!(forced(None), None);
    assert_eq!(forced(Some("0")), Some(false));
    assert_eq!(forced(Some("1")), Some(true));
    assert_eq!(forced(Some("")), None);
    assert_eq!(forced(Some("yes")), None);
}

#[test]
fn the_desktops_layout_is_kept_and_a_new_one_is_reported() {
    let (initial, gen0) = desktop_layout_with_generation();
    assert_eq!(initial, ButtonLayout::default(), "three at the right until the desktop says");
    assert!(set_desktop_layout("appmenu:close"));
    let (after_close, gen1) = desktop_layout_with_generation();
    assert!(gen1 > gen0, "changing the layout bumps its generation");
    assert_eq!(after_close.buttons, [Some(Close), None, None]);
    assert!(!set_desktop_layout("appmenu:close"), "the same layout again is no change");
    assert_eq!(desktop_layout_generation(), gen1, "an unchanged layout keeps its generation");
    assert!(set_desktop_layout("close,minimize,maximize:"));
    let (leading, gen2) = desktop_layout_with_generation();
    assert!(gen2 > gen1);
    assert!(leading.leading);
}

#[test]
fn decide_own_frame_resolves_per_window_and_skips_probe_when_decided() {
    use crate::Titlebar;
    use std::cell::Cell;

    let default_tb = Titlebar::new(40.0);
    let own_tb = Titlebar::new(40.0).own_frame(true);

    let never_probe = || -> bool { panic!("xdg-decoration probe must not run when the result is already decided") };

    // No titlebar (or borderless window, which clears titlebar): never Rune's own frame.
    for forced in [None, Some(false), Some(true)] {
        for wayland in [false, true] {
            assert!(!decide_own_frame(None, forced, wayland, never_probe));
        }
    }

    // RUNE_LINUX_FRAME=0 keeps the native frame whatever the app asks, on both Wayland and X11.
    for tb in [default_tb, own_tb] {
        for wayland in [false, true] {
            assert!(!decide_own_frame(Some(tb), Some(false), wayland, never_probe));
        }
    }

    // RUNE_LINUX_FRAME=1 draws Rune's own frame on both Wayland and X11 without probing.
    for tb in [default_tb, own_tb] {
        for wayland in [false, true] {
            assert!(decide_own_frame(Some(tb), Some(true), wayland, never_probe));
        }
    }

    // Titlebar::own_frame(true) opts into Rune's own frame on both Wayland and X11 without probing.
    assert!(decide_own_frame(Some(own_tb), None, false, never_probe));
    assert!(decide_own_frame(Some(own_tb), None, true, never_probe));

    // Default Titlebar on X11 keeps the native frame without probing.
    assert!(!decide_own_frame(Some(default_tb), None, false, never_probe));

    // Default Titlebar on Wayland probes once: true when compositor lacks xdg-decoration (GNOME),
    // false when compositor decorates (KDE/Sway/Hyprland/niri).
    let probes = Cell::new(0usize);
    assert!(decide_own_frame(Some(default_tb), None, true, || {
        probes.set(probes.get() + 1);
        true
    }));
    assert_eq!(probes.get(), 1);
    assert!(!decide_own_frame(Some(default_tb), None, true, || {
        probes.set(probes.get() + 1);
        false
    }));
    assert_eq!(probes.get(), 2);

    // Two windows in the same process on X11 or a server-decorating Wayland compositor can differ.
    assert!(!decide_own_frame(Some(default_tb), None, false, never_probe));
    assert!(decide_own_frame(Some(own_tb), None, false, never_probe));
    assert!(!decide_own_frame(Some(default_tb), None, true, || false));
    assert!(decide_own_frame(Some(own_tb), None, true, never_probe));
}

#[test]
fn the_buttons_take_their_room_in_whole_pixels() {
    let close = Caption::own_frame(44.0, ButtonLayout::parse("appmenu:close"), FLOATING);
    assert_eq!(close.buttons().to_vec(), [Close]);
    // A 34 pt cell and 7 pt to the window's edge.
    assert_eq!(close.width(1.0), 41.0);
    let all = Caption::own_frame(44.0, ButtonLayout::default(), FLOATING);
    assert_eq!(all.buttons().to_vec(), [Minimize, Maximize, Close]);
    // Three cells, 3 pt between two of them.
    assert_eq!(all.width(1.0), 115.0);
    for scale in [1.25, 1.5, 1.75, 2.0] {
        let pixels = all.width(scale) * scale;
        assert!((pixels - pixels.round()).abs() < 1e-3, "{pixels} px at {scale}");
    }
    // A layout that names no button takes no room.
    assert_eq!(Caption::own_frame(44.0, ButtonLayout::parse("appmenu:"), FLOATING).width(1.0), 0.0);
}

#[test]
fn only_a_floating_resizable_window_has_edges_and_full_screen_has_no_buttons() {
    let layout = ButtonLayout::default();
    let floating = Caption::own_frame(44.0, layout, FLOATING);
    assert!(floating.edges == Sides::ALL && !floating.maximized && floating.enabled(Maximize));
    let maximized = Caption::own_frame(44.0, layout, WindowState { maximized: true, ..FLOATING });
    assert!(!maximized.edges.any() && maximized.maximized, "a maximized window offers Restore and no edges");
    let full = Caption::own_frame(44.0, layout, WindowState { full_screen: true, ..FLOATING });
    assert!(!full.edges.any() && full.buttons().is_empty());
    assert_eq!(full.width(1.0), 0.0);
}

#[test]
fn the_window_shows_only_the_buttons_it_can_act_on() {
    let layout = ButtonLayout::default();
    // A fixed-size window never maximizes: no button for it, as GTK's window controls show none.
    let fixed = Caption::own_frame(44.0, layout, WindowState { resizable: false, maximizable: false, ..FLOATING });
    assert!(!fixed.edges.any());
    assert_eq!(fixed.buttons().to_vec(), [Minimize, Close]);
    // A compositor that minimizes nothing (a tiling one) shows no minimize button.
    let tiling = Caption::own_frame(44.0, layout, WindowState { minimizable: false, ..FLOATING });
    assert_eq!(tiling.buttons().to_vec(), [Maximize, Close]);
    assert_eq!(tiling.width(1.0), 78.0, "two cells, 3 pt between them, 7 pt to the edge");
    // Close is the window's own to do.
    let neither = Caption::own_frame(44.0, layout, WindowState { minimizable: false, maximizable: false, ..FLOATING });
    assert_eq!(neither.buttons().to_vec(), [Close]);
}

#[test]
fn a_tiled_side_has_no_resize_edge() {
    let layout = ButtonLayout::default();
    // The left half of the screen: only its right side is free.
    let left_half = Sides { right: false, ..Sides::ALL };
    let tiled = Caption::own_frame(44.0, layout, WindowState { tiled: left_half, ..FLOATING });
    assert_eq!(tiled.edges, Sides { right: true, ..Sides::NONE });
    assert_eq!(Caption::own_frame(44.0, layout, WindowState { tiled: Sides::ALL, ..FLOATING }).edges, Sides::NONE);
    // Tiled and maximized: none, whatever is tiled.
    assert!(!Caption::own_frame(44.0, layout, WindowState { tiled: left_half, maximized: true, ..FLOATING }).edges.any());
}
#[test]
fn niri_compositor_is_detected_from_socket_or_xdg_current_desktop() {
    // Non-empty NIRI_SOCKET identifies niri regardless of XDG_CURRENT_DESKTOP.
    assert!(is_no_grab_compositor(Some("/run/user/1000/niri.wayland-1.sock"), None));
    assert!(is_no_grab_compositor(Some("/run/user/1000/niri.wayland-1.sock"), Some("KDE")));
    // Blank NIRI_SOCKET falls through to XDG_CURRENT_DESKTOP.
    assert!(!is_no_grab_compositor(Some(""), None));
    assert!(!is_no_grab_compositor(Some("   "), Some("KDE")));
    assert!(is_no_grab_compositor(Some("   "), Some("niri")));
    // Colon-separated XDG_CURRENT_DESKTOP entries match ASCII case-insensitively.
    assert!(is_no_grab_compositor(None, Some("niri")));
    assert!(is_no_grab_compositor(None, Some("Niri")));
    assert!(is_no_grab_compositor(None, Some("GNOME:niri")));
    assert!(is_no_grab_compositor(None, Some("niri:wlroots")));
    assert!(is_no_grab_compositor(None, Some(" niri : GNOME ")));
    // Compositors with outer grab handles or unrelated substrings do not match.
    for desktop in ["KDE", "labwc", "labwc:wlroots", "sway", "Hyprland", "GNOME", "paniri", ""] {
        assert!(!is_no_grab_compositor(None, Some(desktop)), "desktop={desktop:?}");
    }
    assert!(!is_no_grab_compositor(None, None));
}

#[test]
fn server_resize_edges_respects_policy_compositor_and_window_state() {
    use crate::{DecorationMode, ResizeEdges};

    let tiled_all = WindowState { tiled: Sides::ALL, ..FLOATING };
    let tiled_left = WindowState { tiled: Sides { right: false, ..Sides::ALL }, ..FLOATING };

    // Auto on niri (no outer grab borders): all four sides, including tiled sides.
    for state in [FLOATING, tiled_left, tiled_all] {
        assert_eq!(
            server_resize_edges(ResizeEdges::Auto, true, DecorationMode::Server, true, false, false, state),
            Some(Sides::ALL),
            "Auto on niri must enable all sides for {state:?}",
        );
    }

    // Auto on KWin/labwc (has outer grab borders): untouched so edge scrollbars are never stolen.
    for state in [FLOATING, tiled_left, tiled_all] {
        assert_eq!(
            server_resize_edges(ResizeEdges::Auto, true, DecorationMode::Server, false, false, false, state),
            None,
            "Auto on KWin/labwc must stay None for {state:?}",
        );
    }

    // Always enables all four sides on any Wayland DecorationMode::Server compositor.
    assert_eq!(
        server_resize_edges(ResizeEdges::Always, true, DecorationMode::Server, false, false, false, FLOATING),
        Some(Sides::ALL),
    );
    assert_eq!(
        server_resize_edges(ResizeEdges::Always, true, DecorationMode::Server, false, false, false, tiled_all),
        Some(Sides::ALL),
    );

    // Never opts out even on niri.
    assert_eq!(
        server_resize_edges(ResizeEdges::Never, true, DecorationMode::Server, true, false, false, FLOATING),
        None,
    );

    // Full screen, maximized, and non-resizable suppress bands (keeping the frame wrapper).
    for policy in [ResizeEdges::Auto, ResizeEdges::Always] {
        for suppressed in [
            WindowState { full_screen: true, ..FLOATING },
            WindowState { maximized: true, ..FLOATING },
            WindowState { resizable: false, ..FLOATING },
        ] {
            assert_eq!(
                server_resize_edges(policy, true, DecorationMode::Server, true, false, false, suppressed),
                Some(Sides::NONE),
                "policy={policy:?}, state={suppressed:?}",
            );
        }
    }

    // Non-Wayland, non-Server decoration modes, borderless, and Rune's own CSD frame emit None.
    for policy in [ResizeEdges::Auto, ResizeEdges::Always] {
        assert_eq!(server_resize_edges(policy, false, DecorationMode::Server, true, false, false, FLOATING), None);
        assert_eq!(server_resize_edges(policy, true, DecorationMode::Client, true, false, false, FLOATING), None);
        assert_eq!(server_resize_edges(policy, true, DecorationMode::Unknown, true, false, false, FLOATING), None);
        assert_eq!(server_resize_edges(policy, true, DecorationMode::Server, true, true, false, FLOATING), None);
        assert_eq!(server_resize_edges(policy, true, DecorationMode::Server, true, false, true, FLOATING), None);
    }
}

