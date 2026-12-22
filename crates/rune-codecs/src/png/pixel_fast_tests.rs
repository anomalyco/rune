use alloc::vec;
use alloc::vec::Vec;

use crate::{AlphaMode, CodecError, premultiply_channel};

use super::super::adam7::{pass_dimensions, scatter_row_bytes, scatter_row_native};
use super::super::{BitDepth, ColorType, InterlaceMethod, PngHeader, PngInfo, Transparency};
use super::{
    PaletteLut, expand_row_rgb8, expand_row_rgba8, premul_px, premultiply_rgba8_in_place,
};

const SENTINEL: u8 = 0xAA;
const GUARD: usize = 19;
const PASS_X0: [usize; 7] = [0, 4, 0, 2, 0, 1, 0];
const PASS_Y0: [usize; 7] = [0, 0, 4, 0, 2, 0, 1];
const PASS_DX: [usize; 7] = [8, 8, 4, 4, 2, 2, 1];
const PASS_DY: [usize; 7] = [8, 8, 8, 4, 4, 2, 2];

fn next_byte(state: &mut u64) -> u8 {
    *state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
    (*state >> 56) as u8
}

fn prng_bytes(seed: u64, len: usize) -> Vec<u8> {
    let mut state = seed;
    (0..len).map(|_| next_byte(&mut state)).collect()
}

fn ref_premul(src: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(src.len());
    for px in src.chunks_exact(4) {
        let a = px[3];
        out.extend_from_slice(&[
            premultiply_channel(px[0], a),
            premultiply_channel(px[1], a),
            premultiply_channel(px[2], a),
            a,
        ]);
    }
    out
}

fn make_palette(depth: BitDepth, len: usize, trns_len: usize) -> (Vec<[u8; 3]>, Option<Transparency>) {
    let mut state = 0x51A7_u64 ^ ((depth.bits() as u64) << 8) ^ (len as u64);
    let entries: Vec<[u8; 3]> =
        (0..len).map(|_| [next_byte(&mut state), next_byte(&mut state), next_byte(&mut state)]).collect();
    let trns = if trns_len > 0 {
        Some(Transparency::Indexed((0..trns_len).map(|_| next_byte(&mut state)).collect()))
    } else {
        None
    };
    (entries, trns)
}

fn build_lut(depth: BitDepth, entries: &[[u8; 3]], trns: Option<&Transparency>, alpha: AlphaMode) -> PaletteLut {
    let header = PngHeader {
        width: 1,
        height: 1,
        bit_depth: depth,
        color_type: ColorType::Indexed,
        interlace: InterlaceMethod::None,
    };
    let mut info = PngInfo::from_header(header);
    info.palette = Some(entries.to_vec());
    info.trns = trns.cloned();
    PaletteLut::from_info(&info, alpha).unwrap().unwrap()
}

fn ref_scatter_bytes(pass: usize, py: u32, pw: u32, fw: u32, bpp: usize, src: &[u8], dst: &mut [u8]) {
    let y = PASS_Y0[pass] + (py as usize) * PASS_DY[pass];
    for px in 0..(pw as usize) {
        let s = px * bpp;
        let d = (y * (fw as usize) + PASS_X0[pass] + px * PASS_DX[pass]) * bpp;
        dst[d..d + bpp].copy_from_slice(&src[s..s + bpp]);
    }
}

fn ref_scatter_subbyte(
    pass: usize,
    py: u32,
    pw: u32,
    full_row_bytes: usize,
    depth: BitDepth,
    src: &[u8],
    dst: &mut [u8],
) {
    let bits = usize::from(depth.bits());
    let ppb = 8 / bits;
    let mask = ((1u16 << bits) - 1) as u8;
    let y = PASS_Y0[pass] + (py as usize) * PASS_DY[pass];
    let dst_row = &mut dst[y * full_row_bytes..(y + 1) * full_row_bytes];
    for px in 0..(pw as usize) {
        let v = (src[px / ppb] >> (8 - bits - (px % ppb) * bits)) & mask;
        let x = PASS_X0[pass] + px * PASS_DX[pass];
        dst_row[x / ppb] |= v << (8 - bits - (x % ppb) * bits);
    }
}

