use alloc::vec;
use alloc::vec::Vec;

use super::{ColorStop, sort_stops};

fn stop(stop_offset: f32, palette_index: u16) -> ColorStop {
    ColorStop {
        stop_offset,
        palette_index,
        alpha: 1.0,
    }
}

#[test]
fn sort_stops_is_stable_and_treats_signed_zeros_as_equal() {
    let mut small = vec![
        stop(0.5, 0),
        stop(-0.0, 1),
        stop(0.0, 2),
        stop(-0.0, 3),
        stop(0.5, 4),
        stop(-0.25, 5),
        stop(0.0, 6),
        stop(-0.25, 7),
    ];
    sort_stops(&mut small);
    let ids: Vec<u16> = small.iter().map(|s| s.palette_index).collect();
    assert_eq!(ids, vec![5, 7, 1, 2, 3, 6, 0, 4]);
    let zero_bits: Vec<u32> = small[2..6]
        .iter()
        .map(|s| s.stop_offset.to_bits())
        .collect();
    assert_eq!(
        zero_bits,
        vec![
            (-0.0_f32).to_bits(),
            0.0_f32.to_bits(),
            (-0.0_f32).to_bits(),
            0.0_f32.to_bits(),
        ]
    );

    // Exceed `INLINE_KEY_CAP` (32) so the heap-allocated permutation path is exercised too.
    let offsets = [1.0_f32, 0.0, -0.0, 0.25, -0.5];
    let mut large: Vec<ColorStop> = (0..40u16)
        .map(|i| stop(offsets[usize::from(i) % offsets.len()], i))
        .collect();
    let mut expected = large.clone();
    expected.sort_by(|a, b| {
        let ka = if a.stop_offset == 0.0 {
            0.0
        } else {
            a.stop_offset
        };
        let kb = if b.stop_offset == 0.0 {
            0.0
        } else {
            b.stop_offset
        };
        ka.total_cmp(&kb)
    });
    sort_stops(&mut large);
    assert_eq!(
        large
            .iter()
            .map(|s| (s.palette_index, s.stop_offset.to_bits()))
            .collect::<Vec<_>>(),
        expected
            .iter()
            .map(|s| (s.palette_index, s.stop_offset.to_bits()))
            .collect::<Vec<_>>(),
    );
}
