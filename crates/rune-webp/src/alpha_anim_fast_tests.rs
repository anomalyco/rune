//! Differential tests for fused `ALPH` unfiltering, 4-pixel SWAR premultiplication, and
//! block-skipping / opaque-destination `ANMF` compositing.

use alloc::vec;
use alloc::vec::Vec;

use crate::alpha::{apply_raw_alpha_rgba8, extract_and_unfilter_rgba8};
use crate::anim::{blend_over, composite_rect};
use crate::{
    AlphaMode, AnimDecoder, BlendOp, DecodeLimits, DisposeOp, FrameInfo, WebpError,
    premultiply_channel, premultiply_rgba8, premultiply_rgba8_into,
};

fn next_u32(state: &mut u64) -> u32 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    (x >> 16) as u32
}

fn fill_bytes(len: usize, seed: u64) -> Vec<u8> {
    let mut state = seed | 1;
    (0..len).map(|_| (next_u32(&mut state) & 0xff) as u8).collect()
}

fn ref_unfilter_alpha(rgba: &mut [u8], w: usize, h: usize, filter: u8) {
    if w == 0 || h == 0 || filter == 0 {
        return;
    }
    let px = rgba.as_chunks_mut::<4>().0;
    if filter == 1 {
        for y in 0..h {
            let row = y * w;
            if y > 0 {
                px[row][3] = px[row][3].wrapping_add(px[row - w][3]);
            }
            for x in 1..w {
                px[row + x][3] = px[row + x][3].wrapping_add(px[row + x - 1][3]);
            }
        }
        return;
    }
    for x in 1..w {
        px[x][3] = px[x][3].wrapping_add(px[x - 1][3]);
    }
    for y in 1..h {
        let row = y * w;
        if filter == 2 {
            for x in 0..w {
                px[row + x][3] = px[row + x][3].wrapping_add(px[row - w + x][3]);
            }
        } else {
            px[row][3] = px[row][3].wrapping_add(px[row - w][3]);
            for x in 1..w {
                let l = i32::from(px[row + x - 1][3]);
                let t = i32::from(px[row - w + x][3]);
                let tl = i32::from(px[row - w + x - 1][3]);
                px[row + x][3] = px[row + x][3].wrapping_add((l + t - tl).clamp(0, 255) as u8);
            }
        }
    }
}

fn ref_premultiply_rgba8(rgba: &mut [u8]) {
    for px in rgba.chunks_exact_mut(4) {
        let a = px[3];
        if a == 0 {
            px[0..3].fill(0);
        } else if a != 255 {
            for c in 0..3 {
                px[c] = premultiply_channel(px[c], a);
            }
        }
    }
}

fn ref_blend_over(dst: &mut [u8; 4], src: &[u8; 4]) {
    let (sa, da) = (u32::from(src[3]), u32::from(dst[3]));
    if sa == 0 {
        return;
    }
    if sa == 255 || da == 0 {
        *dst = *src;
        return;
    }
    let sa_255 = sa * 255;
    let da_eff = da * (255 - sa);
    let out_a_255 = sa_255 + da_eff;
    let half = out_a_255 / 2;
    for c in 0..3 {
        dst[c] = ((u32::from(src[c]) * sa_255 + u32::from(dst[c]) * da_eff + half) / out_a_255) as u8;
    }
    dst[3] = ((out_a_255 + 127) / 255) as u8;
}

fn ref_composite_rect(canvas: &mut [u8], cw: usize, info: FrameInfo, src: &[u8]) {
    let (fx, fy, fw, fh) = (info.x as usize, info.y as usize, info.width as usize, info.height as usize);
    for row in 0..fh {
        for x in 0..fw {
            let (di, si) = (((fy + row) * cw + fx + x) * 4, (row * fw + x) * 4);
            let s = [src[si], src[si + 1], src[si + 2], src[si + 3]];
            if info.blend == BlendOp::None {
                canvas[di..di + 4].copy_from_slice(&s);
            } else {
                let mut d = [canvas[di], canvas[di + 1], canvas[di + 2], canvas[di + 3]];
                ref_blend_over(&mut d, &s);
                canvas[di..di + 4].copy_from_slice(&d);
            }
        }
    }
}

