//! Unit tests for premultiplied-to-straight RGBA8/BGRA8 conversion helpers.

#![forbid(unsafe_code)]

use super::{premul_to_straight_rgba, straight_alpha};

fn ref_srgb(decode: &[f32; 256], c: u8, a: u8) -> u8 {
    let alpha = f32::from(a) / 255.0;
    if alpha == 0.0 {
        0
    } else if alpha < 1.0 {
        let linear = decode[usize::from(c)] / alpha;
        (rune_core::color::srgb_encode(linear.clamp(0.0, 1.0)) * 255.0).round() as u8
    } else {
        c
    }
}

fn ref_linear(c: u8, a: u8) -> u8 {
    if a == 0 {
        0
    } else if a == 255 {
        c
    } else {
        let au = u32::from(a);
        ((u32::from(c) * 255 + au / 2) / au).min(255) as u8
    }
}

#[test]
fn straight_alpha_lut_matches_scalar_for_all_byte_pairs() {
    let decode: [f32; 256] =
        std::array::from_fn(|c| rune_core::color::srgb_decode(c as f32 / 255.0));
    for a in 0u8..=255 {
        for c in 0u8..=255 {
            let g = c.wrapping_add(85);
            let b = c.wrapping_add(170);
            let mut px = [c, g, b, a];
            straight_alpha(&mut px);
            assert_eq!(
                px,
                [ref_srgb(&decode, c, a), ref_srgb(&decode, g, a), ref_srgb(&decode, b, a), a],
                "mismatch for c={c}, a={a}"
            );
        }
    }
    // Explicit `c > a` clamp, `a == 0` zeroing, `a == 255` passthrough, and empty/short slices.
    let mut edge = [188, 255, 0, 128, 255, 128, 64, 0, 12, 34, 56, 255, 0xAA, 0xBB];
    straight_alpha(&mut edge);
    assert_eq!(edge, [255, 255, 0, 128, 0, 0, 0, 0, 12, 34, 56, 255, 0xAA, 0xBB]);
    let mut empty: [u8; 0] = [];
    straight_alpha(&mut empty);
}

#[test]
fn linear_unpremul_matches_scalar_for_all_byte_pairs() {
    for bgra in [false, true] {
        for a in 0u8..=255 {
            for c in 0u8..=255 {
                let g = c.wrapping_add(85);
                let b = c.wrapping_add(170);
                let mut px = [c, g, b, a];
                premul_to_straight_rgba(&mut px, bgra, false);
                let (src_r, src_b) = if bgra { (b, c) } else { (c, b) };
                assert_eq!(
                    px,
                    [ref_linear(src_r, a), ref_linear(g, a), ref_linear(src_b, a), a],
                    "mismatch for bgra={bgra}, c={c}, a={a}"
                );
            }
        }
    }
    // Verify clamping (`c > a`), `a == 0` zeroing, `a == 255` passthrough/swap, and tail bytes.
    let mut edge = [200, 255, 0, 128, 255, 128, 64, 0, 12, 34, 56, 255, 0xAA, 0xBB];
    premul_to_straight_rgba(&mut edge, true, false);
    assert_eq!(edge, [0, 255, 255, 128, 0, 0, 0, 0, 56, 34, 12, 255, 0xAA, 0xBB]);
}

#[test]
fn premul_to_straight_rgba_matches_reference_all_modes() {
    let decode: [f32; 256] =
        std::array::from_fn(|c| rune_core::color::srgb_decode(c as f32 / 255.0));
    const SAMPLES: &[u8] = &[
        17, 99, 240, 0,   // fully transparent
        0, 1, 255, 1,     // minimum nonzero alpha with c > a clamp
        188, 64, 12, 128, // mid alpha with sRGB c > a clamp and asymmetric RGB
        250, 128, 3, 254, // near-opaque alpha
        12, 34, 56, 255,  // fully opaque
    ];
    const TAIL: &[u8] = &[0xDE, 0xAD, 0xBE];

    for bgra in [false, true] {
        for srgb_target in [false, true] {
            let mut empty: [u8; 0] = [];
            premul_to_straight_rgba(&mut empty, bgra, srgb_target);
            for tail_len in 0..=TAIL.len() {
                let mut actual = SAMPLES.to_vec();
                actual.extend_from_slice(&TAIL[..tail_len]);
                let mut expected = actual.clone();
                for p in expected.as_chunks_mut::<4>().0 {
                    if bgra {
                        p.swap(0, 2);
                    }
                    let a = p[3];
                    if srgb_target {
                        for c in &mut p[..3] {
                            *c = ref_srgb(&decode, *c, a);
                        }
                    } else if a == 0 {
                        p[..3].fill(0);
                    } else if a != 255 {
                        for c in &mut p[..3] {
                            *c = ((u32::from(*c) * 255 + u32::from(a) / 2) / u32::from(a))
                                .min(255) as u8;
                        }
                    }
                }
                premul_to_straight_rgba(&mut actual, bgra, srgb_target);
                assert_eq!(
                    actual, expected,
                    "mismatch for bgra={bgra}, srgb_target={srgb_target}, tail_len={tail_len}"
                );
            }
        }
    }
}