#[test]
fn rgba8_swar_alpha_all_256_quads_and_tails() {
    for c in [0u8, 1, 63, 128, 254, 255] {
        assert_eq!(premul_px(c, 255 - c, c ^ 0x5A, 255), [c, 255 - c, c ^ 0x5A, 255]);
        assert_eq!(premul_px(c, 255 - c, c ^ 0x5A, 0), [0, 0, 0, 0]);
    }
    let alphas = [0u8, 1, 128, 255];
    let mut state = 0x1234_5678_u64;
    for a0 in alphas {
        for a1 in alphas {
            for a2 in alphas {
                for a3 in alphas {
                    let mut src = Vec::with_capacity(16 + GUARD);
                    for a in [a0, a1, a2, a3] {
                        src.extend_from_slice(&[
                            next_byte(&mut state),
                            next_byte(&mut state),
                            next_byte(&mut state),
                            a,
                        ]);
                    }
                    let expected = ref_premul(&src[..16]);
                    src.resize(16 + GUARD, SENTINEL);

                    let mut dst = vec![SENTINEL; 16 + GUARD];
                    assert_eq!(
                        expand_row_rgba8(
                            ColorType::Rgba,
                            BitDepth::Eight,
                            None,
                            None,
                            4,
                            AlphaMode::Premultiplied,
                            &src,
                            &mut dst,
                        ),
                        Ok(()),
                    );
                    assert_eq!(&dst[..16], expected.as_slice());
                    assert!(dst[16..].iter().all(|&b| b == SENTINEL));

                    for rem in 0..=3usize {
                        let mut inplace = src[..16].to_vec();
                        inplace.resize(16 + rem, SENTINEL);
                        premultiply_rgba8_in_place(&mut inplace);
                        assert_eq!(&inplace[..16], expected.as_slice());
                        assert!(inplace[16..].iter().all(|&b| b == SENTINEL));
                    }
                }
            }
        }
    }

    for width in 0..=33usize {
        for mode in [0u8, 1, 2] {
            let mut src = prng_bytes(0xA000 + (width as u64) * 7 + u64::from(mode), width * 4);
            for (i, px) in src.chunks_exact_mut(4).enumerate() {
                px[3] = match mode {
                    0 => 255,
                    1 => 0,
                    _ => alphas[(usize::from(px[3]) + i) & 3],
                };
            }
            let expected = ref_premul(&src);
            src.resize(width * 4 + GUARD, SENTINEL);

            let mut dst = vec![SENTINEL; width * 4 + GUARD];
            assert_eq!(
                expand_row_rgba8(
                    ColorType::Rgba,
                    BitDepth::Eight,
                    None,
                    None,
                    width,
                    AlphaMode::Premultiplied,
                    &src,
                    &mut dst,
                ),
                Ok(()),
            );
            assert_eq!(&dst[..width * 4], expected.as_slice());
            assert!(dst[width * 4..].iter().all(|&b| b == SENTINEL));

            let mut straight = vec![SENTINEL; width * 4 + GUARD];
            assert_eq!(
                expand_row_rgba8(
                    ColorType::Rgba,
                    BitDepth::Eight,
                    None,
                    None,
                    width,
                    AlphaMode::Straight,
                    &src,
                    &mut straight,
                ),
                Ok(()),
            );
            assert_eq!(&straight[..width * 4], &src[..width * 4]);
            assert!(straight[width * 4..].iter().all(|&b| b == SENTINEL));

            for rem in 0..=3usize {
                let mut inplace = src[..width * 4].to_vec();
                inplace.resize(width * 4 + rem, SENTINEL);
                premultiply_rgba8_in_place(&mut inplace);
                assert_eq!(&inplace[..width * 4], expected.as_slice());
                assert!(inplace[width * 4..].iter().all(|&b| b == SENTINEL));
            }
        }
    }
}

#[test]
fn rgb8_opaque_and_trns_widths_and_sentinels() {
    let trns_match = Transparency::Rgb(10, 20, 30);
    let trns_wide = Transparency::Rgb(10, 20, 256);
    for width in 0..=33usize {
        let mut src = prng_bytes(0xB000 + width as u64, width * 3);
        for (i, px) in src.chunks_exact_mut(3).enumerate() {
            if i == 0 || i + 1 == width || i == 4 {
                px.copy_from_slice(&[10, 20, 30]);
            } else if i == 5 {
                px.copy_from_slice(&[10, 20, 31]);
            }
        }
        src.resize(width * 3 + GUARD, SENTINEL);

        for trns in [None, Some(&trns_match), Some(&trns_wide)] {
            for alpha in [AlphaMode::Straight, AlphaMode::Premultiplied] {
                let mut dst = vec![SENTINEL; width * 4 + GUARD];
                assert_eq!(
                    expand_row_rgba8(ColorType::Rgb, BitDepth::Eight, trns, None, width, alpha, &src, &mut dst),
                    Ok(()),
                );
                let mut expected = Vec::with_capacity(width * 4);
                for s in src[..width * 3].chunks_exact(3) {
                    let hit = trns == Some(&Transparency::Rgb(u16::from(s[0]), u16::from(s[1]), u16::from(s[2])));
                    let px = match (hit, alpha) {
                        (true, AlphaMode::Premultiplied) => [0, 0, 0, 0],
                        (true, AlphaMode::Straight) => [s[0], s[1], s[2], 0],
                        (false, _) => [s[0], s[1], s[2], 255],
                    };
                    expected.extend_from_slice(&px);
                }
                assert_eq!(&dst[..width * 4], expected.as_slice());
                assert!(dst[width * 4..].iter().all(|&b| b == SENTINEL));
            }
        }
    }
}

