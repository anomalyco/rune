use crate::{Orientations, ScreenEdges, StatusBarStyle, SystemChrome};

use super::chrome::{
    ChromeUpdatePlan, FfiSystemChrome, OrientationRefresh,
    UI_INTERFACE_ORIENTATION_MASK_ALL_BUT_UPSIDE_DOWN,
    UI_INTERFACE_ORIENTATION_MASK_LANDSCAPE_LEFT, UI_INTERFACE_ORIENTATION_MASK_LANDSCAPE_RIGHT,
    UI_INTERFACE_ORIENTATION_MASK_PORTRAIT, UI_INTERFACE_ORIENTATION_MASK_PORTRAIT_UPSIDE_DOWN,
    UI_RECT_EDGE_BOTTOM, UI_RECT_EDGE_LEFT, UI_RECT_EDGE_NONE, UI_RECT_EDGE_RIGHT,
    UI_RECT_EDGE_TOP, UI_STATUS_BAR_STYLE_DARK_CONTENT, UI_STATUS_BAR_STYLE_DEFAULT,
    UI_STATUS_BAR_STYLE_LIGHT_CONTENT, deferred_screen_edges, orientation_mask, plan_update,
    status_bar_style,
};

#[test]
fn orientation_mask_maps_to_exact_uikit_constants() {
    assert_eq!(orientation_mask(None), None);
    assert_eq!(orientation_mask(Some(Orientations::NONE)), None);

    assert_eq!(
        orientation_mask(Some(Orientations::PORTRAIT)),
        Some(UI_INTERFACE_ORIENTATION_MASK_PORTRAIT)
    );
    assert_eq!(UI_INTERFACE_ORIENTATION_MASK_PORTRAIT, 1 << 1);

    assert_eq!(
        orientation_mask(Some(Orientations::PORTRAIT_UPSIDE_DOWN)),
        Some(UI_INTERFACE_ORIENTATION_MASK_PORTRAIT_UPSIDE_DOWN)
    );
    assert_eq!(UI_INTERFACE_ORIENTATION_MASK_PORTRAIT_UPSIDE_DOWN, 1 << 2);

    // Note UIKit's inverse mapping between UIDeviceOrientation and UIInterfaceOrientation:
    // UIInterfaceOrientationLandscapeRight = 3 (1 << 3 = 8),
    // UIInterfaceOrientationLandscapeLeft  = 4 (1 << 4 = 16).
    assert_eq!(
        orientation_mask(Some(Orientations::LANDSCAPE_RIGHT)),
        Some(UI_INTERFACE_ORIENTATION_MASK_LANDSCAPE_RIGHT)
    );
    assert_eq!(UI_INTERFACE_ORIENTATION_MASK_LANDSCAPE_RIGHT, 1 << 3);

    assert_eq!(
        orientation_mask(Some(Orientations::LANDSCAPE_LEFT)),
        Some(UI_INTERFACE_ORIENTATION_MASK_LANDSCAPE_LEFT)
    );
    assert_eq!(UI_INTERFACE_ORIENTATION_MASK_LANDSCAPE_LEFT, 1 << 4);

    assert_eq!(
        orientation_mask(Some(Orientations::LANDSCAPE)),
        Some(
            UI_INTERFACE_ORIENTATION_MASK_LANDSCAPE_LEFT
                | UI_INTERFACE_ORIENTATION_MASK_LANDSCAPE_RIGHT
        )
    );
    assert_eq!(
        orientation_mask(Some(Orientations::ALL_BUT_UPSIDE_DOWN)),
        Some(UI_INTERFACE_ORIENTATION_MASK_ALL_BUT_UPSIDE_DOWN)
    );
    assert_eq!(orientation_mask(Some(Orientations::ALL)), Some(0x1e));
}

