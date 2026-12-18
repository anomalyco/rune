use super::lanes::{self, scalar};
use super::{Src, lerp_rgba, lerp_row_const_cov, opaque, q, steps, write_opaque_row};
use crate::raster::{LCD_MEAN_ENTRIES, lcd_mean_exact};

fn pattern_bytes(len: usize, seed: u32) -> Vec<u8> {
    let mut x = seed | 1;
    let mut out = Vec::with_capacity(len);
    for _ in 0..len {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        out.push((x >> 24) as u8);
    }
    out
}

fn channel_lut(e: f32) -> [f32; 256] {
    std::array::from_fn(|c| if e == 1.0 { c as f32 / 255.0 } else { (c as f32 / 255.0).powf(e) })
}

fn lcd_mean_lut(e: f32) -> [f32; LCD_MEAN_ENTRIES] {
    std::array::from_fn(|sum| lcd_mean_exact(sum, e))
}

#[test]
fn integer_div255_and_inv255_match_float_blend_across_gamut_and_edge_alphas() {
    let edge_alphas: &[u8] = &[0, 1, 2, 3, 63, 64, 127, 128, 129, 191, 192, 253, 254, 255];
    let edge_srcs: &[u8] = &[0, 1, 2, 64, 127, 128, 253, 254, 255];
    let inv255 = 1.0f32 / 255.0f32;
    for a in 0u16..=255 {
        let keep_div = 1.0f32 - a as f32 / 255.0;
        let keep_mul = 1.0f32 - a as f32 * inv255;
        let inv_a = 255 - a;
        for d in 0u16..=255 {
            let prod = d * inv_a;
            let t = prod + 128;
            let r_u16 = ((t + (t >> 8)) >> 8) as u8;
            let ref_zero = q(d as f32 * keep_div);
            assert_eq!(r_u16, ref_zero, "u16 div255 mismatch at a={a}, d={d}");
            assert_eq!(q(d as f32 * keep_mul), ref_zero, "inv255 mul mismatch at a={a}, d={d}");
            if edge_alphas.contains(&(a as u8)) {
                for &s in edge_srcs {
                    let expected = q(s as f32 + d as f32 * keep_div);
                    assert_eq!(s.saturating_add(r_u16), expected, "sat add mismatch at s={s}, d={d}, a={a}");
                    assert_eq!(q(s as f32 + d as f32 * keep_mul), expected, "mul mismatch at s={s}, d={d}, a={a}");
                }
            }
        }
    }
}

#[test]
fn over_row_matches_scalar_oracle_across_alphas_widths_and_alignments() {
    let alphas: &[u8] = &[0, 1, 127, 128, 254, 255];
    let widths: &[usize] = &[0, 1, 2, 3, 4, 5, 7, 8, 9, 15, 16, 17, 31, 32, 33, 64];
    for &alpha in alphas {
        let a = alpha as f32 / 255.0;
        for &(r, g, b) in &[
            (0.0, 0.0, 0.0),
            (a, a * 0.5, a * 0.25),
            (1.0 / 255.0, 127.0 / 255.0, 254.0 / 255.0),
            (1.0, 1.0, 1.0),
        ] {
            let src = Src::new([r, g, b, a]);
            for &w in widths {
                for align in 0..4 {
                    let mut raw_ref = pattern_bytes(align + w * 4 + 3, 0x101 + w as u32 + u32::from(alpha));
                    let mut raw_got = raw_ref.clone();
                    let range = align..align + w * 4;
                    scalar::over_row(&mut raw_ref[range.clone()], &src);
                    lanes::over_row(&mut raw_got[range.clone()], &src);
                    assert_eq!(raw_got, raw_ref, "over_row mismatch alpha={alpha} w={w} align={align}");

                    #[cfg(target_arch = "x86_64")]
                    if w % 4 == 0 {
                        let mut raw_sse = pattern_bytes(align + w * 4 + 3, 0x101 + w as u32 + u32::from(alpha));
                        super::x86::over_row_sse2(&mut raw_sse[range.clone()], src.bgra_u8());
                        assert_eq!(raw_sse, raw_ref, "over_row_sse2 mismatch alpha={alpha} w={w} align={align}");
                    }
                    #[cfg(target_arch = "x86_64")]
                    if w % 8 == 0 && std::arch::is_x86_feature_detected!("avx2") {
                        let mut raw_avx = pattern_bytes(align + w * 4 + 3, 0x101 + w as u32 + u32::from(alpha));
                        // SAFETY: AVX2 is verified above.
                        #[allow(unsafe_code)]
                        unsafe { super::x86::over_row_avx2(&mut raw_avx[range.clone()], src.bgra_u8()); }
                        assert_eq!(raw_avx, raw_ref, "over_row_avx2 mismatch alpha={alpha} w={w} align={align}");
                    }
                    #[cfg(all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"))]
                    if w % 4 == 0 {
                        let mut raw_neon = pattern_bytes(align + w * 4 + 3, 0x101 + w as u32 + u32::from(alpha));
                        super::neon::over_row_neon(&mut raw_neon[range.clone()], src.bgra_u8());
                        assert_eq!(raw_neon, raw_ref, "over_row_neon mismatch alpha={alpha} w={w} align={align}");
                    }
                }
            }
        }
    }
}

