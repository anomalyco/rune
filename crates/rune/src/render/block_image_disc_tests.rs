//! Soft-edge anti-aliased 64×64 disc tests for ASTC 4×4 and BC7 Mode 6 block-compressed images:
//! native GPU texture gauge, multi-mip (64→32→16) edge parity over white & black, live proof
//! that double-premultiplication visibly darkens soft edges, and live proof that mip 1/2 are
//! sampled instead of mip 0.

use super::*;

fn disc_64_rgba(premul: bool) -> Vec<u8> {
    const RGB: [u8; 3] = [241, 121, 61];
    let mut out = vec![0u8; 64 * 64 * 4];
    for y in 0..64u32 {
        for x in 0..64u32 {
            let dist = (x as f32 + 0.5 - 32.0).hypot(y as f32 + 0.5 - 32.0);
            let a = (((24.75 - dist) / 1.5).clamp(0.0, 1.0) * 255.0).round() as u8;
            let at = ((y * 64 + x) * 4) as usize;
            if !premul {
                out[at..at + 4].copy_from_slice(&[RGB[0], RGB[1], RGB[2], a]);
            } else if a > 0 {
                let af = f32::from(a) / 255.0;
                for c in 0..3 {
                    let lin = crate::color::srgb_decode(f32::from(RGB[c]) / 255.0) * af;
                    out[at + c] =
                        (crate::color::srgb_encode(lin) * 255.0).round().clamp(0.0, 255.0) as u8;
                }
                out[at + 3] = a;
            }
        }
    }
    out
}

fn downsample_premul_2x2(w: u32, h: u32, src: &[u8]) -> Vec<u8> {
    let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
    let mut dst = vec![0u8; (nw * nh * 4) as usize];
    for y in 0..nh {
        for x in 0..nw {
            let (mut lin, mut sum_a) = ([0.0f32; 3], 0u32);
            for dy in 0..2u32 {
                for dx in 0..2u32 {
                    let sx = (x * 2 + dx).min(w - 1);
                    let sy = (y * 2 + dy).min(h - 1);
                    let si = ((sy * w + sx) * 4) as usize;
                    for c in 0..3 {
                        lin[c] += crate::color::srgb_decode(f32::from(src[si + c]) / 255.0);
                    }
                    sum_a += u32::from(src[si + 3]);
                }
            }
            let a = ((sum_a + 2) / 4) as u8;
            let di = ((y * nw + x) * 4) as usize;
            if a > 0 {
                let af = f32::from(a) / 255.0;
                for c in 0..3 {
                    let encoded = crate::color::srgb_encode((lin[c] * 0.25).min(af));
                    dst[di + c] = (encoded * 255.0).round().clamp(0.0, 255.0) as u8;
                }
                dst[di + 3] = a;
            }
        }
    }
    dst
}

fn unpremul_srgb_rgba(premul: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; premul.len()];
    for (dst, src) in out.chunks_exact_mut(4).zip(premul.chunks_exact(4)) {
        match src[3] {
            0 => {}
            255 => dst.copy_from_slice(src),
            a => {
                let af = f32::from(a) / 255.0;
                for c in 0..3 {
                    let lin = (crate::color::srgb_decode(f32::from(src[c]) / 255.0) / af).min(1.0);
                    dst[c] =
                        (crate::color::srgb_encode(lin) * 255.0).round().clamp(0.0, 255.0) as u8;
                }
                dst[3] = a;
            }
        }
    }
    out
}

