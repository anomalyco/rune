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

    // No custom titlebar (default system chrome):
    // - RUNE_LINUX_FRAME=0 keeps native/winit frame without probing.
    // - RUNE_LINUX_FRAME=1 draws Rune's own GPU system headerbar without probing.
    // - X11 keeps the native WM frame without probing.
    // - Wayland probes xdg-decoration once: true when absent (GNOME), false when present (KDE/Sway/Hyprland/niri).
    for wayland in [false, true] {
        assert!(!decide_own_frame(None, Some(false), wayland, never_probe));
        assert!(decide_own_frame(None, Some(true), wayland, never_probe));
    }
    assert!(!decide_own_frame(None, None, false, never_probe));
    assert!(decide_own_frame(None, None, true, || true));
    assert!(!decide_own_frame(None, None, true, || false));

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

#[test]
fn button_placement_from_sides_follows_xdg_spec_and_deduplicates_across_sides() {
    // Spec example 1: leading cluster reversed into middle-to-edge storage (close leftmost).
    assert_eq!(
        ButtonLayout::from_sides(["close", "minimize", "maximize"], [""; 0]),
        ButtonLayout { buttons: [Some(Maximize), Some(Minimize), Some(Close)], leading: true },
    );
    // Spec example 2: trailing close alone.
    assert_eq!(
        ButtonLayout::from_sides([""; 0], ["close"]),
        ButtonLayout { buttons: [Some(Close), None, None], leading: false },
    );
    // Trailing full standard cluster equals ButtonLayout::default().
    assert_eq!(
        ButtonLayout::from_sides([""; 0], ["minimize", "maximize", "close"]),
        ButtonLayout::default(),
    );
    // Spec example 3: split across sides picks the side containing close.
    assert_eq!(
        ButtonLayout::from_sides(["close"], ["maximize"]),
        ButtonLayout { buttons: [Some(Close), None, None], leading: true },
    );
    assert_eq!(
        ButtonLayout::from_sides(["minimize"], ["close", "maximize"]),
        ButtonLayout { buttons: [Some(Close), Some(Maximize), None], leading: false },
    );
    // Spec example 4: duplicate button across tuples keeps the first occurrence only.
    assert_eq!(
        ButtonLayout::from_sides(["close", "maximize"], ["close"]),
        ButtonLayout { buttons: [Some(Maximize), Some(Close), None], leading: true },
    );
    assert_eq!(
        ButtonLayout::from_sides(["minimize"], ["minimize", "maximize"]),
        ButtonLayout { buttons: [Some(Maximize), None, None], leading: false },
    );
    // Duplicate within leading side keeps the first (outermost left) occurrence.
    assert_eq!(
        ButtonLayout::from_sides(["close", "minimize", "close"], [""; 0]),
        ButtonLayout { buttons: [Some(Minimize), Some(Close), None], leading: true },
    );
    // Empty tuples explicitly hide all caption buttons.
    assert_eq!(
        ButtonLayout::from_sides([""; 0], [""; 0]),
        ButtonLayout { buttons: [None; 3], leading: false },
    );
    // Unknown tokens and surrounding whitespace are handled safely; names are case-sensitive.
    assert_eq!(
        ButtonLayout::from_sides(["icon", "appmenu", "CLOSE"], [" minimize ", "spacer", "close"]),
        ButtonLayout { buttons: [Some(Minimize), Some(Close), None], leading: false },
    );
}

