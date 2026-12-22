//! Unit tests for batched SWAR and palette-LUT VP8L inverse transforms.

use alloc::vec;
use alloc::vec::Vec;

use super::{
    OPAQUE_BLACK, Transform, add_pixels, add_pixels2, average2, average2_2,
    clamp_add_subtract_full, clamp_add_subtract_half, color_transform_delta,
    inverse_color_indexing, inverse_cross_color, inverse_predictor, inverse_subtract_green,
    select_predictor, subsample_size,
};
use crate::error::WebpError;

fn next_u32(state: &mut u64) -> u32 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    (x >> 16) as u32
}

fn fill_pixels(count: usize, seed: u64) -> Vec<[u8; 4]> {
    let mut state = seed | 1;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        out.push(next_u32(&mut state).to_le_bytes());
    }
    out
}

fn ref_predictor(
    pixels: &mut [[u8; 4]],
    width: usize,
    height: usize,
    size_bits: u32,
    block_w: usize,
    data: &[[u8; 4]],
) -> Result<(), WebpError> {
    if width == 0 || height == 0 {
        return Ok(());
    }
    pixels[0] = add_pixels(pixels[0], OPAQUE_BLACK);
    for x in 1..width {
        pixels[x] = add_pixels(pixels[x], pixels[x - 1]);
    }
    let sb = size_bits as usize;
    for y in 1..height {
        let row = y * width;
        pixels[row] = add_pixels(pixels[row], pixels[row - width]);
        let mode_row = (y >> sb) * block_w;
        for x in 1..width {
            let idx = row + x;
            let left = pixels[idx - 1];
            let top = pixels[idx - width];
            let top_right = pixels[idx - width + 1];
            let top_left = pixels[idx - width - 1];
            let pred = match data[mode_row + (x >> sb)][1] {
                0 => OPAQUE_BLACK,
                1 => left,
                2 => top,
                3 => top_right,
                4 => top_left,
                5 => average2(average2(left, top_right), top),
                6 => average2(left, top_left),
                7 => average2(left, top),
                8 => average2(top_left, top),
                9 => average2(top, top_right),
                10 => average2(average2(left, top_left), average2(top, top_right)),
                11 => select_predictor(left, top, top_left),
                12 => clamp_add_subtract_full(left, top, top_left),
                13 => clamp_add_subtract_half(average2(left, top), top_left),
                _ => return Err(WebpError::InvalidBitstream),
            };
            pixels[idx] = add_pixels(pixels[idx], pred);
        }
    }
    Ok(())
}

fn ref_color_indexing(
    pixels: &mut [[u8; 4]],
    unpacked_width: usize,
    packed_width: usize,
    height: usize,
    width_bits: u32,
    palette: &[[u8; 4]],
) {
    if width_bits == 0 {
        for px in &mut pixels[..unpacked_width * height] {
            *px = palette.get(usize::from(px[1])).copied().unwrap_or([0; 4]);
        }
        return;
    }
    let bpp = 8u32 >> width_bits;
    let mask = (1u8 << bpp) - 1;
    let sub_mask = (1usize << width_bits) - 1;
    let wb = width_bits as usize;
    for y in (0..height).rev() {
        let dst_row = y * unpacked_width;
        let src_row = y * packed_width;
        for x in (0..unpacked_width).rev() {
            let packed = pixels[src_row + (x >> wb)][1];
            let shift = ((x & sub_mask) as u32) * bpp;
            let idx = usize::from((packed >> shift) & mask);
            pixels[dst_row + x] = palette.get(idx).copied().unwrap_or([0; 4]);
        }
    }
}

#[test]
fn swar_pair_helpers_match_scalar_and_floor_average() {
    let edges = [0u8, 1, 2, 0x7f, 0x80, 0xfe, 0xff];
    for a0 in edges {
        for b0 in edges {
            let pa = [[a0, 0xff, a0 ^ 0x55, 0x80], [0x01, b0, 0xff, a0]];
            let pb = [[b0, 0x01, 0xff, 0x80], [0xff, a0, 0x02, b0]];
            assert_eq!(add_pixels2(pa, pb), [add_pixels(pa[0], pb[0]), add_pixels(pa[1], pb[1])]);
            assert_eq!(average2_2(pa, pb), [average2(pa[0], pb[0]), average2(pa[1], pb[1])]);
        }
    }
    for x in 0u8..=255 {
        for y in 0u8..=255 {
            let avg = ((u16::from(x) + u16::from(y)) / 2) as u8;
            let got = average2_2([[x, y, x, 255], [y, x, 0, x]], [[y, x, y, 254], [x, y, 1, y]]);
            assert_eq!(got, [[avg, avg, avg, 254], [avg, avg, 0, avg]]);
        }
    }
}

