//! Parity and cancellation tests for fused SWAR opacity scanning, 2-pixel SWAR premultiplication,
//! and 4-pixel `1:1` RGB-to-RGBA expansion in `mips.rs`.

use std::sync::atomic::{AtomicUsize, Ordering};

use crate::{ColorGamut, MAX_SIDE};

use super::{
    ALPHA_PAIR_OPAQUE, build_mip0_owned_alive, downsample_rgb_to_rgba_with_max_source_alive,
    find_non_opaque_chunk, is_opaque_swar, mip_chain_from_owned_alive, mip_chain_with_options_alive,
    premul_rgba_in_place, rgba_chunk_bytes, srgb_decode_u16, srgb_encode_u16,
};

fn next_byte(state: &mut u64) -> u8 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    (x >> 24) as u8
}

/// Verbatim scalar reference for `origin/dev`'s `build_mip0_owned_alive` pixel loop.
fn ref_premul_rgba(src: &[u8]) -> (Vec<u8>, bool) {
    let mut out = src.to_vec();
    let mut has_alpha = false;
    for p in out.as_chunks_mut::<4>().0 {
        let a = p[3];
        if a == 255 {
            continue;
        }
        has_alpha = true;
        if a == 0 {
            *p = [0; 4];
            continue;
        }
        let a32 = u32::from(a);
        for c in 0..3 {
            let lin = ((u32::from(srgb_decode_u16(p[c])) * a32 + 127) / 255) as u16;
            p[c] = srgb_encode_u16(lin, a);
        }
    }
    (out, has_alpha)
}

fn ref_rgb_to_rgba(src: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity((src.len() / 3) * 4);
    for p in src.as_chunks::<3>().0 {
        out.extend_from_slice(&[p[0], p[1], p[2], 255]);
    }
    out
}

#[test]
fn alpha_pair_opaque_mask_and_swar_lane_coverage() {
    let opaque_pair = [0x01u8, 0x23, 0x45, 0xff, 0x67, 0x89, 0xab, 0xff];
    assert_eq!(u64::from_le_bytes(opaque_pair) & ALPHA_PAIR_OPAQUE, ALPHA_PAIR_OPAQUE);
    let zero_pair = [0xfeu8, 0xdc, 0xba, 0x00, 0x98, 0x76, 0x54, 0x00];
    assert_eq!(u64::from_le_bytes(zero_pair) & ALPHA_PAIR_OPAQUE, 0);

    for slot in [3usize, 7] {
        for a in 0u8..=254 {
            let mut pair = opaque_pair;
            pair[slot] = a;
            assert_ne!(
                u64::from_le_bytes(pair) & ALPHA_PAIR_OPAQUE,
                ALPHA_PAIR_OPAQUE,
                "slot {slot} alpha {a} must not match ALPHA_PAIR_OPAQUE",
            );
        }
    }

    assert!(is_opaque_swar(&[]));
    for n_px in 1usize..=9 {
        let mut buf = Vec::with_capacity(n_px * 4);
        for i in 0..n_px {
            let base = (i * 19) as u8;
            buf.extend_from_slice(&[base, base.wrapping_add(7) & 0xfe, 0xfe, 255]);
        }
        assert!(is_opaque_swar(&buf), "all-opaque {n_px}px slice flagged non-opaque");

        for px in 0..n_px {
            for a in [0u8, 1, 127, 128, 254] {
                let mut mutated = buf.clone();
                mutated[px * 4 + 3] = a;
                assert!(
                    !is_opaque_swar(&mutated),
                    "{n_px}px slice missed alpha={a} at pixel {px}",
                );
            }
        }
    }

    // Distinct non-alpha bytes across 0x00..=0xfe in all 12 RGB lanes never trigger false positives.
    for v in 0u8..=254 {
        let block = [
            v,
            v.wrapping_add(1) % 255,
            v.wrapping_add(2) % 255,
            255,
            v.wrapping_add(3) % 255,
            v.wrapping_add(4) % 255,
            v.wrapping_add(5) % 255,
            255,
            v.wrapping_add(6) % 255,
            v.wrapping_add(7) % 255,
            v.wrapping_add(8) % 255,
            255,
            v.wrapping_add(9) % 255,
            v.wrapping_add(10) % 255,
            v.wrapping_add(11) % 255,
            255,
        ];
        assert!(is_opaque_swar(&block), "false non-opaque hit for RGB seed {v}");
    }
}