#[test]
fn alpha_raw_and_green_match_two_pass_reference() {
    let mut seed = 0x51a7_9c3du64;
    for w in [0usize, 1, 2, 3, 4, 7, 15, 16, 17, 65] {
        for h in [0usize, 1, 2, 5, 17] {
            for filter in 0u8..=4 {
                seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                let init = fill_bytes(w * h * 4, seed ^ 0x1111);
                let payload = fill_bytes(w * h, seed ^ 0x2222);
                let (mut raw_got, mut green_got) = (init.clone(), init.clone());
                if filter > 3 {
                    assert_eq!(apply_raw_alpha_rgba8(&mut raw_got, w, h, filter, &payload), Err(WebpError::InvalidAlpha));
                    assert_eq!(extract_and_unfilter_rgba8(&mut green_got, w, h, filter), Err(WebpError::InvalidAlpha));
                    assert_eq!(raw_got, init);
                    assert_eq!(green_got, init);
                    continue;
                }
                let mut raw_ref = init.clone();
                for (px, &a) in raw_ref.chunks_exact_mut(4).zip(&payload) {
                    px[3] = a;
                }
                ref_unfilter_alpha(&mut raw_ref, w, h, filter);
                assert_eq!(apply_raw_alpha_rgba8(&mut raw_got, w, h, filter, &payload), Ok(()));
                assert_eq!(raw_got, raw_ref, "raw w={w} h={h} f={filter}");

                let mut green_ref = init;
                for px in green_ref.chunks_exact_mut(4) {
                    px[3] = px[1];
                }
                ref_unfilter_alpha(&mut green_ref, w, h, filter);
                assert_eq!(extract_and_unfilter_rgba8(&mut green_got, w, h, filter), Ok(()));
                assert_eq!(green_got, green_ref, "green w={w} h={h} f={filter}");
            }
        }
    }

    let mut sentinel = [0x5au8; 16];
    assert_eq!(apply_raw_alpha_rgba8(&mut sentinel, 2, 2, 255, &[1, 2, 3, 4]), Err(WebpError::InvalidAlpha));
    assert_eq!(apply_raw_alpha_rgba8(&mut sentinel[..12], 2, 2, 0, &[1, 2, 3, 4]), Err(WebpError::InvalidBufferLength { expected: 16, actual: 12 }));
    assert_eq!(apply_raw_alpha_rgba8(&mut sentinel, 2, 2, 1, &[1, 2, 3]), Err(WebpError::UnexpectedEof));
    assert_eq!(extract_and_unfilter_rgba8(&mut sentinel[..12], 2, 2, 3), Err(WebpError::InvalidBufferLength { expected: 16, actual: 12 }));
    assert_eq!(sentinel, [0x5au8; 16]);
    assert_eq!(apply_raw_alpha_rgba8(&mut [], usize::MAX, 2, 0, &[]), Err(WebpError::InvalidAlpha));
    assert_eq!(extract_and_unfilter_rgba8(&mut [], usize::MAX / 2, 1, 0), Err(WebpError::InvalidAlpha));
    // Trailing raw bytes past `w * h` are ignored, preserving the prior `zip` contract.
    assert_eq!(apply_raw_alpha_rgba8(&mut sentinel, 2, 2, 0, &[10, 20, 30, 40, 99]), Ok(()));
    assert_eq!([sentinel[3], sentinel[7], sentinel[11], sentinel[15]], [10, 20, 30, 40]);

    // Gradient clamp extremes: L+T-TL = -255 -> 0 and +510 -> 255 (with wrapping add).
    let mut dst_neg = [0x33u8; 16];
    assert_eq!(apply_raw_alpha_rgba8(&mut dst_neg, 2, 2, 3, &[255, 1, 1, 77]), Ok(()));
    assert_eq!([dst_neg[3], dst_neg[7], dst_neg[11], dst_neg[15]], [255, 0, 0, 77]);
    let mut green_pos = [10u8, 0, 20, 99, 30, 255, 40, 88, 50, 255, 60, 77, 70, 5, 80, 66];
    assert_eq!(extract_and_unfilter_rgba8(&mut green_pos, 2, 2, 3), Ok(()));
    assert_eq!([green_pos[3], green_pos[7], green_pos[11], green_pos[15]], [0, 255, 255, 4]);
    assert_eq!([green_pos[0], green_pos[1], green_pos[2], green_pos[12]], [10, 0, 20, 70]);
}

