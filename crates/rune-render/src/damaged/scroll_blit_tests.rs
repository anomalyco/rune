//! Unit tests for [`ScrollBlit`] validation, complement-strip viewport partitioning, and dirty
//! strip skip logic.

#![forbid(unsafe_code)]

use super::*;

#[test]
fn scroll_blit_validation_rejects_empty_zero_delta_overflow_and_oob() {
    let size = (1920, 1080);

    // Valid vertical scroll up (dy = -24) and horizontal slide left (dx = -12).
    let v = ScrollBlit { src_x: 240, src_y: 64, dst_x: 240, dst_y: 40, width: 1660, height: 1000 };
    assert!(v.is_valid_for(size));
    assert_eq!(v.delta(), (0, -24));
    assert_eq!(v.src_xywh(), [240, 64, 1660, 1000]);
    assert_eq!(v.dst_xywh(), [240, 40, 1660, 1000]);
    assert_eq!(v.src_rect_i32(), [240, 64, 1900, 1064]);
    assert_eq!(v.dst_rect_i32(), [240, 40, 1900, 1040]);

    let h = ScrollBlit { src_x: 264, src_y: 40, dst_x: 252, dst_y: 40, width: 1636, height: 1020 };
    assert!(h.is_valid_for(size));
    assert_eq!(h.delta(), (-12, 0));

    // Zero delta rejected.
    assert!(!ScrollBlit { src_x: 10, src_y: 10, dst_x: 10, dst_y: 10, width: 100, height: 100 }.is_valid_for(size));
    // Zero width or height rejected.
    assert!(!ScrollBlit { src_x: 10, src_y: 20, dst_x: 10, dst_y: 10, width: 0, height: 100 }.is_valid_for(size));
    assert!(!ScrollBlit { src_x: 10, src_y: 20, dst_x: 10, dst_y: 10, width: 100, height: 0 }.is_valid_for(size));
    // Out-of-bounds src or dst rejected.
    assert!(!ScrollBlit { src_x: 1900, src_y: 20, dst_x: 1890, dst_y: 20, width: 21, height: 100 }.is_valid_for(size));
    assert!(!ScrollBlit { src_x: 10, src_y: 10, dst_x: 10, dst_y: 1000, width: 100, height: 81 }.is_valid_for(size));
    // Arithmetic overflow rejected.
    assert!(!ScrollBlit { src_x: u32::MAX, src_y: 0, dst_x: 0, dst_y: 0, width: 1, height: 1 }.is_valid_for(size));
    assert!(!ScrollBlit { src_x: 0, src_y: 0, dst_x: 0, dst_y: u32::MAX, width: 1, height: 1 }.is_valid_for(size));
}

#[test]
fn complement_strips_partition_viewport_exactly_with_zero_overlap_and_zero_gaps() {
    let cases = [
        // Interior pane with margins on all 4 sides -> 4 strips.
        ((64u32, 48u32), ScrollBlit { src_x: 12, src_y: 14, dst_x: 10, dst_y: 8, width: 40, height: 30 }, 4usize),
        // Full-width top-aligned pane -> bottom strip only (1 strip).
        ((64, 48), ScrollBlit { src_x: 0, src_y: 8, dst_x: 0, dst_y: 0, width: 64, height: 40 }, 1),
        // Full-height left-aligned pane -> right strip only (1 strip).
        ((64, 48), ScrollBlit { src_x: 8, src_y: 0, dst_x: 0, dst_y: 0, width: 56, height: 48 }, 1),
        // Full-height right-aligned pane -> left strip only (1 strip).
        ((64, 48), ScrollBlit { src_x: 0, src_y: 0, dst_x: 8, dst_y: 0, width: 56, height: 48 }, 1),
        // Bottom-right pane -> top and left strips (2 strips).
        ((64, 48), ScrollBlit { src_x: 6, src_y: 12, dst_x: 10, dst_y: 12, width: 54, height: 36 }, 2),
    ];

    for (size, blit, expected_strips) in cases {
        let (strips, count) = blit.complement_strips(size);
        assert_eq!(count, expected_strips, "unexpected strip count for {blit:?}");

        // Paint coverage count per pixel across the whole viewport: every pixel must be hit once.
        let (w, h) = (size.0 as usize, size.1 as usize);
        let mut hits = vec![0u8; w * h];
        let mut mark = |[x, y, rw, rh]: [u32; 4]| {
            for py in y..y + rh {
                for px in x..x + rw {
                    hits[py as usize * w + px as usize] += 1;
                }
            }
        };
        mark(blit.dst_xywh());
        for &strip in &strips[..count] {
            mark(strip);
        }
        assert!(
            hits.iter().all(|&c| c == 1),
            "viewport partition failed for {blit:?}: zero_hits={}, multi_hits={}",
            hits.iter().filter(|&&c| c == 0).count(),
            hits.iter().filter(|&&c| c > 1).count(),
        );
    }

    // Invalid blit emits zero strips.
    let invalid = ScrollBlit { src_x: 0, src_y: 0, dst_x: 0, dst_y: 0, width: 10, height: 10 };
    assert_eq!(invalid.complement_strips((64, 48)).1, 0);
}

#[test]
fn strip_covered_by_dirty_skips_only_fully_contained_strips() {
    let dirty = [[0, 40, 64, 8], [56, 0, 8, 48]];
    assert!(strip_covered_by_dirty([0, 40, 64, 8], &dirty));
    assert!(strip_covered_by_dirty([4, 42, 32, 4], &dirty));
    assert!(strip_covered_by_dirty([56, 8, 8, 30], &dirty));
    // Partially covered strip must NOT be skipped.
    assert!(!strip_covered_by_dirty([0, 38, 64, 10], &dirty));
    assert!(!strip_covered_by_dirty([0, 0, 10, 40], &dirty));
}
