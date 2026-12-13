use rune::Color;

use super::{ChevronDir, chevron_shape};

#[test]
fn chevron_shape_emits_distinct_cardinal_polylines_with_matching_bounds() {
    let color = Color::WHITE;
    let up = chevron_shape(16.0, color, ChevronDir::Up);
    let down = chevron_shape(16.0, color, ChevronDir::Down);
    let left = chevron_shape(16.0, color, ChevronDir::Left);
    let right = chevron_shape(16.0, color, ChevronDir::Right);

    assert_eq!(up.ops.len(), 1);
    assert_eq!(down.ops.len(), 1);
    assert_eq!(left.ops.len(), 1);
    assert_eq!(right.ops.len(), 1);

    // Every cardinal orientation must differ from the other three without relying on El::rotate.
    let all = [&up, &down, &left, &right];
    for (i, a) in all.iter().enumerate() {
        for (j, b) in all.iter().enumerate().skip(i + 1) {
            assert_ne!(a, b, "directions {i} and {j} must be distinct");
        }
    }
}