fn assert_blend_eq(src: [u8; 4], dst: [u8; 4]) {
    let (mut got, mut expected) = (dst, dst);
    blend_over(&mut got, &src);
    ref_blend_over(&mut expected, &src);
    assert_eq!(got, expected, "src={src:?} dst={dst:?}");
}

#[test]
fn blend_over_exhaustive_opaque_dst_and_random_translucent() {
    let edges = [0u8, 1, 2, 63, 64, 127, 128, 129, 191, 253, 254, 255];
    for sa in 0u8..=255 {
        for sc in edges {
            for dc in edges {
                assert_blend_eq([sc, 255 - sc, sc ^ dc, sa], [dc, 255 - dc, dc.wrapping_add(17), 255]);
            }
        }
        for sc in 0u8..=255 {
            for dc in [0u8, 1, 127, 128, 254, 255] {
                assert_blend_eq([sc, sc, 255 - sc, sa], [dc, 255 - dc, dc, 255]);
            }
        }
    }
    let mut state = 0xdead_beef_cafe_babdu64;
    for i in 0u32..16_384 {
        let mut src = next_u32(&mut state).to_le_bytes();
        let mut dst = next_u32(&mut state).to_le_bytes();
        match i & 15 {
            0 => dst[3] = 255,
            1 => dst[3] = 0,
            2 => src[3] = 0,
            3 => src[3] = 255,
            _ => {}
        }
        assert_blend_eq(src, dst);
    }
}

#[test]
fn composite_rect_swar_block_skip_and_tails() {
    let (cw, ch) = (25usize, 6usize);
    let mut seed = 0x9e37_79b9u64;
    for fw in 0usize..=20 {
        for fh in 0usize..=3 {
            for pat in 0u8..6 {
                seed = seed.wrapping_mul(2_862_933_555_777_941_757).wrapping_add(3);
                let mut src = fill_bytes(fw * fh * 4, seed ^ 0xaa);
                for (i, px) in src.chunks_exact_mut(4).enumerate() {
                    px[3] = match pat {
                        0 => 0,
                        1 => 255,
                        2 => [128, 255, 255, 255][i & 3],
                        3 => [0, 0, 0, 73][i & 3],
                        4 => [0, 255][(i >> 2) & 1],
                        _ => px[3],
                    };
                }
                let base = fill_bytes(cw * ch * 4, seed ^ 0x55);
                for blend in [BlendOp::Alpha, BlendOp::None] {
                    let info = FrameInfo {
                        x: 2, y: 2, width: fw as u32, height: fh as u32,
                        duration_ms: 16, blend, dispose: DisposeOp::None,
                    };
                    let (mut got, mut expected) = (base.clone(), base.clone());
                    composite_rect(&mut got, cw as u32, info, &src);
                    ref_composite_rect(&mut expected, cw, info, &src);
                    assert_eq!(got, expected, "fw={fw} fh={fh} pat={pat} blend={blend:?}");
                }
            }
        }
    }
}

