use super::keyboard::{keyboard_inset_from_rects, objc_type_is_cgrect};

#[test]
fn docked_keyboard_reports_bottom_overlap_in_points() {
    let view = [0.0, 0.0, 393.0, 852.0];
    let kb = [0.0, 540.0, 393.0, 312.0];
    assert_eq!(keyboard_inset_from_rects(view, kb), 312.0);
}

#[test]
fn dismissed_or_non_overlapping_keyboard_reports_zero() {
    let view = [0.0, 0.0, 393.0, 852.0];
    // Below bottom edge (dismissed).
    assert_eq!(keyboard_inset_from_rects(view, [0.0, 852.0, 393.0, 312.0]), 0.0);
    assert_eq!(keyboard_inset_from_rects(view, [0.0, 900.0, 393.0, 312.0]), 0.0);
    // Above top edge.
    assert_eq!(keyboard_inset_from_rects(view, [0.0, -312.0, 393.0, 312.0]), 0.0);
    // Side-by-side embedded view with no horizontal overlap.
    assert_eq!(keyboard_inset_from_rects([0.0, 0.0, 300.0, 800.0], [320.0, 500.0, 300.0, 300.0]), 0.0);
}

#[test]
fn partially_overlapping_embedded_view_clamps_to_view_height() {
    // Embedded view ends above screen bottom; keyboard extends past view bottom.
    assert_eq!(keyboard_inset_from_rects([0.0, 0.0, 393.0, 400.0], [0.0, 260.0, 393.0, 312.0]), 140.0);
    // Keyboard taller than the entire embedded view clamps to view height.
    assert_eq!(keyboard_inset_from_rects([0.0, 0.0, 393.0, 200.0], [0.0, -50.0, 393.0, 312.0]), 200.0);
}

#[test]
fn non_finite_or_empty_rects_report_zero() {
    let view = [0.0, 0.0, 393.0, 852.0];
    assert_eq!(keyboard_inset_from_rects(view, [0.0, f32::NAN, 393.0, 312.0]), 0.0);
    assert_eq!(keyboard_inset_from_rects(view, [0.0, 540.0, 393.0, f32::INFINITY]), 0.0);
    assert_eq!(keyboard_inset_from_rects([0.0, 0.0, 0.0, 852.0], [0.0, 540.0, 393.0, 312.0]), 0.0);
    assert_eq!(keyboard_inset_from_rects(view, [0.0, 540.0, 393.0, 0.0]), 0.0);
}

#[test]
fn objc_type_validator_accepts_only_cgrect_encodings() {
    assert!(objc_type_is_cgrect("{CGRect={CGPoint=dd}{CGSize=dd}}"));
    assert!(objc_type_is_cgrect("{CGRect={CGPoint=ff}{CGSize=ff}}"));
    assert!(objc_type_is_cgrect("{?={?=dd}{?=dd}}"));
    assert!(!objc_type_is_cgrect("{CGPoint=dd}"));
    assert!(!objc_type_is_cgrect("{CGSize=dd}"));
    assert!(!objc_type_is_cgrect("q"));
    assert!(!objc_type_is_cgrect("d"));
    assert!(!objc_type_is_cgrect(""));
}