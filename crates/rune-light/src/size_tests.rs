#![forbid(unsafe_code)]

use crate::renderer_sizes;

#[test]
fn renderer_sizes_clamp_zero_dimensions_and_preserve_positive_sizes() {
    assert_eq!(renderer_sizes(0, 0), ((1, 1), (1, 1), (16, 16)));
    assert_eq!(renderer_sizes(0, 100), ((1, 100), (1, 50), (16, 16)));
    assert_eq!(renderer_sizes(100, 0), ((100, 1), (50, 1), (16, 16)));
    assert_eq!(renderer_sizes(1, 1), ((1, 1), (1, 1), (16, 16)));
    assert_eq!(renderer_sizes(100, 70), ((100, 70), (50, 35), (16, 16)));
    assert_eq!(renderer_sizes(128, 129), ((128, 129), (64, 65), (16, 32)));
    assert_eq!(renderer_sizes(256, 160), ((256, 160), (128, 80), (32, 32)));
}