#[test]
fn premultiply_in_place_and_into_all_lengths_and_tails() {
    let mut seed = 0x1234_5678_9abcu64;
    for px_len in 0usize..=20 {
        for trail in 0usize..=3 {
            let aligned = px_len * 4;
            for mode in 0u8..7 {
                seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                let mut src = fill_bytes(aligned + trail, seed);
                for (i, px) in src.chunks_exact_mut(4).enumerate() {
                    px[3] = match mode {
                        0 => 255,
                        1 => 0,
                        2 => [255, 0, 255, 255][i & 3],
                        3 => [255, 255, 137, 255][i & 3],
                        4 => [0, 0, 0, 255][i & 3],
                        5 => [19, 0, 0, 0][i & 3],
                        _ => px[3],
                    };
                }
                let mut expected = src.clone();
                ref_premultiply_rgba8(&mut expected);
                let mut in_place = src.clone();
                premultiply_rgba8(&mut in_place);
                assert_eq!(in_place, expected, "in_place px={px_len} trail={trail} mode={mode}");
                let mut out = vec![0xa5u8; aligned + trail];
                premultiply_rgba8_into(&src, &mut out);
                assert_eq!(out[..aligned], expected[..aligned], "into px={px_len} mode={mode}");
                assert!(out[aligned..].iter().all(|&b| b == 0xa5));
            }
        }
    }
    let mut dst_long = [0x7eu8; 24];
    premultiply_rgba8_into(&[200, 100, 50, 128, 10, 20, 30, 0, 1, 2], &mut dst_long);
    assert_eq!(dst_long[..8], [
        premultiply_channel(200, 128), premultiply_channel(100, 128), premultiply_channel(50, 128),
        128, 0, 0, 0, 0,
    ]);
    assert!(dst_long[8..].iter().all(|&b| b == 0x7e));
    let mut dst_short = [0x99u8; 7];
    premultiply_rgba8_into(&[100, 150, 200, 255, 1, 2, 3, 4], &mut dst_short);
    assert_eq!(dst_short, [100, 150, 200, 255, 0x99, 0x99, 0x99]);
}

fn push_bits(bytes: &mut Vec<u8>, buf: &mut u64, bits: &mut u32, val: u32, n: u32) {
    *buf |= u64::from(val & ((1u32 << n) - 1)) << *bits;
    *bits += n;
    while *bits >= 8 {
        bytes.push((*buf & 0xff) as u8);
        *buf >>= 8;
        *bits -= 8;
    }
}

fn push_chunk(dst: &mut Vec<u8>, fourcc: &[u8; 4], payload: &[u8]) {
    dst.extend_from_slice(fourcc);
    dst.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    dst.extend_from_slice(payload);
    if payload.len() & 1 == 1 {
        dst.push(0);
    }
}

fn make_anmf_flat(info: FrameInfo, rgba: &[u8]) -> Vec<u8> {
    let (mut bytes, mut buf, mut bits) = (Vec::new(), 0u64, 0u32);
    push_bits(&mut bytes, &mut buf, &mut bits, 0, 3); // no transforms, cache, or meta
    for is_green in [true, false, false, false] {
        push_bits(&mut bytes, &mut buf, &mut bits, 0, 1);
        push_bits(&mut bytes, &mut buf, &mut bits, 8, 4);
        for i in 0usize..12 {
            push_bits(&mut bytes, &mut buf, &mut bits, u32::from(i == 11), 3);
        }
        push_bits(&mut bytes, &mut buf, &mut bits, u32::from(is_green), 1);
        if is_green {
            push_bits(&mut bytes, &mut buf, &mut bits, 3, 3);
            push_bits(&mut bytes, &mut buf, &mut bits, 254, 8);
        }
    }
    push_bits(&mut bytes, &mut buf, &mut bits, 0b0001, 4); // simple 1-symbol distance code (0)
    for px in rgba.chunks_exact(4) {
        for ch in [px[1], px[0], px[2], px[3]] {
            push_bits(&mut bytes, &mut buf, &mut bits, u32::from(ch.reverse_bits()), 8);
        }
    }
    if bits > 0 {
        bytes.push((buf & 0xff) as u8);
    }
    let mut vp8l = Vec::with_capacity(5 + bytes.len());
    vp8l.push(0x2f);
    vp8l.extend_from_slice(&((info.width - 1) | ((info.height - 1) << 14) | (1u32 << 28)).to_le_bytes());
    vp8l.extend_from_slice(&bytes);

    let mut out = Vec::new();
    for v in [info.x / 2, info.y / 2, info.width - 1, info.height - 1, info.duration_ms] {
        out.extend_from_slice(&v.to_le_bytes()[..3]);
    }
    out.push((u8::from(info.blend == BlendOp::None) << 1) | u8::from(info.dispose == DisposeOp::Background));
    push_chunk(&mut out, b"VP8L", &vp8l);
    out
}