#[test]
fn over_bgra8_row_and_by_match_scalar_oracle_including_sparse_and_opaque() {
    let widths: &[usize] = &[0, 1, 2, 3, 4, 5, 7, 8, 9, 15, 16, 17, 33];
    let edge_alphas: &[u8] = &[0, 1, 127, 128, 254, 255];
    let opacities: &[f32] = &[0.0, 1.0 / 255.0, 127.0 / 255.0, 128.0 / 255.0, 254.0 / 255.0, 1.0];
    for &w in widths {
        let mut src = pattern_bytes(w * 4, 0x202 + w as u32);
        // Inject sparse all-zero blocks, all-opaque blocks, and edge alpha values.
        for px in 0..w {
            let off = px * 4;
            if px < 8 && w >= 24 {
                src[off..off + 4].fill(0);
            } else if (8..16).contains(&px) && w >= 24 {
                src[off + 3] = 255;
            } else {
                src[off + 3] = edge_alphas[px % edge_alphas.len()];
                if src[off + 3] == 0 && px % 2 == 0 {
                    src[off..off + 4].fill(0);
                }
            }
        }
        for align in 0..4 {
            let range = align..align + w * 4;
            let mut dst_ref = pattern_bytes(align + w * 4 + 3, 0x303 + w as u32);
            let mut dst_got = dst_ref.clone();
            let mut src_padded = vec![0xaa; align];
            src_padded.extend_from_slice(&src);
            src_padded.extend_from_slice(&[0xbb; 3]);

            scalar::over_bgra8_row(&mut dst_ref[range.clone()], &src_padded[range.clone()]);
            lanes::over_bgra8_row(&mut dst_got[range.clone()], &src_padded[range.clone()]);
            assert_eq!(dst_got, dst_ref, "over_bgra8_row mismatch w={w} align={align}");

            #[cfg(target_arch = "x86_64")]
            if w % 4 == 0 {
                let mut dst_sse = pattern_bytes(align + w * 4 + 3, 0x303 + w as u32);
                super::x86::over_bgra8_row_sse2(&mut dst_sse[range.clone()], &src_padded[range.clone()]);
                assert_eq!(dst_sse, dst_ref, "over_bgra8_row_sse2 mismatch w={w} align={align}");
            }
            #[cfg(target_arch = "x86_64")]
            if w % 8 == 0 && std::arch::is_x86_feature_detected!("avx2") {
                let mut dst_avx = pattern_bytes(align + w * 4 + 3, 0x303 + w as u32);
                // SAFETY: AVX2 is verified above.
                #[allow(unsafe_code)]
                unsafe { super::x86::over_bgra8_row_avx2(&mut dst_avx[range.clone()], &src_padded[range.clone()]); }
                assert_eq!(dst_avx, dst_ref, "over_bgra8_row_avx2 mismatch w={w} align={align}");
            }

            #[cfg(all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"))]
            if w % 4 == 0 {
                let mut dst_neon = pattern_bytes(align + w * 4 + 3, 0x303 + w as u32);
                super::neon::over_bgra8_row_neon(&mut dst_neon[range.clone()], &src_padded[range.clone()]);
                assert_eq!(dst_neon, dst_ref, "over_bgra8_row_neon mismatch w={w} align={align}");
            }

            for &op in opacities {
                let mut by_ref = pattern_bytes(align + w * 4 + 3, 0x404 + w as u32);
                let mut by_got = by_ref.clone();
                scalar::over_bgra8_row_by(&mut by_ref[range.clone()], &src_padded[range.clone()], op);
                lanes::over_bgra8_row_by(&mut by_got[range.clone()], &src_padded[range.clone()], op);
                assert_eq!(by_got, by_ref, "over_bgra8_row_by mismatch w={w} align={align} op={op}");

                #[cfg(target_arch = "x86_64")]
                if w % 4 == 0 {
                    let mut by_sse = pattern_bytes(align + w * 4 + 3, 0x404 + w as u32);
                    super::x86::over_bgra8_row_by_sse2(&mut by_sse[range.clone()], &src_padded[range.clone()], op);
                    assert_eq!(by_sse, by_ref, "over_bgra8_row_by_sse2 mismatch w={w} align={align} op={op}");
                }
                #[cfg(target_arch = "x86_64")]
                if w % 8 == 0 && std::arch::is_x86_feature_detected!("avx2") {
                    let mut by_avx = pattern_bytes(align + w * 4 + 3, 0x404 + w as u32);
                    // SAFETY: AVX2 is verified above.
                    #[allow(unsafe_code)]
                    unsafe { super::x86::over_bgra8_row_by_avx2(&mut by_avx[range.clone()], &src_padded[range.clone()], op); }
                    assert_eq!(by_avx, by_ref, "over_bgra8_row_by_avx2 mismatch w={w} align={align} op={op}");
                }
                #[cfg(all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"))]
                if w % 4 == 0 {
                    let mut by_neon = pattern_bytes(align + w * 4 + 3, 0x404 + w as u32);
                    super::neon::over_bgra8_row_by_neon(&mut by_neon[range.clone()], &src_padded[range.clone()], op);
                    assert_eq!(by_neon, by_ref, "over_bgra8_row_by_neon mismatch w={w} align={align} op={op}");
                }
            }
        }
    }
}

#[test]
fn composite_row_by_matches_scalar_oracle_across_gamut_and_widths() {
    let widths: &[usize] = &[0, 1, 2, 3, 4, 5, 7, 8, 9, 15, 16, 17, 33];
    let opacities: &[f32] = &[0.0, 1.0 / 255.0, 127.0 / 255.0, 0.5, 128.0 / 255.0, 254.0 / 255.0, 1.0];
    let samples: &[[f32; 4]] = &[
        [0.0, 0.0, 0.0, 0.0],
        [0.5 / 255.0, 1.5 / 255.0, 2.5 / 255.0, 1.0 / 255.0],
        [127.0 / 255.0, 127.5 / 255.0, 128.0 / 255.0, 127.0 / 255.0],
        [128.0 / 255.0, 254.0 / 255.0, 255.0 / 255.0, 128.0 / 255.0],
        [1.0, 0.5, 0.25, 1.0],
        [-0.25, 1.25, 0.75, 254.0 / 255.0],
    ];
    for &w in widths {
        let mut src = Vec::with_capacity(w);
        for px in 0..w {
            if px < 8 && w >= 16 {
                src.push([0.0; 4]);
            } else {
                src.push(samples[px % samples.len()]);
            }
        }
        for &op in opacities {
            for align in 0..4 {
                let range = align..align + w * 4;
                let mut ref_buf = pattern_bytes(align + w * 4 + 3, 0x505 + w as u32);
                let mut got_buf = ref_buf.clone();
                scalar::composite_row_by(&mut ref_buf[range.clone()], &src, op);
                lanes::composite_row_by(&mut got_buf[range.clone()], &src, op);
                assert_eq!(got_buf, ref_buf, "composite_row_by mismatch w={w} align={align} op={op}");

                #[cfg(target_arch = "x86_64")]
                if w % 4 == 0 {
                    let mut sse_buf = pattern_bytes(align + w * 4 + 3, 0x505 + w as u32);
                    super::x86::composite_row_by_sse2(&mut sse_buf[range.clone()], &src, op);
                    assert_eq!(sse_buf, ref_buf, "composite_row_by_sse2 mismatch w={w} align={align} op={op}");
                }
                #[cfg(target_arch = "x86_64")]
                if w % 8 == 0 && std::arch::is_x86_feature_detected!("avx2") {
                    let mut avx_buf = pattern_bytes(align + w * 4 + 3, 0x505 + w as u32);
                    // SAFETY: AVX2 is verified above.
                    #[allow(unsafe_code)]
                    unsafe { super::x86::composite_row_by_avx2(&mut avx_buf[range.clone()], &src, op); }
                    assert_eq!(avx_buf, ref_buf, "composite_row_by_avx2 mismatch w={w} align={align} op={op}");
                }
                #[cfg(all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"))]
                if w % 4 == 0 {
                    let mut neon_buf = pattern_bytes(align + w * 4 + 3, 0x505 + w as u32);
                    super::neon::composite_row_by_neon(&mut neon_buf[range.clone()], &src, op);
                    assert_eq!(neon_buf, ref_buf, "composite_row_by_neon mismatch w={w} align={align} op={op}");
                }
            }
        }
    }
}