#[test]
fn button_layout_parse_handles_malformed_and_colon_split_strings() {
    assert_eq!(ButtonLayout::parse(":"), ButtonLayout { buttons: [None; 3], leading: false });
    assert_eq!(ButtonLayout::parse(":::"), ButtonLayout { buttons: [None; 3], leading: false });
    assert_eq!(ButtonLayout::parse("   "), ButtonLayout { buttons: [None; 3], leading: false });
    assert_eq!(ButtonLayout::parse(",,,:,,,"), ButtonLayout { buttons: [None; 3], leading: false });
    assert_eq!(
        ButtonLayout::parse("close:minimize:maximize"),
        ButtonLayout { buttons: [Some(Close), None, None], leading: true },
    );
    assert_eq!(
        ButtonLayout::parse("menu:minimize,maximize,close"),
        ButtonLayout::default(),
    );
    assert_eq!(
        ButtonLayout::parse("close,maximize,minimize:"),
        ButtonLayout { buttons: [Some(Minimize), Some(Maximize), Some(Close)], leading: true },
    );
    assert_eq!(
        ButtonLayout::parse("unknown,foo:bar,baz"),
        ButtonLayout { buttons: [None; 3], leading: false },
    );
    assert_eq!(
        ButtonLayout::parse("minimize,maximize"),
        ButtonLayout { buttons: [Some(Maximize), Some(Minimize), None], leading: true },
    );
}

#[test]
fn parse_kwinrc_reads_kdecoration2_buttons_and_respects_kwin_defaults() {
    // Missing section or missing keys returns None so callers keep fallback/default.
    assert_eq!(parse_kwinrc_button_layout(""), None);
    assert_eq!(parse_kwinrc_button_layout("# comment\n; semicolon\n[General]\nButtonsOnLeft=XAI\n"), None);
    assert_eq!(parse_kwinrc_button_layout("[org.kde.kdecoration2]\ntheme=Breeze\n"), None);

    // KWin explicit default (`MS` / `HIAX`) matches ButtonLayout::default().
    let default_rc = "[org.kde.kdecoration2]\nButtonsOnLeft=MS\nButtonsOnRight=HIAX\n";
    assert_eq!(parse_kwinrc_button_layout(default_rc), Some(ButtonLayout::default()));

    // macOS-style left cluster with empty right side (X leftmost, A middle, I innermost).
    let mac_rc = "[org.kde.kdecoration2]\nButtonsOnLeft=XAI\nButtonsOnRight=\n";
    assert_eq!(
        parse_kwinrc_button_layout(mac_rc),
        Some(ButtonLayout { buttons: [Some(Minimize), Some(Maximize), Some(Close)], leading: true }),
    );
    let left_xia = "[org.kde.kdecoration2]\nButtonsOnLeft=XIA\nButtonsOnRight=M\n";
    assert_eq!(
        parse_kwinrc_button_layout(left_xia),
        Some(ButtonLayout { buttons: [Some(Maximize), Some(Minimize), Some(Close)], leading: true }),
    );

    // Only ButtonsOnRight written (KWin omits unchanged ButtonsOnLeft=MSE).
    assert_eq!(
        parse_kwinrc_button_layout("[org.kde.kdecoration2]\nButtonsOnRight=HX\n"),
        Some(ButtonLayout { buttons: [Some(Close), None, None], leading: false }),
    );
    assert_eq!(
        parse_kwinrc_button_layout("[org.kde.kdecoration2]\nButtonsOnRight=AX\n"),
        Some(ButtonLayout { buttons: [Some(Maximize), Some(Close), None], leading: false }),
    );

    // Only ButtonsOnLeft written (KWin keeps default ButtonsOnRight=HIAX, deduping moved buttons).
    assert_eq!(
        parse_kwinrc_button_layout("[org.kde.kdecoration2]\nButtonsOnLeft=XAI\n"),
        Some(ButtonLayout { buttons: [Some(Minimize), Some(Maximize), Some(Close)], leading: true }),
    );
    assert_eq!(
        parse_kwinrc_button_layout("[org.kde.kdecoration2]\nButtonsOnLeft=X\n"),
        Some(ButtonLayout { buttons: [Some(Close), None, None], leading: true }),
    );
    assert_eq!(
        parse_kwinrc_button_layout("[org.kde.kdecoration2]\nButtonsOnLeft=I\n"),
        Some(ButtonLayout { buttons: [Some(Maximize), Some(Close), None], leading: false }),
    );

    // Explicitly hiding all caption buttons (empty or non-caption letters only).
    assert_eq!(
        parse_kwinrc_button_layout("[org.kde.kdecoration2]\nButtonsOnLeft=\nButtonsOnRight=\n"),
        Some(ButtonLayout { buttons: [None; 3], leading: false }),
    );
    assert_eq!(
        parse_kwinrc_button_layout("[org.kde.kdecoration2]\nButtonsOnLeft=MNS\nButtonsOnRight=HFBE_\n"),
        Some(ButtonLayout { buttons: [None; 3], leading: false }),
    );

    // UTF-8 BOM, CRLF, comments, malformed lines, duplicates, repeated keys (last wins), next section ignored.
    let messy = "\u{feff}[Windows]\r\nButtonsOnLeft=X\r\n\r\n[ org.kde.kdecoration2 ]\r\n# ignore\r\nno-equals-line\r\nButtonsOnRight = IAX\r\nButtonsOnRight = XXAA\r\n[org.kde.kdecoration2.extra]\r\nButtonsOnLeft=XAI\r\n";
    assert_eq!(
        parse_kwinrc_button_layout(messy),
        Some(ButtonLayout { buttons: [Some(Close), Some(Maximize), None], leading: false }),
    );

    // KWin letter codes are uppercase only.
    assert_eq!(
        parse_kwinrc_button_layout("[org.kde.kdecoration2]\nButtonsOnLeft=xai\nButtonsOnRight=iax\n"),
        Some(ButtonLayout { buttons: [None; 3], leading: false }),
    );
}