#[test]
fn anim_decoder_read_frame_into_multiframe_premul_and_straight() {
    let (cw, ch, bg) = (17usize, 5usize, [120u8, 80, 40, 255]);
    let mut vp8x = [0u8; 10];
    vp8x[0] = (1 << 4) | (1 << 1);
    vp8x[4..7].copy_from_slice(&((cw - 1) as u32).to_le_bytes()[..3]);
    vp8x[7..10].copy_from_slice(&((ch - 1) as u32).to_le_bytes()[..3]);

    let mut f0 = fill_bytes(cw * ch * 4, 0x101);
    for (i, px) in f0.chunks_exact_mut(4).enumerate() {
        px[3] = [255, 0, 111, 255, 200][(i % cw) / 4];
    }
    let mut f1 = fill_bytes(11 * 3 * 4, 0x202);
    for (i, px) in f1.chunks_exact_mut(4).enumerate() {
        px[3] = [0, 255, 150][(i % 11) / 4];
    }
    let f2 = fill_bytes(9 * 3 * 4, 0x303);
    let frames = [
        (FrameInfo { x: 0, y: 0, width: 17, height: 5, duration_ms: 40, blend: BlendOp::None, dispose: DisposeOp::None }, f0.as_slice()),
        (FrameInfo { x: 2, y: 2, width: 11, height: 3, duration_ms: 60, blend: BlendOp::Alpha, dispose: DisposeOp::Background }, f1.as_slice()),
        (FrameInfo { x: 4, y: 0, width: 9, height: 3, duration_ms: 80, blend: BlendOp::Alpha, dispose: DisposeOp::None }, f2.as_slice()),
    ];

    let mut body = Vec::new();
    body.extend_from_slice(b"WEBP");
    push_chunk(&mut body, b"VP8X", &vp8x);
    push_chunk(&mut body, b"ANIM", &[bg[2], bg[1], bg[0], bg[3], 0, 0]);
    for (info, px) in frames {
        push_chunk(&mut body, b"ANMF", &make_anmf_flat(info, px));
    }
    let mut webp = Vec::new();
    webp.extend_from_slice(b"RIFF");
    webp.extend_from_slice(&(body.len() as u32).to_le_bytes());
    webp.extend_from_slice(&body);

    let limits = DecodeLimits::default();
    let mut dec_s = AnimDecoder::new(&webp, limits).unwrap();
    let mut dec_p = AnimDecoder::new(&webp, limits).unwrap();
    let mut dec_alloc = AnimDecoder::new(&webp, limits).unwrap();
    let mut canvas = vec![0u8; cw * ch * 4];
    for px in canvas.chunks_exact_mut(4) {
        px.copy_from_slice(&bg);
    }
    let (mut buf_s, mut buf_p) = (vec![0x5au8; cw * ch * 4], vec![0xc3u8; cw * ch * 4]);
    assert_eq!(
        dec_p.read_frame_into(&mut buf_p[..4], AlphaMode::Premultiplied),
        Err(WebpError::InvalidBufferLength { expected: cw * ch * 4, actual: 4 })
    );
    for (idx, (info, px)) in frames.into_iter().enumerate() {
        if idx == 2 {
            for y in 2..5 {
                for x in 2..13 {
                    canvas[(y * cw + x) * 4..(y * cw + x) * 4 + 4].copy_from_slice(&bg);
                }
            }
        }
        ref_composite_rect(&mut canvas, cw, info, px);
        let mut expected_p = canvas.clone();
        ref_premultiply_rgba8(&mut expected_p);
        buf_s.fill(0x5a);
        buf_p.fill(0xc3);
        assert_eq!(dec_s.read_frame_into(&mut buf_s, AlphaMode::Straight), Ok(Some(info.duration_ms)));
        assert_eq!(dec_p.read_frame_into(&mut buf_p, AlphaMode::Premultiplied), Ok(Some(info.duration_ms)));
        let cf = dec_alloc.next_composited(AlphaMode::Premultiplied).unwrap().unwrap();
        assert_eq!(buf_s, canvas, "straight frame {idx}");
        assert_eq!(buf_p, expected_p, "premul read_frame_into frame {idx}");
        assert_eq!(cf.pixels, expected_p, "premul next_composited frame {idx}");
    }
    assert_eq!(dec_s.read_frame_into(&mut buf_s, AlphaMode::Straight), Ok(None));
    assert_eq!(dec_p.read_frame_into(&mut buf_p, AlphaMode::Premultiplied), Ok(None));
}