#[test]
fn subtract_green_batches_lengths_wraparound_and_sentinel() {
    let mut seed = 0x2468_ace0_1357_9bdfu64;
    for len in 0usize..=33 {
        let mut got = fill_pixels(len, u64::from(next_u32(&mut seed)));
        let mut expected = got.clone();
        for px in &mut expected {
            px[0] = px[0].wrapping_add(px[1]);
            px[2] = px[2].wrapping_add(px[1]);
        }
        inverse_subtract_green(&mut got);
        assert_eq!(got, expected, "len={len}");
    }
    let sentinel: [u8; 4] = [0xde, 0xad, 0xbe, 0xef];
    let mut buf = [
        [0xff, 0xff, 0x01, 0x7f],
        [0x80, 0x80, 0xff, 0x00],
        [0x00, 0xff, 0xfe, 0xaa],
        [0xc8, 0x64, 0x96, 0x55],
        [0x01, 0x00, 0xff, 0x11],
        sentinel,
    ];
    let mut expected = [buf[0], buf[1], buf[2], buf[3], buf[4]];
    for px in &mut expected {
        px[0] = px[0].wrapping_add(px[1]);
        px[2] = px[2].wrapping_add(px[1]);
    }
    assert_eq!(Transform::SubtractGreen { width: 5 }.apply_inverse(&mut buf, 1), Ok(()));
    assert_eq!(buf[..5], expected);
    assert_eq!(buf[5], sentinel);
}

#[test]
fn predictor_batched_modes_match_scalar_for_prime_widths() {
    let widths = [1usize, 2, 3, 7, 8, 9, 15, 16, 17, 31];
    let heights = [1usize, 2, 3, 5, 9];
    let mut seed = 0x1020_3040_5060_7081u64;
    for sb in 0u32..=4 {
        for width in widths {
            let bw = subsample_size(width as u32, sb) as usize;
            for height in heights {
                let bh = subsample_size(height as u32, sb) as usize;
                let base = fill_pixels(width * height, u64::from(next_u32(&mut seed)));
                for mode in 0u8..=13 {
                    let tiles = vec![[0x12, mode, 0x34, 0x56]; bw * bh];
                    let mut got = base.clone();
                    let mut expected = base.clone();
                    assert_eq!(inverse_predictor(&mut got, width, height, sb, bw, &tiles), Ok(()));
                    assert_eq!(ref_predictor(&mut expected, width, height, sb, bw, &tiles), Ok(()));
                    assert_eq!(got, expected, "mode={mode} sb={sb} w={width} h={height}");
                }
            }
        }
    }
    for mode in [3u8, 9] {
        let base = fill_pixels(9 * 3, 0x55aa_1234 + u64::from(mode));
        let tiles = [[0, 2, 0, 255], [0, mode, 0, 255]];
        let mut got = base.clone();
        let mut expected = base;
        assert_eq!(inverse_predictor(&mut got, 9, 3, 3, 2, &tiles), Ok(()));
        assert_eq!(ref_predictor(&mut expected, 9, 3, 3, 2, &tiles), Ok(()));
        assert_eq!(got, expected, "wrap mode={mode}");
    }
}

