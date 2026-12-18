use super::*;

#[test]
fn unpremul_recip_lut_is_bit_exact_and_overflow_free_for_all_256x256_pairs() {
    assert_eq!(UNPREMUL_RECIP[0], 0);
    assert_eq!(UNPREMUL_RECIP[255], 1 << UNPREMUL_SHIFT);
    for a in 0u8..=255 {
        let recip = UNPREMUL_RECIP[usize::from(a)];
        for c in 0u8..=255 {
            let prod = u32::from(c)
                .checked_mul(recip)
                .expect("c * recip must fit in u32");
            let biased = prod
                .checked_add(UNPREMUL_ROUND)
                .expect("c * recip + round must fit in u32");
            let got = (biased >> UNPREMUL_SHIFT).min(255) as u8;
            let expected = if a == 0 {
                0
            } else if a == 255 {
                c
            } else {
                let a32 = u32::from(a);
                ((u32::from(c) * 255 + (a32 >> 1)) / a32).min(255) as u8
            };
            assert_eq!(got, expected, "mismatch for c={c}, a={a}, recip={recip}");
            assert_eq!(unpremul_with_recip(c, recip), expected);
        }
    }
}

#[test]
fn swizzle_rows_match_scalar_oracle_across_lengths_0_to_140_pixels() {
    // Pattern 0 mixes alpha every pixel; pattern 1 groups 4-pixel all-opaque, all-zero, and mixed
    // runs so every 16-byte SIMD and 8-byte SWAR fast path executes.
    for pattern in [0u8, 1u8] {
        for len_px in 0usize..=140 {
            let byte_len = len_px * 4;
            let mut src = vec![0u8; byte_len];
            for (i, px) in src.chunks_exact_mut(4).enumerate() {
                px[0] = ((i * 31 + 7) & 0xff) as u8;
                px[1] = ((i * 47 + 13) & 0xff) as u8;
                px[2] = ((i * 73 + 29) & 0xff) as u8;
                px[3] = if pattern == 0 {
                    match i % 5 {
                        0 => 0,
                        1 => 255,
                        _ => ((i * 19 + 3) & 0xff) as u8,
                    }
                } else {
                    match (i / 4) % 3 {
                        0 => 255,
                        1 => 0,
                        _ => ((i * 19 + 3) & 0xff) as u8,
                    }
                };
            }

            let mut opaque_dst = vec![0xaa; byte_len];
            swizzle_opaque_row(&src, &mut opaque_dst);
            for (i, (s, d)) in src
                .chunks_exact(4)
                .zip(opaque_dst.chunks_exact(4))
                .enumerate()
            {
                // Opaque row swizzle swaps B and R while preserving alpha unchanged.
                assert_eq!(
                    d,
                    &[s[2], s[1], s[0], s[3]],
                    "opaque p={pattern} len_px={len_px} i={i}"
                );
            }

            let mut trans_dst = vec![0x55; byte_len];
            swizzle_transparent_row(&src, &mut trans_dst);
            let mut ref_px = [0u8; 4];
            for (i, (s, d)) in src
                .chunks_exact(4)
                .zip(trans_dst.chunks_exact(4))
                .enumerate()
            {
                swizzle_premul_pixel(s, &mut ref_px);
                assert_eq!(d, &ref_px, "transparent p={pattern} len_px={len_px} i={i}");
            }
        }
    }
}

#[test]
fn swizzle_bgra_strip_preserves_high_water_length_across_smaller_strips() {
    let make_bgra = |n_px: usize, seed: u8| -> Vec<u8> {
        let mut buf = vec![0u8; n_px * 4];
        for (i, px) in buf.chunks_exact_mut(4).enumerate() {
            px[0] = seed.wrapping_add(i as u8);
            px[1] = seed.wrapping_mul(3).wrapping_add(i as u8);
            px[2] = seed.wrapping_mul(7).wrapping_add(i as u8);
            px[3] = 0xff;
        }
        buf
    };

    let mut out = Vec::new();
    let large = make_bgra(64 * 32, 0x11);
    assert_eq!(
        swizzle_bgra_strip_to_rgba(&large, 64, 0, 64, 32, false, &mut out),
        Some(64 * 32 * 4),
    );
    let high_water_len = out.len();
    let high_water_cap = out.capacity();
    let saved_tail = out[32..].to_vec();

    // Small strip writes the prefix and leaves the initialized tail intact without shrinking `len`.
    let small = make_bgra(4 * 2, 0x42);
    assert_eq!(
        swizzle_bgra_strip_to_rgba(&small, 4, 0, 4, 2, false, &mut out),
        Some(32),
    );
    assert_eq!(out.len(), high_water_len);
    assert_eq!(out.capacity(), high_water_cap);
    assert_eq!(&out[32..], saved_tail.as_slice());
    let mut expected_small = vec![0u8; 32];
    swizzle_opaque_row(&small, &mut expected_small);
    assert_eq!(&out[..32], expected_small.as_slice());

    // Subsequent sub-width strip also reuses the high-water buffer without reallocation or zeroing.
    assert_eq!(
        swizzle_bgra_strip_to_rgba(&large, 64, 5, 3, 5, false, &mut out),
        Some(60),
    );
    assert_eq!(out.len(), high_water_len);
    assert_eq!(out.capacity(), high_water_cap);
    assert_eq!(&out[60..], &saved_tail[28..]);

    // Subsequent medium strip up to the high-water mark stays below `high_water_len`.
    let medium = make_bgra(64 * 16, 0x77);
    assert_eq!(
        swizzle_bgra_strip_to_rgba(&medium, 64, 0, 64, 16, false, &mut out),
        Some(4096),
    );
    assert_eq!(out.len(), high_water_len);
    assert_eq!(out.capacity(), high_water_cap);
    assert_eq!(&out[4096..], &saved_tail[4064..]);

    // Invalid input still returns `None` and clears `out`.
    assert_eq!(
        swizzle_bgra_strip_to_rgba(&medium, 64, 60, 8, 1, false, &mut out),
        None,
    );
    assert!(out.is_empty());
}

#[test]
fn swizzle_bgra_strip_grows_exact_without_geometric_doubling() {
    let mut out = Vec::new();
    let initial_len = 1920 * 16 * 4;
    let grown_len = 2048 * 16 * 4;
    let initial = vec![0x33u8; initial_len];
    let grown = vec![0x66u8; grown_len];

    assert_eq!(
        swizzle_bgra_strip_to_rgba(&initial, 1920, 0, 1920, 16, false, &mut out),
        Some(initial_len),
    );
    assert_eq!(out.capacity(), initial_len);

    // Growing slightly past the previous high-water mark must not double capacity (e.g. 2x).
    assert_eq!(
        swizzle_bgra_strip_to_rgba(&grown, 2048, 0, 2048, 16, false, &mut out),
        Some(grown_len),
    );
    assert_eq!(out.capacity(), grown_len);
    assert!(out.capacity() < initial_len * 2);
}