#[test]
fn status_bar_style_and_deferred_edges_map_to_uikit_values() {
    assert_eq!(status_bar_style(StatusBarStyle::Auto), UI_STATUS_BAR_STYLE_DEFAULT);
    assert_eq!(status_bar_style(StatusBarStyle::Light), UI_STATUS_BAR_STYLE_LIGHT_CONTENT);
    assert_eq!(status_bar_style(StatusBarStyle::Dark), UI_STATUS_BAR_STYLE_DARK_CONTENT);
    assert_eq!(
        (
            UI_STATUS_BAR_STYLE_DEFAULT,
            UI_STATUS_BAR_STYLE_LIGHT_CONTENT,
            UI_STATUS_BAR_STYLE_DARK_CONTENT
        ),
        (0, 1, 3)
    );

    assert_eq!(deferred_screen_edges(ScreenEdges::NONE), UI_RECT_EDGE_NONE);
    assert_eq!(deferred_screen_edges(ScreenEdges::TOP), UI_RECT_EDGE_TOP);
    assert_eq!(deferred_screen_edges(ScreenEdges::LEFT), UI_RECT_EDGE_LEFT);
    assert_eq!(deferred_screen_edges(ScreenEdges::BOTTOM), UI_RECT_EDGE_BOTTOM);
    assert_eq!(deferred_screen_edges(ScreenEdges::RIGHT), UI_RECT_EDGE_RIGHT);
    assert_eq!(deferred_screen_edges(ScreenEdges::ALL), 0x0f);
}

#[test]
fn plan_update_routes_ios16_vs_legacy_and_skips_unchanged_categories() {
    let base = SystemChrome::default();
    assert!(!plan_update(base, base, true).any());
    assert!(!plan_update(base, base, false).any());

    let rotated = base.orientations(Orientations::LANDSCAPE);
    assert_eq!(
        plan_update(base, rotated, true),
        ChromeUpdatePlan {
            status_bar: false,
            home_indicator: false,
            deferred_edges: false,
            orientations: OrientationRefresh::Ios16,
        }
    );
    assert_eq!(
        plan_update(base, rotated, false),
        ChromeUpdatePlan {
            status_bar: false,
            home_indicator: false,
            deferred_edges: false,
            orientations: OrientationRefresh::Legacy,
        }
    );

    let full = SystemChrome::new()
        .orientations(Orientations::ALL)
        .status_bar_hidden(true)
        .status_bar_style(StatusBarStyle::Light)
        .home_indicator_auto_hidden(true)
        .deferred_system_gesture_edges(ScreenEdges::BOTTOM);
    assert_eq!(
        plan_update(base, full, true),
        ChromeUpdatePlan {
            status_bar: true,
            home_indicator: true,
            deferred_edges: true,
            orientations: OrientationRefresh::Ios16,
        }
    );
    // Toggling only status bar style leaves orientation, home indicator, and edges untouched.
    let style_flip = full.status_bar_style(StatusBarStyle::Dark);
    assert_eq!(
        plan_update(full, style_flip, true),
        ChromeUpdatePlan {
            status_bar: true,
            home_indicator: false,
            deferred_edges: false,
            orientations: OrientationRefresh::None,
        }
    );
}

#[test]
fn ffi_system_chrome_encodes_defaults_and_overrides() {
    let default_ffi = FfiSystemChrome::from_chrome(SystemChrome::default());
    assert_eq!(
        default_ffi,
        FfiSystemChrome {
            orientation_mask: 0,
            has_orientations: false,
            status_bar_hidden: false,
            status_bar_style: 0,
            home_indicator_auto_hidden: false,
            deferred_system_gesture_edges: 0,
        }
    );

    let empty_orient_ffi =
        FfiSystemChrome::from_chrome(SystemChrome::new().orientations(Orientations::NONE));
    assert!(!empty_orient_ffi.has_orientations);
    assert_eq!(empty_orient_ffi.orientation_mask, 0);

    let custom = SystemChrome::new()
        .orientations(Orientations::PORTRAIT | Orientations::LANDSCAPE_LEFT)
        .status_bar_hidden(true)
        .status_bar_style(StatusBarStyle::Dark)
        .home_indicator_auto_hidden(true)
        .deferred_system_gesture_edges(ScreenEdges::TOP | ScreenEdges::BOTTOM);
    assert_eq!(
        FfiSystemChrome::from_chrome(custom),
        FfiSystemChrome {
            orientation_mask: (UI_INTERFACE_ORIENTATION_MASK_PORTRAIT
                | UI_INTERFACE_ORIENTATION_MASK_LANDSCAPE_LEFT) as u32,
            has_orientations: true,
            status_bar_hidden: true,
            status_bar_style: 3,
            home_indicator_auto_hidden: true,
            deferred_system_gesture_edges: (UI_RECT_EDGE_TOP | UI_RECT_EDGE_BOTTOM) as u32,
        }
    );
}