#[test]
fn indexed_rows_all_depths_and_out_of_range_tail() {
    let cases = [
        (BitDepth::One, 2usize, 1usize),
        (BitDepth::One, 1, 0),
        (BitDepth::Two, 4, 2),
        (BitDepth::Two, 3, 1),
        (BitDepth::Four, 16, 7),
        (BitDepth::Four, 11, 5),
        (BitDepth::Eight, 256, 129),
        (BitDepth::Eight, 173, 40),
    ];
    for (depth, len, trns_len) in cases {
        let bits = usize::from(depth.bits());
        let ppb = 8 / bits;
        let max_vals = 1usize << bits;
        let (entries, trns) = make_palette(depth, len, trns_len);
        let lut_s = build_lut(depth, &entries, trns.as_ref(), AlphaMode::Straight);
        let lut_p = build_lut(depth, &entries, trns.as_ref(), AlphaMode::Premultiplied);
        let alphas = match &trns {
            Some(Transparency::Indexed(v)) => v.as_slice(),
            _ => &[],
        };

        for width in 0..=33usize {
            let row_bytes = width.div_ceil(ppb);
            let mut src = vec![0u8; row_bytes + GUARD];
            src[row_bytes..].fill(SENTINEL);
            let mut exp_s = Vec::with_capacity(width * 4);
            let mut exp_p = Vec::with_capacity(width * 4);
            let mut exp_rgb = Vec::with_capacity(width * 3);
            for i in 0..width {
                let idx = (i * 13 + len - 1) % len;
                let shift = 8 - bits - (i % ppb) * bits;
                src[i / ppb] |= (idx as u8) << shift;
                let [r, g, b] = entries[idx];
                let pa = alphas.get(idx).copied().unwrap_or(255);
                exp_s.extend_from_slice(&[r, g, b, pa]);
                exp_p.extend_from_slice(&premul_px(r, g, b, pa));
                exp_rgb.extend_from_slice(&[r, g, b]);
            }
            let rem_bits = (width % ppb) * bits;
            if rem_bits > 0 {
                src[row_bytes - 1] |= 0xFFu8 >> rem_bits;
            }

            let mut dst_s = vec![SENTINEL; width * 4 + GUARD];
            assert_eq!(
                expand_row_rgba8(ColorType::Indexed, depth, trns.as_ref(), Some(&lut_s), width, AlphaMode::Straight, &src, &mut dst_s),
                Ok(()),
            );
            assert_eq!(&dst_s[..width * 4], exp_s.as_slice());
            assert!(dst_s[width * 4..].iter().all(|&b| b == SENTINEL));

            let mut dst_p = vec![SENTINEL; width * 4 + GUARD];
            assert_eq!(
                expand_row_rgba8(ColorType::Indexed, depth, trns.as_ref(), Some(&lut_p), width, AlphaMode::Premultiplied, &src, &mut dst_p),
                Ok(()),
            );
            assert_eq!(&dst_p[..width * 4], exp_p.as_slice());
            assert!(dst_p[width * 4..].iter().all(|&b| b == SENTINEL));

            let mut dst_rgb = vec![SENTINEL; width * 3 + GUARD];
            assert_eq!(
                expand_row_rgb8(ColorType::Indexed, depth, Some(&lut_s), width, &src, &mut dst_rgb),
                Ok(()),
            );
            assert_eq!(&dst_rgb[..width * 3], exp_rgb.as_slice());
            assert!(dst_rgb[width * 3..].iter().all(|&b| b == SENTINEL));

            if width > 0 && len < max_vals {
                let last = width - 1;
                let shift = 8 - bits - (last % ppb) * bits;
                let slot_mask = (((1u16 << bits) - 1) as u8) << shift;
                src[last / ppb] = (src[last / ppb] & !slot_mask) | ((len as u8) << shift);
                let mut untouched = vec![SENTINEL; width * 4 + GUARD];
                assert_eq!(
                    expand_row_rgba8(ColorType::Indexed, depth, trns.as_ref(), Some(&lut_s), width, AlphaMode::Straight, &src, &mut untouched),
                    Err(CodecError::InvalidPalette),
                );
                assert!(untouched.iter().all(|&b| b == SENTINEL));
            }
        }
    }
}