/// Encodes one 4×4 RGBA8 block into ASTC 4×4 sRGB using void-extent for constant blocks or
/// single-partition CEM 10 (8-bit LDR RGB+scale+alpha) with a 4×4 3-bit weight grid (`0x53`),
/// returning `(block_bytes, exact_decoded_texels)`.
fn encode_astc_4x4_block(blk: [[u8; 4]; 16]) -> ([u8; 16], [[u8; 4]; 16]) {
    const W3: [u32; 8] = [0, 9, 18, 27, 37, 46, 55, 64];
    if blk.iter().all(|&p| p == blk[0]) {
        return (astc_void_extent(blk[0], true), blk);
    }
    let (mut min_p, mut max_p) = (blk[0], blk[0]);
    for &p in &blk[1..] {
        if (p[3], p[0]) < (min_p[3], min_p[0]) {
            min_p = p;
        }
        if (p[3], p[0]) > (max_p[3], max_p[0]) {
            max_p = p;
        }
    }
    let [v0, v1, v2] = [u32::from(max_p[0]), u32::from(max_p[1]), u32::from(max_p[2])];
    let scale = (0..=255u32)
        .min_by_key(|&s| {
            let dr = ((v0 * s) >> 8) as i32 - i32::from(min_p[0]);
            let dg = ((v1 * s) >> 8) as i32 - i32::from(min_p[1]);
            let db = ((v2 * s) >> 8) as i32 - i32::from(min_p[2]);
            dr * dr + dg * dg + db * db
        })
        .unwrap_or(0);
    let e0 = [
        ((v0 * scale) >> 8) as u8,
        ((v1 * scale) >> 8) as u8,
        ((v2 * scale) >> 8) as u8,
        min_p[3],
    ];
    let interp = |a: u8, b: u8, w: u32, srgb_rgb: bool| -> u8 {
        if srgb_rgb {
            let c0 = (u32::from(a) << 8) | 0x80;
            let c1 = (u32::from(b) << 8) | 0x80;
            (((c0 * (64 - w) + c1 * w + 32) >> 6) >> 8) as u8
        } else {
            let c0 = (u32::from(a) << 8) | u32::from(a);
            let c1 = (u32::from(b) << 8) | u32::from(b);
            ((((c0 * (64 - w) + c1 * w + 32) >> 6) * 255 + 32768) >> 16) as u8
        }
    };
    let (mut lo, mut hi, mut wlo) = (0u64, 0u64, 0u64);
    set_bits_128(&mut lo, &mut hi, 0, 11, 0x53); // 4×4 weight grid, 3-bit weights (range 5)
    set_bits_128(&mut lo, &mut hi, 11, 2, 0); // 1 partition
    set_bits_128(&mut lo, &mut hi, 13, 4, 10); // CEM 10: LDR RGB+scale+alpha (6 × 8-bit)
    for (i, v) in
        [v0, v1, v2, scale, u32::from(min_p[3]), u32::from(max_p[3])].into_iter().enumerate()
    {
        set_bits_128(&mut lo, &mut hi, 17 + i as u32 * 8, 8, v);
    }
    let mut dec = [[0u8; 4]; 16];
    for i in 0..16 {
        let (mut best_ix, mut best_err, mut best_px) = (0u32, i32::MAX, [0u8; 4]);
        for (ix, &w) in W3.iter().enumerate() {
            let px = [
                interp(e0[0], max_p[0], w, true),
                interp(e0[1], max_p[1], w, true),
                interp(e0[2], max_p[2], w, true),
                interp(e0[3], max_p[3], w, false),
            ];
            let err: i32 = (0..4).map(|c| (i32::from(px[c]) - i32::from(blk[i][c])).pow(2)).sum();
            if err < best_err {
                (best_ix, best_err, best_px) = (ix as u32, err, px);
            }
        }
        wlo |= u64::from(best_ix) << (i as u32 * 3);
        dec[i] = best_px;
    }
    hi |= wlo.reverse_bits();
    let mut out = [0u8; 16];
    out[0..8].copy_from_slice(&lo.to_le_bytes());
    out[8..16].copy_from_slice(&hi.to_le_bytes());
    (out, dec)
}