#[test]
fn parse_gtk_settings_ini_reads_decoration_layout() {
    assert_eq!(parse_gtk_settings_ini_button_layout(""), None);
    assert_eq!(
        parse_gtk_settings_ini_button_layout("[Other]\ngtk-decoration-layout=close:\n"),
        None,
    );
    assert_eq!(
        parse_gtk_settings_ini_button_layout("[Settings]\ngtk-theme-name=Adwaita\n"),
        None,
    );
    assert_eq!(
        parse_gtk_settings_ini_button_layout("[Settings]\ngtk-decoration-layout=menu:close\n"),
        Some(ButtonLayout { buttons: [Some(Close), None, None], leading: false }),
    );
    // Case-insensitive section and key, BOM, CRLF, quotes, comments, last duplicate wins.
    let ini = "\u{feff}[settings]\r\n# comment\r\n; note\r\nGTK-DECORATION-LAYOUT = \"appmenu:close\"\r\ngtk-decoration-layout = 'close,minimize,maximize:menu'\r\nmalformed_line\r\n[Other]\r\ngtk-decoration-layout=:close\r\n";
    assert_eq!(
        parse_gtk_settings_ini_button_layout(ini),
        Some(ButtonLayout { buttons: [Some(Maximize), Some(Minimize), Some(Close)], leading: true }),
    );
    // Empty value explicitly requests no buttons.
    assert_eq!(
        parse_gtk_settings_ini_button_layout("[Settings]\ngtk-decoration-layout=\n"),
        Some(ButtonLayout { buttons: [None; 3], leading: false }),
    );
}

#[test]
fn resolve_button_layout_fallback_orders_sources_by_desktop() {
    let kde_left = ButtonLayout { buttons: [Some(Close), None, None], leading: true };
    let gnome_close = ButtonLayout { buttons: [Some(Close), None, None], leading: false };
    let gtk_two = ButtonLayout { buttons: [Some(Maximize), Some(Close), None], leading: false };

    // KDE prefers kwinrc, falls back to gtk settings.ini, and skips GSettings.
    assert_eq!(
        resolve_button_layout_fallback(
            true,
            || Some(kde_left),
            || panic!("KDE must not query GNOME GSettings default"),
            || Some(gtk_two),
        ),
        Some(kde_left),
    );
    assert_eq!(
        resolve_button_layout_fallback(
            true,
            || None,
            || panic!("KDE must not query GNOME GSettings default"),
            || Some(gtk_two),
        ),
        Some(gtk_two),
    );
    assert_eq!(
        resolve_button_layout_fallback(
            true,
            || None,
            || panic!("KDE must not query GNOME GSettings default"),
            || None,
        ),
        None,
    );

    // Non-KDE prefers GSettings -> GTK settings.ini -> kwinrc -> None (default).
    assert_eq!(
        resolve_button_layout_fallback(false, || Some(kde_left), || Some(gnome_close), || Some(gtk_two)),
        Some(gnome_close),
    );
    assert_eq!(
        resolve_button_layout_fallback(false, || Some(kde_left), || None, || Some(gtk_two)),
        Some(gtk_two),
    );
    assert_eq!(
        resolve_button_layout_fallback(false, || Some(kde_left), || None, || None),
        Some(kde_left),
    );
    assert_eq!(
        resolve_button_layout_fallback(false, || None, || None, || None),
        None,
    );
}

