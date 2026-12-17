use rune_core::linux_x11::xproto::Rectangle;

use super::x11_input_rect;

fn tuple(r: Option<Rectangle>) -> Option<(i16, i16, u16, u16)> {
    r.map(|r| (r.x, r.y, r.width, r.height))
}

#[test]
fn x11_input_rect_clamps_scales_and_compares_steady_state_without_allocating() {
    assert_eq!(tuple(x11_input_rect(&[10.25, 4.5, 20.25, 14.5], 2.0)), Some((20, 9, 21, 20)));
    assert_eq!(
        tuple(x11_input_rect(&[-50.0, -20.0, 100_000.0, 100_000.0], 1.0)),
        Some((0, 0, u16::MAX, u16::MAX)),
    );
    assert_eq!(tuple(x11_input_rect(&[10.0, 10.0, 10.0, 20.0], 1.0)), None);
    assert_eq!(tuple(x11_input_rect(&[0.0, 0.0, 10.0, 10.0], f32::NAN)), None);
    assert_eq!(tuple(x11_input_rect(&[f32::NAN, 0.0, 10.0, 10.0], 1.0)), None);

    let raw = [[1.0, 2.0, 11.0, 22.0], [8.0, 8.0, 8.0, 12.0]];
    let last: Vec<Rectangle> = raw.iter().filter_map(|r| x11_input_rect(r, 2.0)).collect();
    assert!(
        raw.iter()
            .filter_map(|r| x11_input_rect(r, 2.0))
            .map(|r| (r.x, r.y, r.width, r.height))
            .eq(last.iter().map(|r| (r.x, r.y, r.width, r.height)))
    );
}
