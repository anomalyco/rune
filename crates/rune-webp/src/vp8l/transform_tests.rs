//! Unit tests for tile-hoisted VP8L inverse predictor and cross-color transforms.

use alloc::vec;
use alloc::vec::Vec;

use super::{
    OPAQUE_BLACK, Transform, add_pixels, average2, clamp_add_subtract_full,
    clamp_add_subtract_half, color_transform_delta, inverse_cross_color, inverse_predictor,
    select_predictor, subsample_size, tile_end,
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

fn make_pixels(count: usize, seed: u64) -> Vec<[u8; 4]> {
    let mut state = seed | 1;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        out.push(next_u32(&mut state).to_le_bytes());
    }
    out
}

fn ref_inverse_predictor(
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
            let mode = data[mode_row + (x >> sb)][1];
            let left = pixels[idx - 1];
            let top = pixels[idx - width];
            let top_right = pixels[idx - width + 1];
            let top_left = pixels[idx - width - 1];
            let pred = match mode {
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

fn ref_inverse_cross_color(
    pixels: &mut [[u8; 4]],
    width: usize,
    height: usize,
    size_bits: u32,
    block_w: usize,
    data: &[[u8; 4]],
) {
    let sb = size_bits as usize;
    for y in 0..height {
        let row = y * width;
        let tile_row = (y >> sb) * block_w;
        for x in 0..width {
            let cte = data[tile_row + (x >> sb)];
            let g_to_r = cte[2] as i8;
            let g_to_b = cte[1] as i8;
            let r_to_b = cte[0] as i8;
            let px = &mut pixels[row + x];
            let gs = px[1] as i8;
            let r = px[0].wrapping_add(color_transform_delta(g_to_r, gs));
            let b = px[2]
                .wrapping_add(color_transform_delta(g_to_b, gs))
                .wrapping_add(color_transform_delta(r_to_b, r as i8));
            px[0] = r;
            px[2] = b;
        }
    }
}

#[test]
fn predictor_matches_scalar_across_modes_and_dimensions() {
    let widths = [1usize, 2, 3, 4, 5, 7, 8, 9, 15, 16, 17, 33];
    let heights = [1usize, 2, 3, 5, 9];
    let mut seed = 0x1234_5678_9abc_def1u64;

    for sb in 0u32..=10 {
        for w in widths {
            let bw = subsample_size(w as u32, sb) as usize;
            for h in heights {
                let bh = subsample_size(h as u32, sb) as usize;
                let base = make_pixels(w * h, next_u32(&mut seed) as u64);

                for mode in 0u8..=13 {
                    let tiles = vec![[0xaa, mode, 0x55, 0xff]; bw * bh];
                    let mut got = base.clone();
                    let mut expected = base.clone();
                    assert_eq!(inverse_predictor(&mut got, w, h, sb, bw, &tiles), Ok(()));
                    assert_eq!(ref_inverse_predictor(&mut expected, w, h, sb, bw, &tiles), Ok(()));
                    assert_eq!(got, expected, "mode={mode} sb={sb} w={w} h={h}");
                }

                let mut mixed = make_pixels(bw * bh, next_u32(&mut seed) as u64);
                for px in &mut mixed {
                    px[1] %= 14;
                }
                let mut got = base.clone();
                let mut expected = base;
                assert_eq!(inverse_predictor(&mut got, w, h, sb, bw, &mixed), Ok(()));
                assert_eq!(ref_inverse_predictor(&mut expected, w, h, sb, bw, &mixed), Ok(()));
                assert_eq!(got, expected, "mixed sb={sb} w={w} h={h}");
            }
        }
    }
}

#[test]
fn predictor_right_edge_wrap_uses_updated_row_start() {
    // At w=5, sb=2 the trailing tile [4, 5) has length 1, so mode 3 must wrap to cur_row[0].
    let orig = make_pixels(10, 0xfeed_face);
    let tiles = [[0, 0, 0, 255], [0, 3, 0, 255]];
    let mut got = orig.clone();
    assert_eq!(inverse_predictor(&mut got, 5, 2, 2, 2, &tiles), Ok(()));
    let expected_row0 = add_pixels(orig[5], add_pixels(orig[0], OPAQUE_BLACK));
    assert_eq!(got[5], expected_row0);
    assert_eq!(got[9], add_pixels(orig[9], expected_row0));

    // Confirm wrap-around parity across every mode including singleton and multi-pixel end tiles.
    for sb in 0u32..=4 {
        for w in [2usize, 3, 4, 5, 9] {
            let bw = subsample_size(w as u32, sb) as usize;
            let bh = subsample_size(3, sb) as usize;
            let base = make_pixels(w * 3, (u64::from(sb) + 1) * 97 + w as u64);
            for mode in 0u8..=13 {
                let data = vec![[0, mode, 0, 255]; bw * bh];
                let mut actual = base.clone();
                let mut expected = base.clone();
                assert_eq!(inverse_predictor(&mut actual, w, 3, sb, bw, &data), Ok(()));
                assert_eq!(ref_inverse_predictor(&mut expected, w, 3, sb, bw, &data), Ok(()));
                assert_eq!(actual, expected, "wrap mode={mode} sb={sb} w={w}");
            }
        }
    }
}

#[test]
fn predictor_invalid_mode_order_and_unreachable_tiles() {
    // Reachable invalid mode must fail at the exact same (y, bx) partial mutation point.
    for bad in [14u8, 255] {
        for (sb, w, h, bad_ty, bad_tx) in
            [(2u32, 9usize, 5usize, 1usize, 1usize), (0, 5, 3, 2, 4), (3, 17, 9, 0, 2)]
        {
            let bw = subsample_size(w as u32, sb) as usize;
            let bh = subsample_size(h as u32, sb) as usize;
            let mut tiles = vec![[0, 10, 0, 255]; bw * bh];
            tiles[bad_ty * bw + bad_tx] = [0, bad, 0, 255];
            let base = make_pixels(w * h, 0x0bad_c0de);
            let mut got = base.clone();
            let mut expected = base;
            assert_eq!(
                inverse_predictor(&mut got, w, h, sb, bw, &tiles),
                Err(WebpError::InvalidBitstream),
            );
            assert_eq!(
                ref_inverse_predictor(&mut expected, w, h, sb, bw, &tiles),
                Err(WebpError::InvalidBitstream),
            );
            assert_eq!(got, expected, "bad={bad} sb={sb} w={w} h={h}");
        }
    }

    // Unreachable trailing columns and rows beyond (width - 1) >> sb must not error.
    let mut padded = [[0, 14, 0, 255]; 12];
    for ty in 0..2 {
        for tx in 0..2 {
            padded[ty * 4 + tx] = [0, 7, 0, 255];
        }
    }
    let base = make_pixels(5 * 5, 0x55aa);
    let mut got = base.clone();
    let mut expected = base;
    assert_eq!(inverse_predictor(&mut got, 5, 5, 2, 4, &padded), Ok(()));
    assert_eq!(ref_inverse_predictor(&mut expected, 5, 5, 2, 4, &padded), Ok(()));
    assert_eq!(got, expected);

    // width <= 1, height <= 1, and bx = 0 when sb = 0 never read those tile modes.
    let all_bad = [[0, 14, 0, 255]; 16];
    let mut col = make_pixels(5, 7);
    let mut col_ref = col.clone();
    assert_eq!(inverse_predictor(&mut col, 1, 5, 2, 1, &all_bad), Ok(()));
    assert_eq!(ref_inverse_predictor(&mut col_ref, 1, 5, 2, 1, &all_bad), Ok(()));
    assert_eq!(col, col_ref);

    let mut row = make_pixels(9, 11);
    let mut row_ref = row.clone();
    assert_eq!(inverse_predictor(&mut row, 9, 1, 2, 3, &all_bad), Ok(()));
    assert_eq!(ref_inverse_predictor(&mut row_ref, 9, 1, 2, 3, &all_bad), Ok(()));
    assert_eq!(row, row_ref);

    let mut sb0_tiles = [[0, 5, 0, 255]; 15];
    sb0_tiles[0] = [0, 14, 0, 255];
    sb0_tiles[5] = [0, 14, 0, 255];
    sb0_tiles[10] = [0, 14, 0, 255];
    let mut sb0 = make_pixels(15, 13);
    let mut sb0_ref = sb0.clone();
    assert_eq!(inverse_predictor(&mut sb0, 5, 3, 0, 5, &sb0_tiles), Ok(()));
    assert_eq!(ref_inverse_predictor(&mut sb0_ref, 5, 3, 0, 5, &sb0_tiles), Ok(()));
    assert_eq!(sb0, sb0_ref);

    let mut empty = [[9u8; 4]; 2];
    assert_eq!(inverse_predictor(&mut empty, 0, 2, 2, 0, &[]), Ok(()));
    assert_eq!(inverse_predictor(&mut empty, 2, 0, 2, 1, &[]), Ok(()));
    assert_eq!(empty, [[9u8; 4]; 2]);

    // Large size_bits must saturate to width without shift overflow.
    assert_eq!(tile_end(1, usize::BITS - 1, usize::MAX), usize::MAX);
    assert_eq!(tile_end(0, usize::BITS, 17), 17);
    let mut wide_sb = make_pixels(15, 19);
    let mut wide_sb_ref = wide_sb.clone();
    let single = [[0, 9, 0, 255]];
    assert_eq!(inverse_predictor(&mut wide_sb, 5, 3, usize::BITS - 1, 1, &single), Ok(()));
    assert_eq!(ref_inverse_predictor(&mut wide_sb_ref, 5, 3, usize::BITS - 1, 1, &single), Ok(()));
    assert_eq!(wide_sb, wide_sb_ref);
}

#[test]
fn cross_color_matches_scalar_and_skips_neutral_tiles() {
    let special: [[u8; 4]; 7] = [
        [0, 0, 0, 0],
        [0, 0, 0, 255],
        [i8::MIN as u8, i8::MAX as u8, i8::MIN as u8, 0],
        [i8::MAX as u8, i8::MIN as u8, i8::MAX as u8, 255],
        [1, 0, 0, 0],
        [0, 1, 0, 0],
        [0, 0, 1, 0],
    ];
    let widths = [0usize, 1, 2, 3, 4, 5, 7, 8, 9, 15, 16, 17, 33];
    let heights = [0usize, 1, 2, 3, 5, 9];
    let mut seed = 0xcafe_babe_1337_0001u64;

    for sb in 0u32..=10 {
        for w in widths {
            let bw = subsample_size(w as u32, sb) as usize;
            for h in heights {
                let bh = subsample_size(h as u32, sb) as usize;
                let mut tiles = make_pixels(bw * bh, next_u32(&mut seed) as u64);
                for (i, tile) in tiles.iter_mut().enumerate() {
                    if i % 3 == 0 {
                        *tile = special[(next_u32(&mut seed) as usize) % special.len()];
                    }
                }
                let base = make_pixels(w * h, next_u32(&mut seed) as u64);
                let mut got = base.clone();
                let mut expected = base;
                inverse_cross_color(&mut got, w, h, sb, bw, &tiles);
                ref_inverse_cross_color(&mut expected, w, h, sb, bw, &tiles);
                assert_eq!(got, expected, "sb={sb} w={w} h={h}");
            }
        }
    }

    // Neutral RGB tile with non-zero alpha leaves every pixel byte untouched.
    let orig = make_pixels(17 * 5, 42);
    let neutral = [[0, 0, 0, 255]; 10];
    let mut got = orig.clone();
    inverse_cross_color(&mut got, 17, 5, 2, 5, &neutral);
    assert_eq!(got, orig);

    // Oversized pixel buffers preserve trailing sentinel slots (used before ColorIndexing unpack).
    let sentinel = [0xde, 0xad, 0xbe, 0xef];
    let mut padded = make_pixels(7 * 5 + 11, 99);
    padded[35..].fill(sentinel);
    let mut expected_pred = padded[..35].to_vec();
    let pred_tiles = [[0, 10, 0, 255]; 4];
    assert_eq!(
        Transform::Predictor { width: 7, size_bits: 2, block_w: 2, data: pred_tiles.to_vec() }
            .apply_inverse(&mut padded, 5),
        Ok(()),
    );
    assert_eq!(ref_inverse_predictor(&mut expected_pred, 7, 5, 2, 2, &pred_tiles), Ok(()));
    assert_eq!(&padded[..35], expected_pred.as_slice());
    assert_eq!(padded[35..], [sentinel; 11]);

    let cc_tiles = [[i8::MIN as u8, 0, i8::MAX as u8, 255]; 4];
    let mut expected_cc = padded[..35].to_vec();
    assert_eq!(
        Transform::CrossColor { width: 7, size_bits: 2, block_w: 2, data: cc_tiles.to_vec() }
            .apply_inverse(&mut padded, 5),
        Ok(()),
    );
    ref_inverse_cross_color(&mut expected_cc, 7, 5, 2, 2, &cc_tiles);
    assert_eq!(&padded[..35], expected_cc.as_slice());
    assert_eq!(padded[35..], [sentinel; 11]);
}