#[test]
fn premul_swar_matches_scalar_all_alphas_and_pair_combinations() {
    let alphas = [0u8, 1, 2, 64, 127, 128, 192, 254, 255];
    let mut pairs_buf = Vec::new();
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    for a0 in alphas {
        for a1 in alphas {
            let r0 = if a0 == 0 { 100 } else { next_byte(&mut seed) };
            let g0 = if a0 == 0 { 150 } else { next_byte(&mut seed) };
            let b0 = if a0 == 0 { 200 } else { next_byte(&mut seed) };
            let r1 = if a1 == 0 { 210 } else { next_byte(&mut seed) };
            let g1 = if a1 == 0 { 120 } else { next_byte(&mut seed) };
            let b1 = if a1 == 0 { 45 } else { next_byte(&mut seed) };
            pairs_buf.extend_from_slice(&[r0, g0, b0, a0, r1, g1, b1, a1]);
        }
    }
    let (expected, exp_alpha) = ref_premul_rgba(&pairs_buf);
    let w = (pairs_buf.len() / 4) as u32;
    let (mip, got_alpha) = build_mip0_owned_alive(w, 1, pairs_buf, &|| true)
        .expect("alive")
        .expect("valid dimensions");
    assert_eq!(got_alpha, exp_alpha);
    assert_eq!(mip.pixels.as_ref(), expected.as_slice());

    // Sweep every alpha 0..=255 in both pair lanes and in a trailing 1-pixel tail.
    let samples = [[0u8, 0, 0], [100, 150, 200], [255, 1, 128], [255, 255, 255]];
    for rgb in samples {
        for a in 0u8..=255 {
            for count in [1u32, 2, 3, 5] {
                let mut src = Vec::with_capacity(count as usize * 4);
                for idx in 0..count {
                    let px_a = if idx % 2 == 0 { a } else { 255u8.wrapping_sub(a) };
                    src.extend_from_slice(&[rgb[0], rgb[1], rgb[2], px_a]);
                }
                let (ref_px, ref_a) = ref_premul_rgba(&src);
                let (got_mip, got_a) = build_mip0_owned_alive(count, 1, src.clone(), &|| true)
                    .expect("alive")
                    .expect("valid");
                assert_eq!(got_a, ref_a, "rgb={rgb:?} a={a} count={count}");
                assert_eq!(got_mip.pixels.as_ref(), ref_px.as_slice(), "rgb={rgb:?} a={a} count={count}");

                let mut in_place = src;
                let got_ip = premul_rgba_in_place(&mut in_place, 4, &|| true).expect("alive");
                assert_eq!(got_ip, ref_a);
                assert_eq!(in_place, ref_px);
            }
        }
    }
}

#[test]
fn mip_chain_and_rgb_expansion_reject_invalid_dimensions() {
    for with_mips in [false, true] {
        for (w, h, len) in [(0u32, 0u32, 0usize), (0, 4, 0), (4, 0, 0), (2, 2, 12), (2, 2, 20)] {
            let res = mip_chain_from_owned_alive(w, h, vec![0u8; len], None, ColorGamut::Srgb, with_mips, &|| true);
            assert!(matches!(res, Some(Err(_))), "expected Err for {w}x{h} len={len}");
        }
    }
    assert!(matches!(build_mip0_owned_alive(0, 0, Vec::new(), &|| true), Some(Err(_))));
    for (w, h, len) in [(0u32, 0u32, 0usize), (0, 1, 0), (1, 0, 0), (3, 1, 6), (3, 1, 12)] {
        let rgb = vec![0u8; len];
        let res = downsample_rgb_to_rgba_with_max_source_alive(w, h, &rgb, w, h, MAX_SIDE, &|| true);
        assert!(matches!(res, Some(Err(_))), "expected RGB Err for {w}x{h} len={len}");
    }
}

