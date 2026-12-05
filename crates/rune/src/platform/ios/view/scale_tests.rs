use crate::platform::ios::insets::{self, MAX_SCALE, MIN_SCALE};
use crate::platform::ios::machine::{self, Effect, Event, LinkState, State};

use super::scale::{
    DisplayScaleInputs, resolve_display_scale, scale_differs, should_notify_scale_change,
};

#[test]
fn resolve_prefers_window_scene_screen_over_default_metal_layer_scale() {
    // Reproduces #3890: UIKit leaves CAMetalLayer-backed UIView.contentScaleFactor at 1.0 on a
    // 3x Retina iPhone when RuneView joins a UIWindow.
    let scale = resolve_display_scale(DisplayScaleInputs {
        window_scene_screen: Some(3.0),
        window_screen: Some(3.0),
        trait_display: Some(0.0), // unspecified before first trait propagation
        current_content: Some(1.0),
    });
    assert_eq!(scale, 3.0);
    assert_eq!(insets::drawable_size_px((390.0, 844.0), scale), (1170, 2532));
}

#[test]
fn resolve_follows_strict_priority_order() {
    assert_eq!(
        resolve_display_scale(DisplayScaleInputs {
            window_scene_screen: Some(3.0),
            window_screen: Some(2.0),
            trait_display: Some(1.5),
            current_content: Some(1.0),
        }),
        3.0,
    );
    assert_eq!(
        resolve_display_scale(DisplayScaleInputs {
            window_scene_screen: None,
            window_screen: Some(2.0),
            trait_display: Some(1.5),
            current_content: Some(1.0),
        }),
        2.0,
    );
    assert_eq!(
        resolve_display_scale(DisplayScaleInputs {
            window_scene_screen: None,
            window_screen: None,
            trait_display: Some(2.0),
            current_content: Some(1.0),
        }),
        2.0,
    );
    assert_eq!(
        resolve_display_scale(DisplayScaleInputs {
            window_scene_screen: None,
            window_screen: None,
            trait_display: None,
            current_content: Some(3.0),
        }),
        3.0,
    );
    assert_eq!(resolve_display_scale(DisplayScaleInputs::default()), 1.0);
}

#[test]
fn resolve_preserves_host_preset_scale_while_detached_with_unspecified_trait_scale() {
    let scale = resolve_display_scale(DisplayScaleInputs {
        window_scene_screen: None,
        window_screen: None,
        trait_display: Some(0.0),
        current_content: Some(3.0),
    });
    assert_eq!(scale, 3.0);
}

#[test]
fn resolve_tracks_cross_display_moves_including_down_to_1x() {
    // Built-in Retina iPad (@2x) dragged to a 1x external monitor: window scale is authoritative
    // even though the view previously held a non-1.0 contentScaleFactor.
    assert_eq!(
        resolve_display_scale(DisplayScaleInputs {
            window_scene_screen: Some(1.0),
            window_screen: Some(1.0),
            trait_display: Some(1.0),
            current_content: Some(2.0),
        }),
        1.0,
    );
    // Dragged back from 1x external monitor to 2x built-in Retina display.
    assert_eq!(
        resolve_display_scale(DisplayScaleInputs {
            window_scene_screen: Some(2.0),
            window_screen: Some(2.0),
            trait_display: Some(2.0),
            current_content: Some(1.0),
        }),
        2.0,
    );
    // Moved between 2x and 3x screens.
    assert_eq!(
        resolve_display_scale(DisplayScaleInputs {
            window_scene_screen: Some(3.0),
            window_screen: Some(3.0),
            trait_display: Some(3.0),
            current_content: Some(2.0),
        }),
        3.0,
    );
}

#[test]
fn resolve_skips_nan_infinite_zero_and_negative_candidates() {
    for invalid in [0.0_f32, -0.0, -1.0, -3.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        // Invalid window_scene_screen falls back to window_screen.
        assert_eq!(
            resolve_display_scale(DisplayScaleInputs {
                window_scene_screen: Some(invalid),
                window_screen: Some(2.0),
                trait_display: Some(1.0),
                current_content: Some(1.0),
            }),
            2.0,
        );
        // Invalid window_scene_screen + window_screen falls back to trait_display.
        assert_eq!(
            resolve_display_scale(DisplayScaleInputs {
                window_scene_screen: Some(invalid),
                window_screen: Some(invalid),
                trait_display: Some(3.0),
                current_content: Some(1.0),
            }),
            3.0,
        );
        // Invalid first three fall back to current_content.
        assert_eq!(
            resolve_display_scale(DisplayScaleInputs {
                window_scene_screen: Some(invalid),
                window_screen: Some(invalid),
                trait_display: Some(invalid),
                current_content: Some(2.0),
            }),
            2.0,
        );
        // All invalid falls back to 1.0.
        assert_eq!(
            resolve_display_scale(DisplayScaleInputs {
                window_scene_screen: Some(invalid),
                window_screen: Some(invalid),
                trait_display: Some(invalid),
                current_content: Some(invalid),
            }),
            1.0,
        );
    }
}