#[test]
fn adam7_scatter_bytes_and_native_prime_dims() {
    let mut noop = vec![SENTINEL; 16];
    scatter_row_bytes(6, 0, 0, 4, 4, &[], &mut noop);
    assert!(noop.iter().all(|&b| b == SENTINEL));

    let formats = [
        (ColorType::Grayscale, BitDepth::One),
        (ColorType::Grayscale, BitDepth::Two),
        (ColorType::Grayscale, BitDepth::Four),
        (ColorType::Indexed, BitDepth::One),
        (ColorType::Indexed, BitDepth::Two),
        (ColorType::Indexed, BitDepth::Four),
        (ColorType::Grayscale, BitDepth::Eight),
        (ColorType::Grayscale, BitDepth::Sixteen),
        (ColorType::GrayscaleAlpha, BitDepth::Eight),
        (ColorType::Rgb, BitDepth::Eight),
        (ColorType::Rgba, BitDepth::Eight),
        (ColorType::Rgb, BitDepth::Sixteen),
        (ColorType::Rgba, BitDepth::Sixteen),
    ];
    for (w, h) in [(1u32, 1u32), (2, 2), (7, 9), (8, 4), (13, 17), (65, 33)] {
        for (color_type, depth) in formats {
            let header = PngHeader {
                width: w,
                height: h,
                bit_depth: depth,
                color_type,
                interlace: InterlaceMethod::Adam7,
            };
            let full_rb = header.row_bytes(w).unwrap() as usize;
            let full_len = full_rb * (h as usize);
            let fill = if depth.bits() >= 8 { 0x3C } else { 0 };
            let mut got = vec![fill; full_len + GUARD];
            let mut want = vec![fill; full_len + GUARD];
            got[full_len..].fill(SENTINEL);
            want[full_len..].fill(SENTINEL);

            let mut seed = 0xC000 ^ u64::from(w) ^ (u64::from(h) << 12) ^ (u64::from(depth.bits()) << 24);
            for pass in 0..7usize {
                let (pw, ph) = pass_dimensions(pass, w, h);
                if pw == 0 || ph == 0 {
                    continue;
                }
                let prb = header.row_bytes(pw).unwrap() as usize;
                for py in 0..ph {
                    seed = seed.wrapping_add(1);
                    let mut row = prng_bytes(seed, prb);
                    row.resize(prb + GUARD, SENTINEL);
                    scatter_row_native(pass, py, pw, w, full_rb, color_type, depth, &row, &mut got);
                    if depth.bits() >= 8 {
                        let bpp = color_type.channels() * usize::from(depth.bits() / 8);
                        ref_scatter_bytes(pass, py, pw, w, bpp, &row, &mut want);
                    } else {
                        ref_scatter_subbyte(pass, py, pw, full_rb, depth, &row, &mut want);
                    }
                }
            }
            assert_eq!(got, want);
        }
    }

    for depth in [BitDepth::One, BitDepth::Two, BitDepth::Four] {
        let bits = usize::from(depth.bits());
        let ppb = 8 / bits;
        for w in 1..=17u32 {
            let full_rb = (w as usize).div_ceil(ppb);
            let rem_bits = ((w as usize) % ppb) * bits;
            let mut dst = vec![0u8; full_rb * 2 + GUARD];
            dst[..full_rb].fill(0x55);
            dst[full_rb * 2..].fill(SENTINEL);
            if rem_bits > 0 {
                let mask = 0xFFu8 << (8 - rem_bits);
                dst[full_rb * 2 - 1] = 0x5A & !mask;
            }
            let mut want = dst.clone();
            let mut src = prng_bytes(0xD000 + u64::from(w) * 11 + bits as u64, full_rb);
            if rem_bits > 0 {
                let mask = 0xFFu8 << (8 - rem_bits);
                src[full_rb - 1] = (src[full_rb - 1] & mask) | (0xA5 & !mask);
            }
            scatter_row_native(6, 0, w, w, full_rb, ColorType::Grayscale, depth, &src, &mut dst);
            ref_scatter_subbyte(6, 0, w, full_rb, depth, &src, &mut want);
            assert_eq!(dst, want);
        }
    }
}