/// Encodes one 4×4 RGBA8 block into BC7 Mode 6 (7-bit + per-endpoint p-bit RGBA, 4-bit weights),
/// returning `(block_bytes, exact_decoded_texels)`.
fn encode_bc7_mode6_block(blk: [[u8; 4]; 16]) -> ([u8; 16], [[u8; 4]; 16]) {
    const W4: [u32; 16] = [0, 4, 9, 13, 17, 21, 26, 30, 34, 38, 43, 47, 51, 55, 60, 64];
    let (mut min_p, mut max_p) = (blk[0], blk[0]);
    for &p in &blk[1..] {
        if (p[3], p[0]) < (min_p[3], min_p[0]) {
            min_p = p;
        }
        if (p[3], p[0]) > (max_p[3], max_p[0]) {
            max_p = p;
        }
    }
    let quant_ep = |p: [u8; 4]| -> ([u8; 4], u8) {
        let cands: &[u8] = if p[3] == 0 || p[3] == 255 { &[p[3] & 1] } else { &[0, 1] };
        let (mut best_err, mut best) = (i32::MAX, ([0u8; 4], 0u8));
        for &pb in cands {
            let (mut ep, mut err) = ([0u8; 4], 0i32);
            for c in 0..4 {
                let top = ((i32::from(p[c]) - i32::from(pb) + 1) / 2).clamp(0, 127) as u8;
                ep[c] = (top << 1) | pb;
                err += (i32::from(ep[c]) - i32::from(p[c])).pow(2);
            }
            if err < best_err {
                (best_err, best) = (err, (ep, pb));
            }
        }
        best
    };
    let ((mut e0, mut p0), (mut e1, mut p1)) = (quant_ep(min_p), quant_ep(max_p));
    let mut idxs = [0u8; 16];
    for i in 0..16 {
        let (mut best_ix, mut best_err) = (0u8, i32::MAX);
        for (ix, &w) in W4.iter().enumerate() {
            let err: i32 = (0..4)
                .map(|c| {
                    let v = ((64 - w) * u32::from(e0[c]) + w * u32::from(e1[c]) + 32) >> 6;
                    (v as i32 - i32::from(blk[i][c])).pow(2)
                })
                .sum();
            if err < best_err {
                (best_ix, best_err) = (ix as u8, err);
            }
        }
        idxs[i] = best_ix;
    }
    if idxs[0] >= 8 {
        std::mem::swap(&mut e0, &mut e1);
        std::mem::swap(&mut p0, &mut p1);
        for ix in &mut idxs {
            *ix = 15 - *ix;
        }
    }
    let mut dec = [[0u8; 4]; 16];
    for i in 0..16 {
        let w = W4[idxs[i] as usize];
        for c in 0..4 {
            dec[i][c] = (((64 - w) * u32::from(e0[c]) + w * u32::from(e1[c]) + 32) >> 6) as u8;
        }
    }
    (bc7_mode6_pack(e0, p0, e1, p1, idxs), dec)
}

fn encode_rgba_to_blocks(w: u32, h: u32, rgba: &[u8], astc: bool) -> (Vec<u8>, Vec<u8>) {
    let (bx_n, by_n) = (w.div_ceil(4), h.div_ceil(4));
    let mut blocks = Vec::with_capacity((bx_n * by_n * 16) as usize);
    let mut decoded = vec![0u8; (w * h * 4) as usize];
    for by in 0..by_n {
        for bx in 0..bx_n {
            let mut blk = [[0u8; 4]; 16];
            for py in 0..4u32 {
                for px in 0..4u32 {
                    let sx = (bx * 4 + px).min(w - 1);
                    let sy = (by * 4 + py).min(h - 1);
                    let at = ((sy * w + sx) * 4) as usize;
                    blk[(py * 4 + px) as usize] =
                        [rgba[at], rgba[at + 1], rgba[at + 2], rgba[at + 3]];
                }
            }
            if blk.iter().all(|p| p[3] == 0) {
                blk = [[0; 4]; 16];
            }
            let (bytes, dec) =
                if astc { encode_astc_4x4_block(blk) } else { encode_bc7_mode6_block(blk) };
            blocks.extend_from_slice(&bytes);
            for py in 0..4u32 {
                let y = by * 4 + py;
                if y >= h {
                    break;
                }
                for px in 0..4u32 {
                    let x = bx * 4 + px;
                    if x >= w {
                        break;
                    }
                    let at = ((y * w + x) * 4) as usize;
                    decoded[at..at + 4].copy_from_slice(&dec[(py * 4 + px) as usize]);
                }
            }
        }
    }
    (blocks, decoded)
}