#[test]
fn resolve_clamps_positive_out_of_range_scales() {
    assert_eq!(
        resolve_display_scale(DisplayScaleInputs {
            window_scene_screen: Some(0.1),
            ..Default::default()
        }),
        MIN_SCALE,
    );
    assert_eq!(
        resolve_display_scale(DisplayScaleInputs {
            window_scene_screen: Some(16.0),
            ..Default::default()
        }),
        MAX_SCALE,
    );
}

#[test]
fn scale_differs_handles_epsilon_and_invalid_values() {
    assert!(!scale_differs(3.0, 3.0));
    assert!(!scale_differs(2.0 + 1e-5, 2.0));
    assert!(scale_differs(1.0, 3.0));
    assert!(scale_differs(2.0, 1.0));
    assert!(scale_differs(1.5, 2.0));
    assert!(scale_differs(0.0, 1.0));
    assert!(scale_differs(-2.0, 2.0));
    assert!(scale_differs(f32::NAN, 2.0));
    assert!(scale_differs(f32::INFINITY, 2.0));
}

#[test]
fn should_notify_scale_change_triggers_only_on_real_scale_transitions() {
    // View or CAMetalLayer was updated -> always notify.
    assert!(should_notify_scale_change(true, Some(3.0), Some(3.0), 3.0));
    assert!(should_notify_scale_change(true, None, None, 3.0));

    // Unrelated trait change (e.g. dark mode / Dynamic Type) -> no spurious event.
    assert!(!should_notify_scale_change(false, Some(3.0), Some(3.0), 3.0));
    assert!(!should_notify_scale_change(false, None, Some(3.0), 3.0));
    assert!(!should_notify_scale_change(false, Some(0.0), Some(3.0), 3.0));
    assert!(!should_notify_scale_change(false, Some(f32::NAN), Some(3.0), 3.0));
    assert!(!should_notify_scale_change(false, Some(-2.0), Some(3.0), 3.0));
    assert!(!should_notify_scale_change(false, Some(20.0), Some(MAX_SCALE), MAX_SCALE));

    // External update changed contentScaleFactor before traitCollectionDidChange: fired.
    assert!(should_notify_scale_change(false, Some(2.0), Some(2.0), 1.0));
    assert!(should_notify_scale_change(false, Some(1.0), Some(1.0), 2.0));

    // Previous trait was nil/unspecified, but attached surface still holds stale scale.
    assert!(should_notify_scale_change(false, None, Some(1.0), 3.0));
    assert!(should_notify_scale_change(false, Some(0.0), Some(1.0), 3.0));
}

#[test]
fn machine_attaches_at_resolved_retina_scale_and_resizes_on_display_change() {
    let mut state = State::default();
    let initial_scale = resolve_display_scale(DisplayScaleInputs {
        window_scene_screen: Some(3.0),
        window_screen: Some(3.0),
        trait_display: Some(3.0),
        current_content: Some(1.0),
    });
    let attach_fx: Vec<Effect> = machine::step(
        &mut state,
        Event::WindowAttached {
            viewport: (390.0, 844.0),
            scale: initial_scale,
            dark: true,
            safe_area: [0.0; 4],
        },
    )
    .into_iter()
    .collect();
    assert!(attach_fx.contains(&Effect::AttachSurface {
        viewport: (390.0, 844.0),
        scale: 3.0,
    }));

    // Pause at rest after first frame.
    let frame_fx: Vec<Effect> = machine::step(
        &mut state,
        Event::FrameDone {
            animating: false,
            wake_after_secs: None,
        },
    )
    .into_iter()
    .collect();
    assert!(frame_fx.contains(&Effect::StopDisplayLink));
    assert_eq!(state.link, LinkState::Stopped);

    // Same point bounds moved to a 1x external monitor -> ResizeSurface + StartDisplayLink.
    let external_scale = resolve_display_scale(DisplayScaleInputs {
        window_scene_screen: Some(1.0),
        window_screen: Some(1.0),
        trait_display: Some(1.0),
        current_content: Some(3.0),
    });
    let resize_fx: Vec<Effect> = machine::step(
        &mut state,
        Event::LayoutChanged {
            viewport: (390.0, 844.0),
            scale: external_scale,
        },
    )
    .into_iter()
    .collect();
    assert!(resize_fx.contains(&Effect::ResizeSurface {
        viewport: (390.0, 844.0),
        scale: 1.0,
    }));
    assert!(resize_fx.contains(&Effect::StartDisplayLink));
}