#[test]
fn layout_slot_enforces_source_precedence_and_avoids_redundant_redraws() {
    let close_right = ButtonLayout { buttons: [Some(Close), None, None], leading: false };
    let close_left = ButtonLayout { buttons: [Some(Close), None, None], leading: true };
    let empty = ButtonLayout { buttons: [None; 3], leading: false };

    let mut slot = LayoutSlot::new();
    assert_eq!(slot.effective(), ButtonLayout::default());
    assert!(!slot.has_portal());

    // Fallback matching default records without triggering a redundant redraw.
    assert!(!slot.record(ButtonLayout::default(), LayoutSource::Fallback));
    assert!(!slot.has_portal());
    assert!(slot.record(close_right, LayoutSource::Fallback));
    assert_eq!(slot.effective(), close_right);

    // GNOME portal matching fallback upgrades authority without a redundant redraw.
    assert!(!slot.record(close_right, LayoutSource::PortalGnome));
    assert!(slot.has_portal());
    // Fallback can no longer overwrite GNOME portal.
    assert!(!slot.record(close_left, LayoutSource::Fallback));
    assert_eq!(slot.effective(), close_right);
    // Live GNOME portal SettingChanged updates when different.
    assert!(slot.record(close_left, LayoutSource::PortalGnome));
    assert_eq!(slot.effective(), close_left);

    // Standard XDG button-placement supersedes GNOME portal and blocks future GNOME updates.
    assert!(slot.record(close_right, LayoutSource::PortalPlacement));
    assert_eq!(slot.effective(), close_right);
    assert!(!slot.record(close_left, LayoutSource::PortalGnome));
    assert!(!slot.record(close_left, LayoutSource::Fallback));
    assert_eq!(slot.effective(), close_right);
    // Live button-placement SettingChanged updates (including clearing to empty).
    assert!(slot.record(empty, LayoutSource::PortalPlacement));
    assert_eq!(slot.effective(), empty);
    assert!(!slot.record(empty, LayoutSource::PortalPlacement));
}