#[test]
fn mip_chain_from_owned_parity_across_shapes_and_alpha_patterns() {
    let shapes = [(1u32, 1u32), (3, 1), (5, 1), (4, 4), (7, 5), (17, 13), (8, 130)];
    let mut seed = 0xd1b5_4a32_d192_ed03u64;

    for (w, h) in shapes {
        let n_px = w as usize * h as usize;
        let opaque: Vec<u8> = (0..n_px)
            .flat_map(|i| [(i & 254) as u8, ((i * 7) & 254) as u8, 0xfe, 255])
            .collect();
        let transparent_dirty: Vec<u8> = (0..n_px).flat_map(|_| [100u8, 150, 200, 0]).collect();

        let mut split_alpha = opaque.clone();
        let split_row = if h > 64 { 64usize } else { (h as usize) / 2 };
        let split_px = split_row * w as usize;
        for i in split_px..n_px {
            split_alpha[i * 4 + 3] = ((i % 254) + 1) as u8;
        }

        let mut last_px_alpha = opaque.clone();
        last_px_alpha[n_px * 4 - 1] = 254;

        let mut all_alphas = Vec::with_capacity(n_px * 4);
        for i in 0..n_px {
            let a = if i < 256 {
                i as u8
            } else {
                match next_byte(&mut seed) % 4 {
                    0 => 0,
                    1 => 255,
                    _ => next_byte(&mut seed),
                }
            };
            all_alphas.extend_from_slice(&[next_byte(&mut seed), next_byte(&mut seed), next_byte(&mut seed), a]);
        }

        let patterns = [opaque, transparent_dirty, split_alpha, last_px_alpha, all_alphas];
        for (pat_idx, src) in patterns.iter().enumerate() {
            let (ref_mip0, ref_has_alpha) = ref_premul_rgba(src);
            for with_mips in [false, true] {
                let borrowed = mip_chain_with_options_alive(w, h, src, None, ColorGamut::Srgb, with_mips, &|| true)
                    .expect("alive")
                    .expect("valid");
                let owned = mip_chain_from_owned_alive(w, h, src.clone(), None, ColorGamut::Srgb, with_mips, &|| true)
                    .expect("alive")
                    .expect("valid");

                assert_eq!(owned.opaque, !ref_has_alpha, "{w}x{h} pat={pat_idx} mips={with_mips}");
                assert_eq!(owned.opaque, borrowed.opaque, "{w}x{h} pat={pat_idx} mips={with_mips}");
                assert_eq!(owned.mips.is_single_level(), !with_mips);
                assert_eq!(owned.mips.len(), borrowed.mips.len());
                assert_eq!(owned.mips[0].pixels.as_ref(), ref_mip0.as_slice());
                for lv in 0..borrowed.mips.len() {
                    assert_eq!((owned.mips[lv].width, owned.mips[lv].height), (borrowed.mips[lv].width, borrowed.mips[lv].height));
                    assert_eq!(owned.mips[lv].pixels.as_ref(), borrowed.mips[lv].pixels.as_ref(), "{w}x{h} pat={pat_idx} lv={lv}");
                }
            }
        }
    }

    // Verify exact chunk-offset detection for find_non_opaque_chunk.
    let stride = rgba_chunk_bytes(8);
    let mut img = vec![255u8; 8 * 130 * 4];
    assert_eq!(find_non_opaque_chunk(&img, stride, &|| true), Some(None));
    img[2 * stride + 3] = 200;
    assert_eq!(find_non_opaque_chunk(&img, stride, &|| true), Some(Some(2 * stride)));
    img[stride + 7] = 0;
    assert_eq!(find_non_opaque_chunk(&img, stride, &|| true), Some(Some(stride)));
}

