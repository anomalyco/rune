use super::wayland_input_rect;

#[test]
fn wayland_input_rect_clamps_extreme_signed_span_without_i32_overflow() {
    // Previously `r[2].ceil() as i32 - x` overflowed `i32` on large negative-to-positive spans.
    assert_eq!(
        wayland_input_rect(&[-2_000_000_000.0, -1_500_000_000.0, 2_000_000_000.0, 1_500_000_000.0]),
        Some([-2_000_000_000, -1_500_000_000, i32::MAX, i32::MAX]),
    );
    assert_eq!(
        wayland_input_rect(&[f32::NEG_INFINITY, -10.2, f32::INFINITY, 20.4]),
        Some([i32::MIN, -11, i32::MAX, 32]),
    );
    assert_eq!(wayland_input_rect(&[10.2, 4.8, 30.1, 14.2]), Some([10, 4, 21, 11]));
    // Empty, inverted, and NaN rects produce `None`.
    assert_eq!(wayland_input_rect(&[10.0, 10.0, 10.0, 20.0]), None);
    assert_eq!(wayland_input_rect(&[20.0, 10.0, 10.0, 20.0]), None);
    assert_eq!(wayland_input_rect(&[f32::NAN, 0.0, 10.0, 10.0]), None);

    // Steady-state `Iterator::eq` comparison matches in-place buffer contents without collecting.
    let raw = [[1.5, 2.0, 11.2, 22.0], [5.0, 5.0, 5.0, 10.0], [-4.5, 0.0, 6.0, 8.2]];
    let stored: Vec<[i32; 4]> = raw.iter().filter_map(wayland_input_rect).collect();
    assert_eq!(stored, vec![[1, 2, 11, 20], [-5, 0, 11, 9]]);
    assert!(raw.iter().filter_map(wayland_input_rect).eq(stored.iter().copied()));
}