#[cfg(all(target_os = "linux", feature = "dbus"))]
#[test]
fn parse_portal_button_placement_handles_nested_variants_and_rejects_bad_types() {
    use rune_dbus::{Signature, Value};

    fn str_array(items: Vec<&str>) -> Value {
        Value::Array(
            Signature::from_static("s"),
            items.into_iter().map(Value::from).collect(),
        )
    }

    fn make_asas(left: Vec<&str>, right: Vec<&str>) -> Value {
        Value::Struct(vec![str_array(left), str_array(right)])
    }

    // Direct `(asas)` (leading cluster).
    let leading = make_asas(vec!["close", "minimize", "maximize"], vec![]);
    assert_eq!(
        parse_portal_button_placement(&leading),
        Some(ButtonLayout { buttons: [Some(Maximize), Some(Minimize), Some(Close)], leading: true }),
    );
    // Single-wrapped (`ReadOne`) and double-wrapped (`Read`) variants.
    let trailing = make_asas(vec![], vec!["close"]);
    let once = Value::Variant(Box::new(trailing));
    assert_eq!(
        parse_portal_button_placement(&once),
        Some(ButtonLayout { buttons: [Some(Close), None, None], leading: false }),
    );
    let twice = Value::Variant(Box::new(once));
    assert_eq!(
        parse_portal_button_placement(&twice),
        Some(ButtonLayout { buttons: [Some(Close), None, None], leading: false }),
    );
    // Empty `as` arrays yield explicit empty layout (no buttons).
    assert_eq!(
        parse_portal_button_placement(&make_asas(vec![], vec![])),
        Some(ButtonLayout { buttons: [None; 3], leading: false }),
    );
    // Malformed / wrong D-Bus types return None.
    assert_eq!(parse_portal_button_placement(&Value::Str("appmenu:close".into())), None);
    assert_eq!(parse_portal_button_placement(&Value::U32(1)), None);
    let one_field = Value::Struct(vec![str_array(vec!["close"])]);
    assert_eq!(parse_portal_button_placement(&one_field), None);
    let three_fields = Value::Struct(vec![str_array(vec!["close"]), str_array(vec![]), str_array(vec![])]);
    assert_eq!(parse_portal_button_placement(&three_fields), None);
    let wrong_empty_elem = Value::Struct(vec![
        Value::Array(Signature::from_static("u"), Vec::new()),
        str_array(vec![]),
    ]);
    assert_eq!(parse_portal_button_placement(&wrong_empty_elem), None);
    let wrong_elem = Value::Struct(vec![
        Value::Array(Signature::from_static("u"), vec![Value::U32(1)]),
        str_array(vec!["close"]),
    ]);
    assert_eq!(parse_portal_button_placement(&wrong_elem), None);
}

#[test]
fn system_csd_headerbar_and_corner_radius_follow_window_state() {
    let layout = ButtonLayout::parse("appmenu:minimize,maximize,close");
    let floating = Caption::system_headerbar(layout, FLOATING);
    assert!(floating.system_bar);
    assert_eq!(floating.height, SYSTEM_HEADERBAR_HEIGHT);
    assert_eq!(floating.buttons().to_vec(), [Minimize, Maximize, Close]);
    assert_eq!(floating.edges, Sides::ALL);
    assert_eq!(floating.csd_radius, SYSTEM_CORNER_RADIUS);
    assert_eq!(system_csd_corner_radius(true, false, false, Sides::NONE), SYSTEM_CORNER_RADIUS);

    let maximized = Caption::system_headerbar(layout, WindowState { maximized: true, ..FLOATING });
    assert!(maximized.system_bar && maximized.maximized && !maximized.edges.any());
    assert_eq!(maximized.csd_radius, 0.0);
    assert_eq!(system_csd_corner_radius(true, true, false, Sides::NONE), 0.0);

    let full = Caption::system_headerbar(layout, WindowState { full_screen: true, ..FLOATING });
    assert!(full.system_bar && full.hidden && full.buttons().is_empty() && !full.edges.any());
    assert_eq!(full.csd_radius, 0.0);
    assert_eq!(system_csd_corner_radius(true, false, true, Sides::NONE), 0.0);

    let left_tiled = Sides { left: true, ..Sides::NONE };
    assert_eq!(system_csd_corner_radius(true, false, false, left_tiled), 0.0);
    assert_eq!(system_csd_corner_radius(false, false, false, Sides::NONE), 0.0);
}