#[test]
fn mip_chain_from_owned_alive_cancellation_stops_early() {
    let (w, h) = (8u32, 192u32);
    let opaque = vec![255u8; w as usize * h as usize * 4];

    // Opaque with_mips=true: 1 entry poll + 3 scan-chunk polls = 4 total (no second pass).
    for limit in 0usize..=3 {
        let polls = AtomicUsize::new(0);
        let res = mip_chain_from_owned_alive(w, h, opaque.clone(), None, ColorGamut::Srgb, true, &|| {
            polls.fetch_add(1, Ordering::Relaxed) < limit
        });
        assert!(res.is_none(), "opaque limit={limit} must cancel");
        assert_eq!(polls.load(Ordering::Relaxed), limit + 1);
    }
    let polls = AtomicUsize::new(0);
    let ok = mip_chain_from_owned_alive(w, h, opaque.clone(), None, ColorGamut::Srgb, true, &|| {
        polls.fetch_add(1, Ordering::Relaxed) < 4
    })
    .expect("4 polls suffice for opaque 8x192")
    .expect("valid");
    assert!(ok.opaque);
    assert_eq!(polls.load(Ordering::Relaxed), 4);

    // Translucent (alpha only in chunk 2): 1 entry + 3 scan + 3 mip1 (nh=96, 32-row strips) + 1 premul = 8.
    let mut tail_alpha = opaque;
    tail_alpha[2 * rgba_chunk_bytes(w) + 3] = 128;
    for limit in 0usize..=7 {
        let polls = AtomicUsize::new(0);
        let res = mip_chain_from_owned_alive(w, h, tail_alpha.clone(), None, ColorGamut::Srgb, true, &|| {
            polls.fetch_add(1, Ordering::Relaxed) < limit
        });
        assert!(res.is_none(), "translucent limit={limit} must cancel");
        assert_eq!(polls.load(Ordering::Relaxed), limit + 1);
    }
    let polls_tr = AtomicUsize::new(0);
    let ok_tr = mip_chain_from_owned_alive(w, h, tail_alpha.clone(), None, ColorGamut::Srgb, true, &|| {
        polls_tr.fetch_add(1, Ordering::Relaxed) < 8
    })
    .expect("8 polls suffice for translucent 8x192")
    .expect("valid");
    assert!(!ok_tr.opaque);
    assert_eq!(polls_tr.load(Ordering::Relaxed), 8);

    // with_mips=false: single premul pass = 1 entry + 3 chunks = 4 total polls.
    for limit in 0usize..=3 {
        let polls = AtomicUsize::new(0);
        let res = mip_chain_from_owned_alive(w, h, tail_alpha.clone(), None, ColorGamut::Srgb, false, &|| {
            polls.fetch_add(1, Ordering::Relaxed) < limit
        });
        assert!(res.is_none(), "no-mips limit={limit} must cancel");
        assert_eq!(polls.load(Ordering::Relaxed), limit + 1);
    }
    let polls_single = AtomicUsize::new(0);
    let ok_single = mip_chain_from_owned_alive(w, h, tail_alpha, None, ColorGamut::Srgb, false, &|| {
        polls_single.fetch_add(1, Ordering::Relaxed) < 4
    })
    .expect("4 polls suffice for no-mips 8x192")
    .expect("valid");
    assert!(!ok_single.opaque);
    assert_eq!(polls_single.load(Ordering::Relaxed), 4);
}

#[test]
fn downsample_rgb_to_rgba_identity_matches_scalar_and_cancels() {
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    for n in 1u32..=20 {
        let rgb: Vec<u8> = (0..n as usize * 3).map(|_| next_byte(&mut seed)).collect();
        let expected = ref_rgb_to_rgba(&rgb);
        for (w, h) in [(n, 1u32), (1u32, n)] {
            let (gw, gh, got) =
                downsample_rgb_to_rgba_with_max_source_alive(w, h, &rgb, w, h, MAX_SIDE, &|| true)
                    .expect("alive")
                    .expect("valid");
            assert_eq!((gw, gh), (w, h));
            assert_eq!(got, expected, "mismatch for {w}x{h}");
        }
    }

    for (w, h) in [(5u32, 130u32), (17, 65)] {
        let rgb: Vec<u8> = (0..w as usize * h as usize * 3).map(|_| next_byte(&mut seed)).collect();
        let (gw, gh, got) =
            downsample_rgb_to_rgba_with_max_source_alive(w, h, &rgb, w, h, MAX_SIDE, &|| true)
                .expect("alive")
                .expect("valid");
        assert_eq!((gw, gh), (w, h));
        assert_eq!(got, ref_rgb_to_rgba(&rgb), "mismatch for {w}x{h}");
    }

    // 5x192 spans 3 64-row chunks: 1 entry poll + 2 chunk-boundary polls = 3 total.
    let rgb: Vec<u8> = (0..5 * 192 * 3).map(|i| (i % 251) as u8).collect();
    for limit in 0usize..=2 {
        let polls = AtomicUsize::new(0);
        let res = downsample_rgb_to_rgba_with_max_source_alive(5, 192, &rgb, 5, 192, MAX_SIDE, &|| {
            polls.fetch_add(1, Ordering::Relaxed) < limit
        });
        assert!(res.is_none(), "RGB 1:1 limit={limit} must cancel");
        assert_eq!(polls.load(Ordering::Relaxed), limit + 1);
    }
    let polls = AtomicUsize::new(0);
    let (_, _, got) = downsample_rgb_to_rgba_with_max_source_alive(5, 192, &rgb, 5, 192, MAX_SIDE, &|| {
        polls.fetch_add(1, Ordering::Relaxed) < 3
    })
    .expect("3 polls suffice for 5x192")
    .expect("valid");
    assert_eq!(polls.load(Ordering::Relaxed), 3);
    assert_eq!(got, ref_rgb_to_rgba(&rgb));
}