#[test]
fn color_indexing_lut_matches_scalar_and_in_place_origin() {
    let mut seed = 0x9988_7766_5544_3321u64;
    let pal_sizes = [0usize, 1, 2, 3, 5, 17, 255, 256, 260];
    let sentinel = [0xca, 0xfe, 0xba, 0xbe];
    for wb in 0u32..=3 {
        for unpacked_w in 1usize..=25 {
            let packed_w = subsample_size(unpacked_w as u32, wb) as usize;
            let pal_len = pal_sizes[(unpacked_w + wb as usize) % pal_sizes.len()];
            let palette = fill_pixels(pal_len, u64::from(next_u32(&mut seed)));
            for height in [1usize, 2, 3, 5] {
                let mut got = vec![sentinel; unpacked_w * height + 3];
                let packed = fill_pixels(packed_w * height, u64::from(next_u32(&mut seed)));
                got[..packed.len()].copy_from_slice(&packed);
                let mut expected = got.clone();
                inverse_color_indexing(&mut got, unpacked_w, packed_w, height, wb, &palette);
                ref_color_indexing(&mut expected, unpacked_w, packed_w, height, wb, &palette);
                assert_eq!(got, expected, "wb={wb} w={unpacked_w} h={height} pal={pal_len}");
            }
        }
    }
    let pal = fill_pixels(16, 0x7777);
    let mut buf1 = [[0xff, 0xa3, 0xff, 0xff], [0; 4]];
    inverse_color_indexing(&mut buf1, 2, 1, 1, 1, &pal);
    assert_eq!(buf1, [pal[3], pal[10]]);

    let mut buf2 = [[0xee, 0b11_10_01_00, 0xee, 0xee], [0; 4], [0; 4], [0; 4]];
    inverse_color_indexing(&mut buf2, 4, 1, 1, 2, &pal[..3]);
    assert_eq!(buf2, [pal[0], pal[1], pal[2], [0; 4]]);

    let mut buf3 = [[0; 4]; 8];
    buf3[0] = [0xdd, 0b1011_0100, 0xdd, 0xdd];
    let mut exp3 = buf3;
    inverse_color_indexing(&mut buf3, 8, 1, 1, 3, &pal[..2]);
    ref_color_indexing(&mut exp3, 8, 1, 1, 3, &pal[..2]);
    assert_eq!(buf3, exp3);

    let mut empty = [sentinel; 2];
    inverse_color_indexing(&mut empty, 0, 0, 4, 2, &pal);
    inverse_color_indexing(&mut empty, 4, 1, 0, 2, &pal);
    assert_eq!(empty, [sentinel; 2]);
}

#[test]
fn cross_color_handles_zero_and_nonzero_r_to_b_and_i8_extremes() {
    let coeffs = [-128i8, -127, -33, -32, -31, -1, 0, 1, 31, 32, 33, 126, 127];
    let mut seed = 0x0f1e_2d3c_4b5a_6979u64;
    for g_to_r in coeffs {
        for g_to_b in coeffs {
            for r_to_b in [0i8, i8::MIN, -1, 1, i8::MAX] {
                let tile = [[r_to_b as u8, g_to_b as u8, g_to_r as u8, 0x99]];
                let mut got = fill_pixels(17, u64::from(next_u32(&mut seed)));
                got[0] = [0x80, 0x80, 0x80, 0x01];
                got[1] = [0x7f, 0x7f, 0x7f, 0xfe];
                got[16] = [0xff, 0x80, 0x00, 0x42];
                let mut expected = got.clone();
                for px in &mut expected {
                    let gs = px[1] as i8;
                    let r = px[0].wrapping_add(color_transform_delta(g_to_r, gs));
                    px[0] = r;
                    px[2] = px[2]
                        .wrapping_add(color_transform_delta(g_to_b, gs))
                        .wrapping_add(color_transform_delta(r_to_b, r as i8));
                }
                inverse_cross_color(&mut got, 17, 1, 5, 1, &tile);
                assert_eq!(got, expected, "g_to_r={g_to_r} g_to_b={g_to_b} r_to_b={r_to_b}");
            }
        }
    }
    let all_g: Vec<[u8; 4]> =
        (0u8..=255).map(|g| [g.wrapping_mul(3), g, g ^ 0x5a, g.wrapping_add(17)]).collect();
    for r_to_b in [0u8, i8::MIN as u8, i8::MAX as u8] {
        let tile = [[r_to_b, i8::MIN as u8, i8::MAX as u8, 0]];
        let mut got = all_g.clone();
        let mut expected = all_g.clone();
        for px in &mut expected {
            let gs = px[1] as i8;
            let r = px[0].wrapping_add(color_transform_delta(i8::MAX, gs));
            px[0] = r;
            px[2] = px[2]
                .wrapping_add(color_transform_delta(i8::MIN, gs))
                .wrapping_add(color_transform_delta(r_to_b as i8, r as i8));
        }
        inverse_cross_color(&mut got, 256, 1, 8, 1, &tile);
        assert_eq!(got, expected, "r_to_b={r_to_b}");
    }
}