#[test]
fn system_headerbar_wraps_root_with_title_buttons_edges_and_tracks_live_title_updates() {
    use std::cell::Cell;
    use crate::runtime::TitlebarAction;
    use crate::titlebar::{BORDER_KEY, BUTTONS_KEY, EDGES_KEY, FRAME_KEY, HEADERBAR_KEY};
    use crate::{Cx, El, Env, Runtime, el};

    struct State {
        seen_size: Cell<(f32, f32)>,
        zoom: f32,
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        cx.zoom(s.zoom);
        s.seen_size.set(cx.window_size());
        el().key("content").w_full().h_full().child(el().key("field").focusable(true).size(120.0, 32.0))
    }

    let focused_key = |rt: &Runtime<State>| {
        rt.core()
            .focused_index()
            .and_then(|i| rt.tree.nodes[i].key.as_deref().map(str::to_owned))
    };

    let state = State { seen_size: Cell::new((0.0, 0.0)), zoom: 1.0 };
    let mut rt = Runtime::new(state, view, (640.0, 480.0), Env { scale: 1.0, system_dark: true });
    rt.core_mut().host.window_title.start("Initial Title");
    rt.set_caption(Some(Caption::system_headerbar(ButtonLayout::default(), FLOATING)));
    rt.frame(0.0);

    let has_key = |rt: &Runtime<State>, key: &str| {
        rt.tree.nodes.iter().any(|n| n.key.as_deref() == Some(key))
    };
    assert!(has_key(&rt, FRAME_KEY));
    assert!(has_key(&rt, HEADERBAR_KEY));
    assert!(has_key(&rt, BUTTONS_KEY));
    assert!(has_key(&rt, EDGES_KEY));
    assert!(has_key(&rt, BORDER_KEY));
    let has_text = |rt: &Runtime<State>, needle: &str| {
        rt.tree.nodes.iter().any(|n| n.text_spec().map(|t| t.content.as_str()) == Some(needle))
    };
    assert!(has_text(&rt, "Initial Title"));

    // Cx::window_size reports the exact content height below the 36 pt headerbar.
    let content_idx = rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some("content")).unwrap();
    assert_eq!(content_idx, 1, "view root must remain child 0 of FRAME_KEY");
    let content_box = rt.core().drawn_box(content_idx);
    assert!((content_box[1] - SYSTEM_HEADERBAR_HEIGHT).abs() < 0.5, "content_y={}", content_box[1]);
    let content_h = content_box[3] - content_box[1];
    assert_eq!(rt.state.seen_size.get(), (640.0, 480.0 - SYSTEM_HEADERBAR_HEIGHT));
    assert!((content_h - rt.state.seen_size.get().1).abs() < 0.5, "content_h={content_h}");

    // Pressing and double-clicking the maximizable headerbar preserves focus and maximizes.
    rt.update(|_, tx| tx.focus("field", false));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("field"));
    rt.pointer_down(120.0, 18.0);
    let _ = rt.take_titlebar_action();
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("field"), "pressing headerbar must preserve focus");
    rt.pointer_up(120.0, 18.0);
    rt.frame(0.05);
    rt.pointer_down(120.0, 18.0);
    assert_eq!(rt.take_titlebar_action(), Some(TitlebarAction::DoubleClick));
    rt.pointer_up(120.0, 18.0);
    rt.frame(0.6);

    // Non-maximizable windows switch the system headerbar to window_drag_only (never double-click maximizes).
    rt.set_caption(Some(Caption::system_headerbar(
        ButtonLayout::default(),
        WindowState { resizable: false, maximizable: false, ..FLOATING },
    )));
    rt.frame(0.0);
    rt.pointer_down(120.0, 18.0);
    let _ = rt.take_titlebar_action();
    rt.pointer_up(120.0, 18.0);
    rt.frame(0.05);
    rt.pointer_down(120.0, 18.0);
    assert_ne!(rt.take_titlebar_action(), Some(TitlebarAction::DoubleClick));
    rt.pointer_up(120.0, 18.0);
    rt.frame(0.0);

    // Live title updates dirty the system headerbar commit immediately.
    rt.update(|_, tx| tx.set_title("Updated Title"));
    rt.frame(0.0);
    assert!(has_text(&rt, "Updated Title"));

    // Under zoom, Cx::window_size still matches the available content height below the fixed 36 pt bar.
    rt.update(|s, _| s.zoom = 1.5);
    rt.frame(0.0);
    let expected_zoomed_h = (480.0 - SYSTEM_HEADERBAR_HEIGHT) / 1.5;
    assert!((rt.state.seen_size.get().1 - expected_zoomed_h).abs() < 1e-3, "zoomed={:?}", rt.state.seen_size.get());

    // Fullscreen hides headerbar, buttons, and resize edges while restoring full window height.
    rt.update(|s, _| s.zoom = 1.0);
    rt.set_caption(Some(Caption::system_headerbar(
        ButtonLayout::default(),
        WindowState { full_screen: true, ..FLOATING },
    )));
    rt.frame(0.0);
    assert!(has_key(&rt, FRAME_KEY));
    assert!(!has_key(&rt, HEADERBAR_KEY));
    assert!(!has_key(&rt, BUTTONS_KEY));
    assert!(!has_key(&rt, EDGES_KEY));
    assert!(!has_key(&rt, BORDER_KEY));
    let content_idx = rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some("content")).unwrap();
    assert!(rt.core().drawn_box(content_idx)[1].abs() < 0.5);
    assert_eq!(rt.state.seen_size.get(), (640.0, 480.0));
}

