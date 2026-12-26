use super::{validate_scissor_rect, validate_viewport};

#[test]
fn scissor_rect_accepts_in_bounds_and_zero_sized() {
    assert!(validate_scissor_rect(0, 0, 128, 64, (128, 64)).is_ok());
    assert!(validate_scissor_rect(10, 20, 30, 40, (128, 64)).is_ok());
    assert!(validate_scissor_rect(128, 64, 0, 0, (128, 64)).is_ok());
}

#[test]
fn scissor_rect_rejects_overflow_and_out_of_bounds() {
    assert!(validate_scissor_rect(u32::MAX, 0, 1, 1, (128, 64)).is_err());
    assert!(validate_scissor_rect(0, u32::MAX, 1, 1, (128, 64)).is_err());
    assert!(validate_scissor_rect(100, 0, 29, 64, (128, 64)).is_err());
    assert!(validate_scissor_rect(0, 32, 128, 33, (128, 64)).is_err());
    assert!(validate_scissor_rect(0, 0, 1, 1, (0, 0)).is_err());
}

#[test]
fn viewport_accepts_valid_and_negative_origins() {
    assert!(validate_viewport(0.0, 0.0, 128.0, 64.0, 0.0, 1.0).is_ok());
    assert!(validate_viewport(-32.0, -16.0, 128.0, 64.0, 0.25, 0.75).is_ok());
    assert!(validate_viewport(0.0, 0.0, 1.0, 1.0, 0.5, 0.5).is_ok());
}

#[test]
fn viewport_rejects_non_finite_non_positive_and_bad_depth() {
    assert!(validate_viewport(f32::NAN, 0.0, 16.0, 16.0, 0.0, 1.0).is_err());
    assert!(validate_viewport(0.0, f32::INFINITY, 16.0, 16.0, 0.0, 1.0).is_err());
    assert!(validate_viewport(0.0, 0.0, 0.0, 16.0, 0.0, 1.0).is_err());
    assert!(validate_viewport(0.0, 0.0, 16.0, -1.0, 0.0, 1.0).is_err());
    assert!(validate_viewport(0.0, 0.0, 16.0, 16.0, -0.01, 1.0).is_err());
    assert!(validate_viewport(0.0, 0.0, 16.0, 16.0, 0.0, 1.01).is_err());
    assert!(validate_viewport(0.0, 0.0, 16.0, 16.0, 0.8, 0.2).is_err());
}
