use super::{rgba_to_top_down_bgrx_on_white, rgba_to_top_down_bgrx_on_white_into};

#[test]
fn rgba_to_bgrx_bulk_white_and_transparent_parity() {
    let mut cases: Vec<Vec<u8>> = vec![
        vec![],
        vec![1, 2, 3],
        vec![0xFF; 4 * 64],
        vec![0x00; 4 * 64],
        vec![12, 34, 56, 0, 200, 100, 50, 0, 255, 255, 255, 255, 10, 20, 30, 255, 0, 0, 0, 0],
        vec![255, 255, 255, 255, 10, 20, 30, 128, 77, 66, 55],
    ];

    let mut sweep = Vec::with_capacity(256 * 6 * 4);
    for a in 0u8..=255 {
        for &(r, g, b) in &[
            (0, 0, 0),
            (1, 2, 3),
            (127, 128, 129),
            (254, 10, 200),
            (255, 255, 255),
            (a, 255 - a, a.wrapping_mul(37)),
        ] {
            sweep.extend_from_slice(&[r, g, b, a]);
        }
    }
    cases.push(sweep);

    for rgba in &cases {
        let expected = crate::pixels::to_bgrx_on_white(rgba);
        assert_eq!(rgba_to_top_down_bgrx_on_white(rgba), expected);
    }
}

#[test]
fn rgba_to_bgrx_scratch_reuses_capacity_without_bleed() {
    let mut scratch = Vec::new();

    let small = vec![10, 20, 30, 255, 0, 0, 0, 0];
    rgba_to_top_down_bgrx_on_white_into(&small, &mut scratch);
    assert_eq!(scratch, vec![30, 20, 10, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);

    let large: Vec<u8> = (0u32..(16 * 12))
        .flat_map(|i| {
            let v = i as u8;
            let a = match i % 4 {
                0 => 0,
                1 => 128,
                _ => 255,
            };
            [v, v.wrapping_mul(5), 255 - v, a]
        })
        .collect();
    rgba_to_top_down_bgrx_on_white_into(&large, &mut scratch);
    assert_eq!(scratch, crate::pixels::to_bgrx_on_white(&large));
    let peak_cap = scratch.capacity();
    assert!(peak_cap >= 16 * 12 * 4);

    // Equal-size page does not reallocate.
    let equal = vec![0xFF; 16 * 12 * 4];
    rgba_to_top_down_bgrx_on_white_into(&equal, &mut scratch);
    assert_eq!(scratch.capacity(), peak_cap);
    assert_eq!(scratch, vec![0xFF; 16 * 12 * 4]);

    // Smaller page keeps capacity and leaves no stale trailing bytes.
    let tiny = vec![12, 34, 56, 200];
    rgba_to_top_down_bgrx_on_white_into(&tiny, &mut scratch);
    assert_eq!(scratch.capacity(), peak_cap);
    assert_eq!(scratch, crate::pixels::to_bgrx_on_white(&tiny));

    // Empty page clears length while preserving capacity.
    rgba_to_top_down_bgrx_on_white_into(&[], &mut scratch);
    assert!(scratch.is_empty());
    assert_eq!(scratch.capacity(), peak_cap);
}