#[test]
fn system_headerbar_chrome_unmounts_immediately_with_motion_enabled() {
    use crate::titlebar::{BORDER_KEY, BUTTONS_KEY, EDGES_KEY, FRAME_KEY, HEADERBAR_KEY};
    use crate::{Cx, El, Env, Runtime, el};

    fn view(_: &u32, _: &mut Cx<u32>) -> El {
        el().key("content").w_full().h_full()
    }

    let has_key = |rt: &Runtime<u32>, key: &str| {
        rt.tree.nodes.iter().any(|n| n.key.as_deref() == Some(key))
    };

    let mut rt = Runtime::new(0u32, view, (640.0, 480.0), Env { scale: 1.0, system_dark: true });
    rt.set_system_reduced_motion(false);
    rt.set_caption(Some(Caption::system_headerbar(ButtonLayout::default(), FLOATING)));
    rt.frame(0.0);
    assert!(has_key(&rt, FRAME_KEY));
    assert!(has_key(&rt, HEADERBAR_KEY));
    assert!(has_key(&rt, BUTTONS_KEY));
    assert!(has_key(&rt, EDGES_KEY));
    assert!(has_key(&rt, BORDER_KEY));

    // Fullscreen toggle alongside an animated update unmounts chrome immediately (no exit fade).
    rt.update(|s, _| *s += 1);
    rt.set_caption(Some(Caption::system_headerbar(
        ButtonLayout::default(),
        WindowState { full_screen: true, ..FLOATING },
    )));
    rt.frame(0.0);
    assert!(has_key(&rt, FRAME_KEY));
    assert!(!has_key(&rt, HEADERBAR_KEY));
    assert!(!has_key(&rt, BUTTONS_KEY));
    assert!(!has_key(&rt, EDGES_KEY));
    assert!(!has_key(&rt, BORDER_KEY));

    // Remounting then removing the caption (Titlebar::System -> Titlebar::None) also unmounts immediately.
    rt.set_caption(Some(Caption::system_headerbar(ButtonLayout::default(), FLOATING)));
    rt.frame(0.0);
    assert!(
        has_key(&rt, HEADERBAR_KEY)
            && has_key(&rt, BUTTONS_KEY)
            && has_key(&rt, EDGES_KEY)
            && has_key(&rt, BORDER_KEY)
    );

    rt.update(|s, _| *s += 1);
    rt.set_caption(None);
    rt.frame(0.0);
    assert!(!has_key(&rt, HEADERBAR_KEY));
    assert!(!has_key(&rt, BUTTONS_KEY));
    assert!(!has_key(&rt, EDGES_KEY));
    assert!(!has_key(&rt, BORDER_KEY));
}