#[test]
fn over_mask_row_matches_scalar_oracle_across_gammas_sparse_and_widths() {
    let widths: &[usize] = &[0, 1, 2, 3, 4, 5, 7, 8, 9, 15, 16, 17, 33];
    let gammas: &[f32] = &[0.0, 0.7, 1.0, 1.4, 2.2];
    let fills: &[[f32; 4]] = &[
        [0.0, 0.0, 0.0, 0.0],
        [1.0 / 255.0, 1.0 / 255.0, 1.0 / 255.0, 1.0 / 255.0],
        [0.45, 0.75, 0.95, 127.0 / 255.0],
        [0.5, 0.25, 0.9, 128.0 / 255.0],
        [0.9, 0.8, 0.7, 254.0 / 255.0],
        [1.0, 0.6, 0.2, 1.0],
    ];
    for &e in gammas {
        let lut = channel_lut(e);
        for &fill in fills {
            for &w in widths {
                let mut mask = pattern_bytes(w, 0x606 + w as u32);
                for (idx, m) in mask.iter_mut().enumerate() {
                    if (idx < 8 && w >= 16) || idx % 3 == 0 {
                        *m = 0;
                    } else if idx % 5 == 0 {
                        *m = 255;
                    } else if idx % 7 == 0 {
                        *m = 1;
                    }
                }
                for align in 0..4 {
                    let range = align..align + w * 4;
                    let mut ref_buf = pattern_bytes(align + w * 4 + 3, 0x707 + w as u32);
                    let mut got_buf = ref_buf.clone();
                    let ref_drawn = scalar::over_mask_row(&mut ref_buf[range.clone()], &mask, fill, &lut);
                    let got_drawn = lanes::over_mask_row(&mut got_buf[range.clone()], &mask, fill, &lut);
                    assert_eq!(got_drawn, ref_drawn, "over_mask_row count mismatch e={e} w={w}");
                    assert_eq!(got_buf, ref_buf, "over_mask_row pixels mismatch e={e} w={w} align={align}");

                    #[cfg(target_arch = "x86_64")]
                    if w % 4 == 0 {
                        let mut sse_buf = pattern_bytes(align + w * 4 + 3, 0x707 + w as u32);
                        let sse_drawn = super::x86::over_mask_row_sse2(&mut sse_buf[range.clone()], &mask, fill, &lut);
                        assert_eq!(sse_drawn, ref_drawn);
                        assert_eq!(sse_buf, ref_buf, "over_mask_row_sse2 mismatch e={e} w={w}");
                    }
                    #[cfg(target_arch = "x86_64")]
                    if w % 8 == 0 && std::arch::is_x86_feature_detected!("avx2") {
                        let mut avx_buf = pattern_bytes(align + w * 4 + 3, 0x707 + w as u32);
                        // SAFETY: AVX2 is verified above.
                        #[allow(unsafe_code)]
                        let avx_drawn = unsafe { super::x86::over_mask_row_avx2(&mut avx_buf[range.clone()], &mask, fill, &lut) };
                        assert_eq!(avx_drawn, ref_drawn);
                        assert_eq!(avx_buf, ref_buf, "over_mask_row_avx2 mismatch e={e} w={w}");
                    }
                    #[cfg(all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"))]
                    if w % 4 == 0 {
                        let mut neon_buf = pattern_bytes(align + w * 4 + 3, 0x707 + w as u32);
                        let neon_drawn = super::neon::over_mask_row_neon(&mut neon_buf[range.clone()], &mask, fill, &lut);
                        assert_eq!(neon_drawn, ref_drawn);
                        assert_eq!(neon_buf, ref_buf, "over_mask_row_neon mismatch e={e} w={w}");
                    }
                }
            }
        }
    }
}

