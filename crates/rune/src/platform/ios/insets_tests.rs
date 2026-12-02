use super::insets::*;

#[test]
fn sanitize_scale_clamps_and_handles_invalid() {
    assert_eq!(sanitize_scale(2.0), 2.0);
    assert_eq!(sanitize_scale(3.0), 3.0);
    assert_eq!(sanitize_scale(0.0), 1.0);
    assert_eq!(sanitize_scale(-2.0), 1.0);
    assert_eq!(sanitize_scale(f32::NAN), 1.0);
    assert_eq!(sanitize_scale(f32::INFINITY), 1.0);
    assert_eq!(sanitize_scale(0.1), MIN_SCALE);
    assert_eq!(sanitize_scale(20.0), MAX_SCALE);
}

#[test]
fn sanitize_viewport_rejects_zero_negative_and_non_finite() {
    assert_eq!(sanitize_viewport(390.0, 844.0), Some((390.0, 844.0)));
    assert_eq!(sanitize_viewport(0.0, 844.0), None);
    assert_eq!(sanitize_viewport(390.0, 0.0), None);
    assert_eq!(sanitize_viewport(-10.0, 844.0), None);
    assert_eq!(sanitize_viewport(f32::NAN, 844.0), None);
    assert_eq!(sanitize_viewport(390.0, f32::INFINITY), None);
}

#[test]
fn ui_edge_insets_maps_top_left_bottom_right_to_css_top_right_bottom_left() {
    // Landscape iPhone with Dynamic Island on the left and home indicator at the bottom.
    assert_eq!(
        ui_edge_insets_to_safe_area(0.0, 59.0, 21.0, 12.0),
        [0.0, 12.0, 21.0, 59.0],
    );
    // Negative and non-finite insets clamp to zero.
    assert_eq!(
        ui_edge_insets_to_safe_area(59.0, -4.0, f32::NAN, f32::INFINITY),
        [59.0, 0.0, 0.0, 0.0],
    );
}

#[test]
fn sanitize_keyboard_inset_rejects_negative_and_non_finite() {
    assert_eq!(sanitize_keyboard_inset(336.0), 336.0);
    assert_eq!(sanitize_keyboard_inset(0.0), 0.0);
    assert_eq!(sanitize_keyboard_inset(-12.0), 0.0);
    assert_eq!(sanitize_keyboard_inset(f32::NAN), 0.0);
}

#[test]
fn user_interface_style_maps_light_dark_and_ignores_unspecified() {
    assert_eq!(user_interface_style_to_dark(UI_USER_INTERFACE_STYLE_LIGHT), Some(false));
    assert_eq!(user_interface_style_to_dark(UI_USER_INTERFACE_STYLE_DARK), Some(true));
    assert_eq!(user_interface_style_to_dark(UI_USER_INTERFACE_STYLE_UNSPECIFIED), None);
    assert_eq!(user_interface_style_to_dark(99), None);
}

#[test]
fn drawable_size_px_rounds_and_clamps_to_at_least_one() {
    assert_eq!(drawable_size_px((393.0, 852.0), 3.0), (1179, 2556));
    assert_eq!(drawable_size_px((375.0, 667.0), 2.0), (750, 1334));
    assert_eq!(drawable_size_px((0.0, 0.0), 3.0), (1, 1));
    assert_eq!(drawable_size_px((100.0, 200.0), f32::NAN), (100, 200));
}