#[test]
fn custom_titlebar_floating_wayland_border_ring_scales_with_zoom_passes_hits_and_clears_when_square() {
    use crate::titlebar::{BORDER_KEY, FRAME_KEY, HEADERBAR_KEY};
    use crate::{Cx, El, Env, Runtime, el};

    struct State {
        zoom: f32,
        presses: u32,
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        cx.zoom(s.zoom);
        el().key("content")
            .w_full()
            .h_full()
            .child(el().key("btn").size(120.0, 40.0).on_press(|s: &mut State| s.presses += 1))
    }

    let mut rt = Runtime::new(State { zoom: 1.0, presses: 0 }, view, (640.0, 480.0), Env { scale: 1.0, system_dark: true });
    let floating = Caption {
        csd_radius: SYSTEM_CORNER_RADIUS,
        ..Caption::own_frame(40.0, ButtonLayout::default(), FLOATING)
    };
    rt.set_caption(Some(floating));
    rt.frame(0.0);

    let border_idx = |rt: &Runtime<State>| {
        rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some(BORDER_KEY))
    };
    assert!(rt.tree.nodes.iter().any(|n| n.key.as_deref() == Some(FRAME_KEY)));
    assert!(!rt.tree.nodes.iter().any(|n| n.key.as_deref() == Some(HEADERBAR_KEY)));
    let ring = &rt.tree.nodes[border_idx(&rt).expect("floating Wayland custom titlebar mounts 1 pt border ring")];
    assert!(ring.inert(), "perimeter border ring must stay hit-transparent");
    assert!((ring.vis.border_width() - 1.0).abs() < 1e-4);
    assert_eq!(ring.vis.radii(), [SYSTEM_CORNER_RADIUS; 4]);

    // Clicks pass through the pinned perimeter border ring to content underneath.
    rt.pointer_down(24.0, 16.0);
    rt.pointer_up(24.0, 16.0);
    rt.frame(0.0);
    assert_eq!(rt.state.presses, 1, "inert border ring must never swallow presses");

    // Under UI zoom, border thickness and corner radius divide by zoom to stay 1 pt / 10 pt in window points.
    rt.update(|s, _| s.zoom = 1.5);
    rt.frame(0.0);
    let zoomed_ring = &rt.tree.nodes[border_idx(&rt).expect("border ring stays mounted under zoom")];
    assert!((zoomed_ring.vis.border_width() - 1.0 / 1.5).abs() < 1e-4);
    for r in zoomed_ring.vis.radii() {
        assert!((r - SYSTEM_CORNER_RADIUS / 1.5).abs() < 1e-4);
    }

    // Maximizing, tiling, or full screen clears csd_radius to 0.0 and removes the border ring.
    rt.set_caption(Some(Caption {
        csd_radius: 0.0,
        ..Caption::own_frame(40.0, ButtonLayout::default(), WindowState { maximized: true, ..FLOATING })
    }));
    rt.frame(0.0);
    assert!(border_idx(&rt).is_none(), "square window must omit floating perimeter border ring");
}

#[test]
fn effective_own_frame_matrix_covers_wayland_fallback_x11_and_env_overrides() {
    use crate::{DecorationMode, Titlebar};

    let modes = [DecorationMode::Unknown, DecorationMode::Server, DecorationMode::Client];
    for is_wayland in [false, true] {
        for env_raw in [None, Some("0"), Some("1")] {
            let forced_env = forced(env_raw);
            let forced_native = forced_env == Some(false);
            for titlebar_own in [false, true] {
                let tb = titlebar_own.then(|| Titlebar::new(40.0).own_frame(true));
                for probe_needs_frame in [false, true] {
                    let initial = decide_own_frame(tb, forced_env, is_wayland, || probe_needs_frame);
                    for mode in modes {
                        let expected = if !is_wayland {
                            initial
                        } else {
                            match mode {
                                DecorationMode::Server => false,
                                DecorationMode::Client => !forced_native,
                                _ => initial,
                            }
                        };
                        assert_eq!(
                            effective_own_frame(initial, forced_native, is_wayland, mode),
                            expected,
                            "wayland={is_wayland} env={env_raw:?} titlebar_own={titlebar_own} probe={probe_needs_frame} mode={mode:?}",
                        );
                    }
                }
            }
        }
    }

    // Confirmed Wayland Server is authoritative over own_frame(true) / RUNE_LINUX_FRAME=1,
    // while X11 retains creation-time own_frame and Unknown preserves it before configure.
    assert!(!effective_own_frame(true, false, true, DecorationMode::Server));
    assert!(effective_own_frame(true, false, true, DecorationMode::Unknown));
    assert!(effective_own_frame(true, false, false, DecorationMode::Server));
}