#[test]
fn over_lcd_row_matches_scalar_oracle_across_epsilon_gammas_and_widths() {
    let widths: &[usize] = &[0, 1, 2, 3, 4, 5, 7, 8, 9, 15, 16, 17, 33];
    // Include high exponent (8.0) so small non-zero triplets fall below `LCD_MEAN_EPSILON`.
    let gammas: &[f32] = &[0.5, 1.0, 1.4, 2.2, 8.0];
    let fills: &[[f32; 4]] = &[
        [0.0, 0.0, 0.0, 0.0],
        [1.0 / 255.0, 0.5, 1.0, 1.0 / 255.0],
        [0.8, 0.5, 0.2, 127.0 / 255.0],
        [0.2, 0.7, 0.9, 128.0 / 255.0],
        [0.95, 0.9, 0.85, 254.0 / 255.0],
        [1.0, 1.0, 1.0, 1.0],
    ];
    for &e in gammas {
        let ch = channel_lut(e);
        let mean = lcd_mean_lut(e);
        for &fill in fills {
            for &w in widths {
                let mut mask = pattern_bytes(w * 3, 0x808 + w as u32);
                for px in 0..w {
                    let off = px * 3;
                    if (px < 8 && w >= 16) || px % 4 == 0 {
                        mask[off..off + 3].fill(0);
                    } else if px % 5 == 0 {
                        // Tiny non-zero triplet that trips `mean < LCD_MEAN_EPSILON` at e=8.0.
                        mask[off] = 1;
                        mask[off + 1] = 0;
                        mask[off + 2] = 0;
                    } else if px % 7 == 0 {
                        mask[off..off + 3].fill(255);
                    }
                }
                for align in 0..4 {
                    let range = align..align + w * 4;
                    let mut ref_buf = pattern_bytes(align + w * 4 + 3, 0x909 + w as u32);
                    let mut got_buf = ref_buf.clone();
                    let ref_drawn = scalar::over_lcd_row(&mut ref_buf[range.clone()], &mask, fill, &ch, &mean);
                    let got_drawn = lanes::over_lcd_row(&mut got_buf[range.clone()], &mask, fill, &ch, &mean);
                    assert_eq!(got_drawn, ref_drawn, "over_lcd_row count mismatch e={e} w={w}");
                    assert_eq!(got_buf, ref_buf, "over_lcd_row pixels mismatch e={e} w={w} align={align}");

                    #[cfg(target_arch = "x86_64")]
                    if w % 4 == 0 {
                        let mut sse_buf = pattern_bytes(align + w * 4 + 3, 0x909 + w as u32);
                        let sse_drawn = super::x86::over_lcd_row_sse2(&mut sse_buf[range.clone()], &mask, fill, &ch, &mean);
                        assert_eq!(sse_drawn, ref_drawn);
                        assert_eq!(sse_buf, ref_buf, "over_lcd_row_sse2 mismatch e={e} w={w}");
                    }
                    #[cfg(target_arch = "x86_64")]
                    if w % 8 == 0 && std::arch::is_x86_feature_detected!("avx2") {
                        let mut avx_buf = pattern_bytes(align + w * 4 + 3, 0x909 + w as u32);
                        // SAFETY: AVX2 is verified above.
                        #[allow(unsafe_code)]
                        let avx_drawn = unsafe { super::x86::over_lcd_row_avx2(&mut avx_buf[range.clone()], &mask, fill, &ch, &mean) };
                        assert_eq!(avx_drawn, ref_drawn);
                        assert_eq!(avx_buf, ref_buf, "over_lcd_row_avx2 mismatch e={e} w={w}");
                    }
                    #[cfg(all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"))]
                    if w % 4 == 0 {
                        let mut neon_buf = pattern_bytes(align + w * 4 + 3, 0x909 + w as u32);
                        let neon_drawn = super::neon::over_lcd_row_neon(&mut neon_buf[range.clone()], &mask, fill, &ch, &mean);
                        assert_eq!(neon_drawn, ref_drawn);
                        assert_eq!(neon_buf, ref_buf, "over_lcd_row_neon mismatch e={e} w={w}");
                    }
                }
            }
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn cached_avx2_feature_check_matches_std_detection() {
    let expected = std::arch::is_x86_feature_detected!("avx2");
    for _ in 0..8 {
        assert_eq!(lanes::has_avx2(), expected);
    }
    #[cfg(not(target_os = "android"))]
    {
        let expected_f16c = expected && std::arch::is_x86_feature_detected!("f16c");
        for _ in 0..8 {
            assert_eq!(lanes::has_avx2_f16c(), expected_f16c);
        }
    }
}

#[test]
fn over_mask_layer_row_matches_scalar_oracle_across_modes_gammas_and_widths() {
    let widths: &[usize] = &[0, 1, 2, 3, 4, 5, 7, 8, 9, 15, 16, 17, 33];
    let gammas: &[f32] = &[0.0, 0.7, 1.0, 1.8];
    let fills: &[[f32; 4]] = &[
        [0.0, 0.0, 0.0, 0.0],
        [0.45, 0.75, 0.95, 127.0 / 255.0],
        [1.0, 0.6, 0.2, 1.0],
    ];
    for additive in [false, true] {
        for &e in gammas {
            let lut = channel_lut(e);
            for &fill in fills {
                for &w in widths {
                    let mut mask = pattern_bytes(w, 0xA0A + w as u32);
                    for (idx, m) in mask.iter_mut().enumerate() {
                        if (idx < 8 && w >= 16) || idx % 4 == 0 {
                            *m = 0;
                        } else if idx % 5 == 0 {
                            *m = 255;
                        } else if idx % 7 == 0 {
                            *m = 1;
                        }
                    }
                    let seed_dst = |len: usize| -> Vec<[f32; 4]> {
                        let raw = pattern_bytes(len * 4, 0xB0B + len as u32);
                        raw.as_chunks::<4>()
                            .0
                            .iter()
                            .map(|b| {
                                crate::raster::f16x4([
                                    b[0] as f32 / 255.0,
                                    b[1] as f32 / 255.0,
                                    b[2] as f32 / 255.0,
                                    b[3] as f32 / 255.0,
                                ])
                            })
                            .collect()
                    };
                    let mut ref_dst = seed_dst(w);
                    let mut got_dst = ref_dst.clone();
                    let ref_drawn = scalar::over_mask_layer_row(&mut ref_dst, &mask, fill, &lut, additive);
                    let got_drawn = lanes::over_mask_layer_row(&mut got_dst, &mask, fill, &lut, additive);
                    assert_eq!(got_drawn, ref_drawn, "layer count mismatch additive={additive} e={e} w={w}");
                    for (px, (g, r)) in got_dst.iter().zip(&ref_dst).enumerate() {
                        assert_eq!(
                            g.map(f32::to_bits),
                            r.map(f32::to_bits),
                            "layer pixel {px} mismatch additive={additive} e={e} w={w}",
                        );
                    }
                    #[cfg(all(target_arch = "x86_64", not(target_os = "android")))]
                    if lanes::has_avx2_f16c() {
                        let mut avx_dst = seed_dst(w);
                        // SAFETY: AVX2 + F16C verified by `lanes::has_avx2_f16c()`.
                        #[allow(unsafe_code)]
                        let avx_drawn = unsafe {
                            super::x86::over_mask_layer_row_avx2_f16c(&mut avx_dst, &mask, fill, &lut, additive)
                        };
                        assert_eq!(avx_drawn, ref_drawn);
                        for (px, (g, r)) in avx_dst.iter().zip(&ref_dst).enumerate() {
                            assert_eq!(
                                g.map(f32::to_bits),
                                r.map(f32::to_bits),
                                "layer avx2_f16c pixel {px} mismatch additive={additive} e={e} w={w}",
                            );
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn opaque_matches_lerp_rgba_exhaustively_when_steps_cov_is_255() {
    use crate::raster::unit_opacity;

    // Exhaustive over all 256 source and 256 destination byte levels at cov == 1.0, including
    // transparent col[3] < 1.0 (gated on steps(cov) == 255.0, never col[3] == 1.0).
    assert_eq!(steps(1.0), 255.0);
    for s in 0u8..=255 {
        let cf = s as f32 / 255.0;
        let col = [
            cf,
            (255 - s) as f32 / 255.0,
            s.wrapping_mul(37) as f32 / 255.0,
            s.wrapping_mul(13) as f32 / 255.0,
        ];
        let want = opaque(col);
        for d in 0u8..=255 {
            let mut got = [d, d.wrapping_add(73), d.wrapping_add(149), d.wrapping_add(211)];
            lerp_rgba(&mut got, col, 1.0);
            assert_eq!(got, want, "cov=1.0 mismatch at s={s} d={d}");
        }
    }

    // Smallest f32 cov where steps(cov) == 255.0 plus nearby rounding/clamping values.
    let mut min_255 = 254.5f32 / 255.0;
    while steps(min_255) < 255.0 {
        min_255 = f32::from_bits(min_255.to_bits() + 1);
    }
    assert_eq!(steps(f32::from_bits(min_255.to_bits() - 1)), 254.0);
    let below_one = f32::from_bits(1.0f32.to_bits() - 1);
    let covs = [min_255, 254.6 / 255.0, 254.9 / 255.0, below_one, 1.0, 1.25, f32::INFINITY];
    let arbitrary_cols: &[[f32; 4]] = &[
        [0.0, 0.0, 0.0, 0.0],
        [0.5, 0.5, 0.5, 0.0],
        [200.51 / 255.0, 127.5 / 255.0, 1.49 / 255.0, 0.35],
        [-0.25, 1.75, 0.999, 0.5],
        [1.0, 0.25, 0.75, 1.0],
    ];
    for &cov in &covs {
        assert_eq!(steps(cov), 255.0, "expected steps({cov}) == 255.0");
        let clamped = unit_opacity(cov);
        for &col in arbitrary_cols {
            let scaled = if clamped == 1.0 { col } else { col.map(|v| v * clamped) };
            let want = opaque(scaled);
            for d in [0u8, 1, 127, 128, 254, 255] {
                let mut got = [d, 255 - d, d ^ 0x55, d ^ 0xaa];
                lerp_rgba(&mut got, col, cov);
                assert_eq!(got, want, "steps(cov)==255 mismatch at cov={cov} col={col:?} d={d}");
            }
        }
        // On exact u8/255 grid channels, opaque(col) itself matches lerp_rgba(dst, col, cov)
        // (including cov > 1.0, which lerp_rgba clamps to 1.0).
        for s in 0u8..=255 {
            let col = [s as f32 / 255.0; 4];
            let mut got = [17, 128, 241, 255];
            lerp_rgba(&mut got, col, cov);
            assert_eq!(got, opaque(col), "u8 grid mismatch at cov={cov} s={s}");
        }
    }
}

#[test]
fn lerp_row_const_cov_and_steps_zero_match_lerp_rgba() {
    // Verify steps(cov) == 0.0 aligns identically with Painter::put_lerp's cov * 255.0 <= 0.5 skip.
    let mut min_nonzero = 0.5f32 / 255.0;
    while steps(min_nonzero) == 0.0 {
        assert!(min_nonzero * 255.0 <= 0.5);
        min_nonzero = f32::from_bits(min_nonzero.to_bits() + 1);
    }
    assert!(min_nonzero * 255.0 > 0.5);

    let covs = [min_nonzero, 1.0 / 255.0, 0.13, 127.0 / 255.0, 0.5, 254.0 / 255.0, 254.5 / 255.0];
    let widths = [0usize, 1, 2, 3, 4, 5, 7, 8, 9, 17, 33];
    for &cov in &covs {
        let sc = steps(cov);
        assert!(sc > 0.0 && sc < 255.0, "cov={cov} sc={sc}");
        let keep = 1.0 - sc / 255.0;
        for &w in &widths {
            let seed = pattern_bytes(w * 4, 0xC0DE + w as u32);
            let cols: Vec<[f32; 4]> = (0..w)
                .map(|i| {
                    let t = (i * 19 + 3) as f32 / 100.0;
                    [(t * 0.7).fract(), (t * 0.3).fract(), 0.5, (i % 5) as f32 * 0.25]
                })
                .collect();
            let mut got = seed.clone();
            lerp_row_const_cov(&mut got, cov, keep, |idx| cols[idx]);
            let mut want = seed.clone();
            for (idx, p) in want.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                lerp_rgba(p, cols[idx], cov);
            }
            assert_eq!(got, want, "lerp_row_const_cov mismatch at cov={cov} w={w}");

            let mut got_opaque = seed;
            write_opaque_row(&mut got_opaque, |idx| cols[idx]);
            let mut want_opaque = vec![0u8; w * 4];
            for (idx, p) in want_opaque.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                lerp_rgba(p, cols[idx], 1.0);
            }
            assert_eq!(got_opaque, want_opaque, "write_opaque_row mismatch at w={w}");
        }
    }
}

#[test]
fn write_opaque_and_lerp_row_simd_match_scalar_across_tails_and_edge_alphas() {
    let sub = f32::from_bits(1);
    let edge_vals = [
        -0.25, -sub, -0.0, 0.0, sub, f32::MIN_POSITIVE, 0.5 / 255.0, 1.0 / 255.0,
        1.5 / 255.0, 127.5 / 255.0, 0.5, 254.0 / 255.0, 254.5 / 255.0, 1.0, 1.25,
    ];
    let covs = [0.0, sub, f32::MIN_POSITIVE, 0.5 / 255.0, 1.0 / 255.0, 127.5 / 255.0, 0.5, 254.0 / 255.0, 1.0];
    let widths: Vec<usize> = (0..=19).chain([32, 35, 64, 67]).collect();

    for &w in &widths {
        let cols: Vec<[f32; 4]> = (0..w)
            .map(|i| {
                [
                    edge_vals[(i * 3) % edge_vals.len()],
                    edge_vals[(i * 5 + 1) % edge_vals.len()],
                    edge_vals[(i * 7 + 2) % edge_vals.len()],
                    edge_vals[(i * 11 + 3) % edge_vals.len()],
                ]
            })
            .collect();
        for align in 0..4 {
            let range = align..align + w * 4;
            let seed = pattern_bytes(align + w * 4 + 3, 0x51D0 + w as u32 + align as u32);
            let mut want_op = seed.clone();
            scalar::write_opaque_row(&mut want_op[range.clone()], |idx| cols[idx]);
            for (idx, p) in want_op[range.clone()].as_chunks::<4>().0.iter().enumerate() {
                assert_eq!(*p, opaque(cols[idx]));
            }
            let mut got_op = seed.clone();
            let mut seen = Vec::with_capacity(w);
            write_opaque_row(&mut got_op[range.clone()], |idx| {
                seen.push(idx);
                cols[idx]
            });
            assert_eq!(seen, (0..w).collect::<Vec<_>>());
            assert_eq!(got_op, want_op, "write_opaque_row w={w} align={align}");

            #[cfg(target_arch = "x86_64")]
            if w % 4 == 0 {
                let mut sse = seed.clone();
                super::x86::write_opaque_row_sse2(&mut sse[range.clone()], &cols);
                assert_eq!(sse, want_op, "write_opaque_row_sse2 w={w} align={align}");
                if std::arch::is_x86_feature_detected!("avx2") {
                    let mut avx = seed.clone();
                    // SAFETY: AVX2 is verified above.
                    #[allow(unsafe_code)]
                    unsafe { super::x86::write_opaque_row_avx2(&mut avx[range.clone()], &cols); }
                    assert_eq!(avx, want_op, "write_opaque_row_avx2 w={w} align={align}");
                }
            }
            #[cfg(all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"))]
            if w % 4 == 0 {
                let mut neon = seed.clone();
                super::neon::write_opaque_row_neon(&mut neon[range.clone()], &cols);
                assert_eq!(neon, want_op, "write_opaque_row_neon w={w} align={align}");
            }

            for &cov in &covs {
                let keep = 1.0 - steps(cov) / 255.0;
                let mut want = seed.clone();
                scalar::lerp_row_const_cov(&mut want[range.clone()], cov, keep, |idx| cols[idx]);
                for (idx, p) in want[range.clone()].as_chunks::<4>().0.iter().enumerate() {
                    let mut px = [0u8; 4];
                    px.copy_from_slice(&seed[align + idx * 4..align + idx * 4 + 4]);
                    lerp_rgba(&mut px, cols[idx], cov);
                    assert_eq!(*p, px);
                }
                let mut got = seed.clone();
                lerp_row_const_cov(&mut got[range.clone()], cov, keep, |idx| cols[idx]);
                assert_eq!(got, want, "lerp_row_const_cov w={w} align={align} cov={cov:?}");

                #[cfg(target_arch = "x86_64")]
                if w % 4 == 0 {
                    let mut sse = seed.clone();
                    super::x86::lerp_row_const_cov_sse2(&mut sse[range.clone()], &cols, cov, keep);
                    assert_eq!(sse, want, "lerp_row_const_cov_sse2 w={w} align={align} cov={cov:?}");
                    if std::arch::is_x86_feature_detected!("avx2") {
                        let mut avx = seed.clone();
                        // SAFETY: AVX2 is verified above.
                        #[allow(unsafe_code)]
                        unsafe { super::x86::lerp_row_const_cov_avx2(&mut avx[range.clone()], &cols, cov, keep); }
                        assert_eq!(avx, want, "lerp_row_const_cov_avx2 w={w} align={align} cov={cov:?}");
                    }
                }
                #[cfg(all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"))]
                if w % 4 == 0 {
                    let mut neon = seed.clone();
                    super::neon::lerp_row_const_cov_neon(&mut neon[range.clone()], &cols, cov, keep);
                    assert_eq!(neon, want, "lerp_row_const_cov_neon w={w} align={align} cov={cov:?}");
                }
            }
        }
    }
}

#[test]
fn nan_and_inf_inputs_preserve_destination_and_match_across_simd_and_scalar_tails() {
    use super::{composite_row_mode, over_rgba};
    use crate::raster::{F16_MAX, f16, f16x4, sanitize_layer_rgba, unit_opacity};

    let payload_nan = f32::from_bits(0x7fc0_00ff);
    let neg_nan = f32::from_bits(0xffc0_00ab);
    for nan in [f32::NAN, payload_nan, neg_nan] {
        assert_eq!(q(nan), 0);
        assert_eq!(steps(nan).to_bits(), 0.0f32.to_bits());
    }
    assert_eq!(q(f32::NEG_INFINITY), 0);
    assert_eq!(q(-0.0), 0);
    assert_eq!(q(-10.0), 0);
    assert_eq!(q(f32::INFINITY), 255);
    assert_eq!(q(300.0), 255);
    assert_eq!(steps(f32::NEG_INFINITY).to_bits(), 0.0f32.to_bits());
    assert_eq!(steps(-0.0).to_bits(), 0.0f32.to_bits());
    assert_eq!(steps(f32::INFINITY), 255.0);
    assert_eq!(steps(2.0), 255.0);

    // Scalar `f16` saturates finite overflows to `±F16_MAX`, matching F16C RTZ.
    assert_eq!(f16(65504.0), F16_MAX);
    assert_eq!(f16(65535.0), F16_MAX);
    assert_eq!(f16(100_000.0), F16_MAX);
    assert_eq!(f16(-100_000.0), -F16_MAX);
    assert_eq!(f16(f32::MAX), F16_MAX);
    assert_eq!(f16(f32::MIN), -F16_MAX);
    assert_eq!(f16x4([65536.0, -65536.0, f32::MAX, f32::MIN]), [F16_MAX, -F16_MAX, F16_MAX, -F16_MAX]);
    assert!(f16(f32::INFINITY).is_infinite() && f16(f32::INFINITY).is_sign_positive());
    assert!(f16(f32::NEG_INFINITY).is_infinite() && f16(f32::NEG_INFINITY).is_sign_negative());
    assert!(f16(payload_nan).is_nan());

    assert_eq!(unit_opacity(payload_nan).to_bits(), 0);
    assert_eq!(unit_opacity(-0.0).to_bits(), 0);
    assert_eq!(unit_opacity(f32::NEG_INFINITY), 0.0);
    assert_eq!(unit_opacity(0.25), 0.25);
    assert_eq!(unit_opacity(f32::INFINITY), 1.0);
    assert_eq!(
        sanitize_layer_rgba([payload_nan, f32::INFINITY, f32::NEG_INFINITY, 0.5]),
        [0.0, F16_MAX, -F16_MAX, 0.5],
    );

    assert_eq!(opaque([payload_nan, f32::INFINITY, f32::NEG_INFINITY, neg_nan]), [0, 255, 0, 0]);
    let seed_px = [17u8, 83, 201, 144];
    let mut px = seed_px;
    over_rgba(&mut px, [payload_nan; 4]);
    assert_eq!(px, seed_px);
    lerp_rgba(&mut px, [payload_nan; 4], payload_nan);
    assert_eq!(px, seed_px);
    for cov in [f32::NEG_INFINITY, -1.0, -0.0, 0.0] {
        lerp_rgba(&mut px, [f32::NEG_INFINITY; 4], cov);
        assert_eq!(px, seed_px);
    }

    let good_lut = channel_lut(1.0);
    let mut bad_lut = good_lut;
    bad_lut[128] = payload_nan;
    bad_lut[129] = f32::INFINITY;
    bad_lut[130] = f32::NEG_INFINITY;
    let mut bad_mean = lcd_mean_lut(1.0);
    for (s, slot) in bad_mean.iter_mut().enumerate().skip(1) {
        if s % 3 == 0 {
            *slot = payload_nan;
        } else if s % 5 == 0 {
            *slot = f32::NEG_INFINITY;
        } else if s % 7 == 0 {
            *slot = f32::INFINITY;
        }
    }
    let nan_mean = [payload_nan; LCD_MEAN_ENTRIES];
    let ones_ch = [1.0f32; 256];
    let palette: [[f32; 4]; 5] = [
        [payload_nan; 4],
        [f32::INFINITY, 0.0, f32::NEG_INFINITY, 1.0],
        [f32::INFINITY, 0.5, f32::NEG_INFINITY, 0.0],
        [0.0; 4],
        [0.5, 0.25, 0.75, 0.5],
    ];
    let mask_vals = [0u8, 1, 128, 129, 130, 255];

    for w in [1usize, 3, 4, 5, 7, 8, 9, 17] {
        let seed = pattern_bytes(w * 4, 0xFACE + w as u32);
        let src_f32: Vec<[f32; 4]> = (0..w).map(|i| palette[i % palette.len()]).collect();
        let src_u8 = pattern_bytes(w * 4, 0xBEEF + w as u32);

        let mut got = seed.clone();
        lanes::over_row(&mut got, &Src::new([payload_nan; 4]));
        assert_eq!(got, seed, "over_row NaN w={w}");

        for opacity in [payload_nan, f32::NEG_INFINITY, -1.0, -0.0, 0.0, 0.5, 1.5, f32::INFINITY] {
            let (mut want_c, mut got_c) = (seed.clone(), seed.clone());
            scalar::composite_row_by(&mut want_c, &src_f32, opacity);
            lanes::composite_row_by(&mut got_c, &src_f32, opacity);
            assert_eq!(got_c, want_c, "composite_row_by w={w} opacity={opacity:?}");
            if opacity.is_nan() || opacity <= 0.0 {
                assert_eq!(got_c, seed, "composite_row_by must preserve dst w={w} opacity={opacity:?}");
                let mut got_cm = seed.clone();
                composite_row_mode(&mut got_cm, &src_f32, opacity, rune_core::BlendMode::PlusLighter);
                assert_eq!(got_cm, seed, "composite_row_mode must preserve dst w={w} opacity={opacity:?}");
            } else if opacity > 1.0 {
                let mut one_c = seed.clone();
                scalar::composite_row_by(&mut one_c, &src_f32, 1.0);
                assert_eq!(got_c, one_c, "composite_row_by must clamp opacity>1 w={w} opacity={opacity:?}");
            }

            let (mut want_b, mut got_b) = (seed.clone(), seed.clone());
            scalar::over_bgra8_row_by(&mut want_b, &src_u8, opacity);
            lanes::over_bgra8_row_by(&mut got_b, &src_u8, opacity);
            assert_eq!(got_b, want_b, "over_bgra8_row_by w={w} opacity={opacity:?}");
            if opacity.is_nan() || opacity <= 0.0 {
                assert_eq!(got_b, seed, "over_bgra8_row_by must preserve dst w={w} opacity={opacity:?}");
            } else if opacity > 1.0 {
                let mut one_b = seed.clone();
                scalar::over_bgra8_row_by(&mut one_b, &src_u8, 1.0);
                assert_eq!(got_b, one_b, "over_bgra8_row_by must clamp opacity>1 w={w} opacity={opacity:?}");
            }
        }
        let (mut want_dk, mut got_dk) = (seed.clone(), seed.clone());
        composite_row_mode(&mut want_dk, &src_f32, 0.0, rune_core::BlendMode::Darken);
        composite_row_mode(&mut got_dk, &src_f32, f32::NEG_INFINITY, rune_core::BlendMode::Darken);
        assert_eq!(got_dk, want_dk, "composite_row_mode Darken -Inf matches 0 w={w}");

        let (mut want_op, mut got_op) = (seed.clone(), seed.clone());
        scalar::write_opaque_row(&mut want_op, |i| src_f32[i]);
        write_opaque_row(&mut got_op, |i| src_f32[i]);
        assert_eq!(got_op, want_op, "write_opaque_row w={w}");

        for cov in [payload_nan, f32::NEG_INFINITY, -1.0, 0.0] {
            let keep = 1.0 - steps(cov) / 255.0;
            let (mut want_l, mut got_l) = (seed.clone(), seed.clone());
            scalar::lerp_row_const_cov(&mut want_l, cov, keep, |i| src_f32[i]);
            lerp_row_const_cov(&mut got_l, cov, keep, |i| src_f32[i]);
            assert_eq!(got_l, want_l, "lerp_row_const_cov w={w} cov={cov:?}");
            assert_eq!(got_l, seed, "lerp_row_const_cov must preserve dst w={w} cov={cov:?}");
        }

        let mask: Vec<u8> = (0..w).map(|i| mask_vals[i % mask_vals.len()]).collect();
        let nz_mask = mask.iter().filter(|&&v| v != 0).count() as u64;
        for fill in [[payload_nan; 4], [f32::INFINITY, 0.5, f32::NEG_INFINITY, 1.0], [0.5, 0.5, 0.5, 1.0]] {
            let (mut want_m, mut got_m) = (seed.clone(), seed.clone());
            let wd = scalar::over_mask_row(&mut want_m, &mask, fill, &bad_lut);
            let gd = lanes::over_mask_row(&mut got_m, &mask, fill, &bad_lut);
            assert_eq!(gd, wd, "over_mask_row count w={w} fill={fill:?}");
            assert_eq!(got_m, want_m, "over_mask_row pixels w={w} fill={fill:?}");
            if fill[0].is_nan() {
                assert_eq!(want_m, seed, "over_mask_row NaN fill must preserve dst w={w}");
            }
        }

        let mut lcd_mask: Vec<u8> = (0..w * 3).map(|i| mask_vals[(i + 1) % mask_vals.len()]).collect();
        if w >= 2 { lcd_mask[3..6].fill(0); }
        if w >= 3 { lcd_mask[6..9].copy_from_slice(&[1, 1, 1]); }
        if w >= 4 { lcd_mask[9..12].copy_from_slice(&[2, 2, 1]); }
        if w >= 5 { lcd_mask[12..15].copy_from_slice(&[3, 2, 2]); }
        let nz_lcd = lcd_mask.as_chunks::<3>().0.iter().filter(|c| **c != [0; 3]).count() as u64;
        let (mut want_nm, mut got_nm) = (seed.clone(), seed.clone());
        assert_eq!(scalar::over_lcd_row(&mut want_nm, &lcd_mask, [1.0; 4], &ones_ch, &nan_mean), nz_lcd);
        assert_eq!(lanes::over_lcd_row(&mut got_nm, &lcd_mask, [1.0; 4], &ones_ch, &nan_mean), nz_lcd);
        assert_eq!(want_nm, seed, "scalar over_lcd_row NaN mean must preserve dst w={w}");
        assert_eq!(got_nm, seed, "lanes over_lcd_row NaN mean must preserve dst w={w}");

        let (mut want_lcd, mut got_lcd) = (seed.clone(), seed.clone());
        let wl = scalar::over_lcd_row(&mut want_lcd, &lcd_mask, [0.5, 0.5, 0.5, 1.0], &bad_lut, &bad_mean);
        let gl = lanes::over_lcd_row(&mut got_lcd, &lcd_mask, [0.5, 0.5, 0.5, 1.0], &bad_lut, &bad_mean);
        assert_eq!(gl, wl, "over_lcd_row count w={w}");
        assert_eq!(got_lcd, want_lcd, "over_lcd_row pixels w={w}");

        let layer_seed = vec![[0.25f32, 0.5, 0.75, 1.0]; w];
        for additive in [false, true] {
            for fill in [[payload_nan, 0.5, 0.5, 1.0], [f32::INFINITY, 0.5, 0.5, 1.0], [f32::NEG_INFINITY; 4]] {
                let (mut wd, mut gd) = (layer_seed.clone(), layer_seed.clone());
                assert_eq!(scalar::over_mask_layer_row(&mut wd, &mask, fill, &good_lut, additive), nz_mask);
                assert_eq!(lanes::over_mask_layer_row(&mut gd, &mask, fill, &good_lut, additive), nz_mask);
                assert_eq!(wd, layer_seed, "scalar layer non-finite fill w={w} additive={additive}");
                assert_eq!(gd, layer_seed, "lanes layer non-finite fill w={w} additive={additive}");
            }
            let (mut wd, mut gd) = (layer_seed.clone(), layer_seed.clone());
            assert_eq!(scalar::over_mask_layer_row(&mut wd, &mask, [0.5, 0.25, 0.75, 0.5], &bad_lut, additive), nz_mask);
            assert_eq!(lanes::over_mask_layer_row(&mut gd, &mask, [0.5, 0.25, 0.75, 0.5], &bad_lut, additive), nz_mask);
            let got_bits: Vec<[u32; 4]> = gd.iter().map(|p| p.map(f32::to_bits)).collect();
            let want_bits: Vec<[u32; 4]> = wd.iter().map(|p| p.map(f32::to_bits)).collect();
            assert_eq!(got_bits, want_bits, "layer bad_lut mismatch w={w} additive={additive}");
            for (i, &mv) in mask.iter().enumerate() {
                if mv == 128 || mv == 129 || mv == 130 {
                    assert_eq!(gd[i], layer_seed[i], "non-finite lut entry must preserve pixel {i} w={w}");
                }
            }
        }
        let full_mask = vec![255u8; w];
        let mut ov_w = vec![[F16_MAX, -F16_MAX, 0.0, 1.0]; w];
        let mut ov_g = ov_w.clone();
        assert_eq!(scalar::over_mask_layer_row(&mut ov_w, &full_mask, [F16_MAX, F16_MAX, 0.0, 0.0], &good_lut, true), w as u64);
        assert_eq!(lanes::over_mask_layer_row(&mut ov_g, &full_mask, [F16_MAX, F16_MAX, 0.0, 0.0], &good_lut, true), w as u64);
        assert_eq!(ov_g, ov_w, "overflowing f16 layer w={w}");
        assert!(ov_g.iter().flatten().all(|v| v.is_finite() && v.abs() <= F16_MAX));

        let mut big_w = vec![[0.0f32; 4]; w];
        let mut big_g = big_w.clone();
        assert_eq!(scalar::over_mask_layer_row(&mut big_w, &full_mask, [f32::MAX, f32::MIN, 0.0, 0.0], &good_lut, true), w as u64);
        assert_eq!(lanes::over_mask_layer_row(&mut big_g, &full_mask, [f32::MAX, f32::MIN, 0.0, 0.0], &good_lut, true), w as u64);
        assert_eq!(big_g, big_w, "huge finite f16 layer w={w}");
        assert_eq!(big_g, vec![[F16_MAX, -F16_MAX, 0.0, 0.0]; w]);
    }
}

#[test]
fn composite_row_by_skips_zero_and_neg_zero_pixels() {
    let nz = [0.4f32, 0.2, 0.6, 0.5];
    let zeros: &[[f32; 4]] = &[[0.0; 4], [-0.0; 4], [-0.0, 0.0, -0.0, 0.0], [0.0, -0.0, 0.0, -0.0]];
    let opacities: &[f32] = &[0.0, -0.0, 0.25, 0.5, 1.0, 2.0, f32::NAN, f32::INFINITY];
    for w in [0usize, 1, 2, 3, 4, 5, 7, 8, 9, 15, 16, 17] {
        let all_zero: Vec<[f32; 4]> = (0..w).map(|i| zeros[i % zeros.len()]).collect();
        let mixed: Vec<[f32; 4]> =
            (0..w).map(|i| if i % 5 == 0 || i + 1 == w { nz } else { zeros[i % zeros.len()] }).collect();
        for &op in opacities {
            let eff = crate::raster::unit_opacity(op);
            for align in 0..4 {
                let range = align..align + w * 4;
                let seed = pattern_bytes(align + w * 4 + 3, 0x2026 + w as u32);
                let (mut s_zero, mut l_zero) = (seed.clone(), seed.clone());
                scalar::composite_row_by(&mut s_zero[range.clone()], &all_zero, op);
                lanes::composite_row_by(&mut l_zero[range.clone()], &all_zero, op);
                assert_eq!(s_zero, seed, "scalar all-zero w={w} align={align} op={op:?}");
                assert_eq!(l_zero, seed, "lanes all-zero w={w} align={align} op={op:?}");

                let (mut s_mix, mut l_mix, mut oracle) = (seed.clone(), seed.clone(), seed.clone());
                scalar::composite_row_by(&mut s_mix[range.clone()], &mixed, op);
                lanes::composite_row_by(&mut l_mix[range.clone()], &mixed, op);
                if eff > 0.0 {
                    for (p, s) in oracle[range.clone()].as_chunks_mut::<4>().0.iter_mut().zip(&mixed) {
                        scalar::over_rgba_px(p, [s[0] * eff, s[1] * eff, s[2] * eff, s[3] * eff]);
                    }
                }
                assert_eq!(s_mix, oracle, "scalar mixed-zero w={w} align={align} op={op:?}");
                assert_eq!(l_mix, oracle, "lanes mixed-zero w={w} align={align} op={op:?}");
            }
        }
    }
}