#[test]
fn disc_64x64_straight_and_premul_gauge_and_multimip_edge_parity() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let cache = ImageCache::new(Arc::new(|| {}));
    let straight_src = disc_64_rgba(false);
    let mut premul_src = vec![disc_64_rgba(true)];
    for s in [64u32, 32, 16, 8, 4, 2] {
        premul_src.push(downsample_premul_2x2(s, s, premul_src.last().unwrap()));
    }
    let feats = gpu.device.features();
    let formats: &[(u32, bool, bool)] = match (
        feats.contains(rune_gpu::Features::TEXTURE_COMPRESSION_ASTC),
        feats.contains(rune_gpu::Features::TEXTURE_COMPRESSION_BC),
    ) {
        (true, true) => &[(158, true, true), (146, false, true)],
        (true, false) => &[(158, true, true)],
        (false, true) => &[(146, false, true)],
        (false, false) => &[(158, true, false)],
    };

    for &(vk_fmt, astc, native) in formats {
        // 1. Real 64×64 anti-aliased disc (1.5 px radial AA edge, 7-level 2×2 box-filtered mip
        // chain): GPU texture gauge grows strictly by 4,096 B / 5,488 B (never 16,384 B).
        let (straight_blk, straight_dec) = encode_rgba_to_blocks(64, 64, &straight_src, astc);
        let (mut premul_levels, mut premul_dec) = (Vec::with_capacity(7), Vec::with_capacity(7));
        for (lv, s) in [64u32, 32, 16, 8, 4, 2, 1].into_iter().enumerate() {
            let (b, d) = encode_rgba_to_blocks(s, s, &premul_src[lv], astc);
            premul_levels.push(b);
            premul_dec.push(d);
        }
        let straight_img =
            cache.load(build_uncompressed_ktx2(vk_fmt, 64, 64, &[straight_blk], 1, 2, false));
        let premul_1_img = cache.load(build_uncompressed_ktx2(
            vk_fmt,
            64,
            64,
            &[premul_levels[0].clone()],
            1,
            2,
            true,
        ));
        let premul_chain_img =
            cache.load(build_uncompressed_ktx2(vk_fmt, 64, 64, &premul_levels, 1, 2, true));
        let double_premul_img =
            cache.load(build_uncompressed_ktx2(vk_fmt, 64, 64, &premul_levels, 1, 2, false));
        assert_eq!(
            (
                straight_img.wait(),
                premul_1_img.wait(),
                premul_chain_img.wait(),
                double_premul_img.wait(),
            ),
            (Ok([64, 64]), Ok([64, 64]), Ok([64, 64]), Ok([64, 64])),
        );
        assert_eq!(
            (
                straight_img.decoded_bytes(),
                premul_1_img.decoded_bytes(),
                premul_chain_img.decoded_bytes(),
            ),
            (4_096, 4_096, 5_488),
        );

        for (label, img, native_bytes) in [
            ("straight_64", &straight_img, 4_096u64),
            ("premul_64", &premul_1_img, 4_096),
            ("premul_chain", &premul_chain_img, 5_488),
        ] {
            let fmt = rune_gpu::TextureFormat::Rgba8UnormSrgb;
            let mut rt = Runtime::new(
                img.clone(),
                |i, _| el().size(64.0, 64.0).pixels(i.pixels()).image_filter(ImageFilter::Linear),
                (64.0, 64.0),
                Env::new(true, 1.0),
            );
            rt.set_srgb_blend(false);
            rt.frame(0.0);
            let mut ren = Renderer::new(&gpu.device, fmt);
            let off = Offscreen::with_format(&gpu.device, 64, 64, fmt);
            ren.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &off, &mut rt);
            assert_eq!(
                ren.image_texture_bytes(),
                if native { native_bytes } else { 64 * 64 * 4 },
                "vk={vk_fmt} {label} gauge",
            );
        }

        let straight_ref = Pixels::from_rgba(64, 64, straight_dec);
        let premul_refs = [
            Pixels::from_rgba(64, 64, unpremul_srgb_rgba(&premul_dec[0])),
            Pixels::from_rgba(32, 32, unpremul_srgb_rgba(&premul_dec[1])),
            Pixels::from_rgba(16, 16, unpremul_srgb_rgba(&premul_dec[2])),
        ];

        // 2. Soft anti-aliased edge parity (<= 2/255 on every pixel at 64×64, 32×32, 16×16 over
        // white and black), live proof that double-premultiplication visibly darkens soft edges
        // (>= 10/255), and live proof that mip 1/2 are sampled instead of mip 0 (>= 8/255 vs
        // single-mip `premul_1_img`).
        for (fmt, srgb_blend) in
            [(rune_gpu::TextureFormat::Rgba8UnormSrgb, false), (rune_gpu::TextureFormat::Rgba8Unorm, true)]
        {
            for bg in [Color::WHITE, Color::BLACK] {
                for (side, want_mip) in [(64u32, 0usize), (32, 1), (16, 2)] {
                    let (s, cols) = (side as f32, if want_mip == 0 { 5u32 } else { 4u32 });
                    let w = side * cols;
                    let col0 =
                        if want_mip == 0 { straight_img.clone() } else { premul_1_img.clone() };
                    let mut rt = Runtime::new(
                        (
                            col0,
                            premul_chain_img.clone(),
                            premul_refs[want_mip].clone(),
                            double_premul_img.clone(),
                            straight_ref.clone(),
                            bg,
                            s,
                            cols,
                        ),
                        |(c0, pi, pr, dp, sr, bg, s, cols), _| {
                            let r = row()
                                .size(*s * (*cols as f32), *s)
                                .fill(*bg)
                                .child(
                                    el().size(*s, *s)
                                        .pixels(c0.pixels())
                                        .image_filter(ImageFilter::Linear),
                                )
                                .child(
                                    el().size(*s, *s)
                                        .pixels(pi.pixels())
                                        .image_filter(ImageFilter::Linear),
                                )
                                .child(el().size(*s, *s).pixels(pr).image_filter(ImageFilter::Linear))
                                .child(
                                    el().size(*s, *s)
                                        .pixels(dp.pixels())
                                        .image_filter(ImageFilter::Linear),
                                );
                            if *cols == 5 {
                                r.child(
                                    el().size(*s, *s).pixels(sr).image_filter(ImageFilter::Linear),
                                )
                            } else {
                                r
                            }
                        },
                        (w as f32, s),
                        Env::new(true, 1.0),
                    );
                    rt.set_srgb_blend(srgb_blend);
                    rt.frame(0.0);
                    assert!(rt.images.pages.iter().any(|p| {
                        p.block_meta().is_some_and(|m| {
                            m.mip_count == 7 && m.mip_level == want_mip as u32 && m.premultiplied
                        })
                    }));
                    let mut ren = Renderer::new(&gpu.device, fmt);
                    let off = Offscreen::with_format(&gpu.device, w, side, fmt);
                    ren.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &off, &mut rt);
                    let raw = off.read(&gpu.device);
                    let (mut edge_pixels, mut max_double_diff, mut max_mip0_diff) =
                        (0usize, 0u8, 0u8);
                    for y in 0..side {
                        for x in 0..side {
                            let alpha = premul_dec[want_mip][((y * side + x) * 4 + 3) as usize];
                            let is_edge = (1..255).contains(&alpha);
                            if is_edge {
                                edge_pixels += 1;
                            }
                            let at = |col: u32| ((y * w + col * side + x) * 4) as usize;
                            let (c0, pp, rp, dp) = (
                                &raw[at(0)..at(0) + 4],
                                &raw[at(1)..at(1) + 4],
                                &raw[at(2)..at(2) + 4],
                                &raw[at(3)..at(3) + 4],
                            );
                            for c in 0..3 {
                                assert!(
                                    pp[c].abs_diff(rp[c]) <= 2,
                                    "vk={vk_fmt} {fmt:?} premul mip{want_mip} {side}x{side} ({x},{y}) a={alpha} ch {c}: {pp:?} vs {rp:?}",
                                );
                                if want_mip == 0 {
                                    let sr = &raw[at(4)..at(4) + 4];
                                    assert!(
                                        c0[c].abs_diff(sr[c]) <= 2,
                                        "vk={vk_fmt} {fmt:?} straight 64x64 ({x},{y}) ch {c}: {c0:?} vs {sr:?}",
                                    );
                                } else {
                                    max_mip0_diff = max_mip0_diff.max(pp[c].abs_diff(c0[c]));
                                }
                                if is_edge {
                                    max_double_diff = max_double_diff.max(dp[c].abs_diff(rp[c]));
                                }
                            }
                        }
                    }
                    assert!(
                        edge_pixels >= 32,
                        "vk={vk_fmt} mip{want_mip} expected >= 32 soft edge pixels, got {edge_pixels}",
                    );
                    assert!(
                        max_double_diff >= 10,
                        "vk={vk_fmt} {fmt:?} mip{want_mip} double-premul must visibly darken soft edge (got max delta {max_double_diff})",
                    );
                    if want_mip > 0 {
                        assert!(
                            max_mip0_diff >= 8,
                            "vk={vk_fmt} {fmt:?} mip{want_mip} must visibly differ from mip 0 (got max delta {max_mip0_diff})",
                        );
                    }
                }
            }
        }
    }
}
