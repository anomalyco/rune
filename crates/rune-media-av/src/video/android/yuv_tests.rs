//! Unit tests for Android Q16 fixed-point `YUV_420_888` conversion and pooled BGRA framing.

#![forbid(unsafe_code)]

use super::super::bridge::{AndroidDecodedFrame, AndroidFramePixels};
use super::super::state::decode_frame_to_pooled_frame;
use super::{
    Yuv420Planes, YuvCoeffs, rgba8_to_bgra_frame, rgba8_to_bgra_pooled, yuv420_888_to_bgra_frame,
    yuv420_888_to_bgra_pooled, yuv420_888_to_rgba8,
};
use crate::frame::plane_pool::PlaneBufferPool;
use crate::native_surface::{ColorGamut, ColorInfo, Format, Matrix, NativeSurface, Orient, Transfer};

fn f32_ref_rgb(y_raw: u8, u_raw: u8, v_raw: u8, full_range: bool, matrix: Matrix) -> [u8; 3] {
    let (kr, kb) = match matrix {
        Matrix::Bt601 => (0.299_f32, 0.114_f32),
        Matrix::Bt709 => (0.2126_f32, 0.0722_f32),
        Matrix::Bt2020 => (0.2627_f32, 0.0593_f32),
    };
    let kg = 1.0 - kr - kb;
    let r_v = 2.0 * (1.0 - kr);
    let b_u = 2.0 * (1.0 - kb);
    let g_u = -2.0 * kb * (1.0 - kb) / kg;
    let g_v = -2.0 * kr * (1.0 - kr) / kg;
    let yf = f32::from(y_raw);
    let uf = f32::from(u_raw) - 128.0;
    let vf = f32::from(v_raw) - 128.0;
    let (y, cb, cr) = if full_range {
        (yf / 255.0, uf / 255.0, vf / 255.0)
    } else {
        ((yf - 16.0) / 219.0, uf / 224.0, vf / 224.0)
    };
    let r = (y + r_v * cr).clamp(0.0, 1.0);
    let g = (y + g_u * cb + g_v * cr).clamp(0.0, 1.0);
    let b = (y + b_u * cb).clamp(0.0, 1.0);
    [(r * 255.0).round() as u8, (g * 255.0).round() as u8, (b * 255.0).round() as u8]
}

fn next_u64(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

fn fill_plane(
    cols: usize,
    rows: usize,
    row_stride: usize,
    pixel_stride: usize,
    sample: impl Fn(usize, usize) -> u8,
) -> Vec<u8> {
    let min_span = (cols - 1) * pixel_stride + 1;
    let mut buf = vec![0xA5u8; (rows - 1) * row_stride + min_span];
    for r in 0..rows {
        for c in 0..cols {
            buf[r * row_stride + c * pixel_stride] = sample(c, r);
        }
    }
    buf
}

#[test]
fn q16_matches_f32_reference_within_one_lsb_across_all_matrices_and_ranges() {
    let corners: [u8; 18] = [
        0, 1, 15, 16, 17, 64, 127, 128, 129, 192, 234, 235, 236, 239, 240, 241, 254, 255,
    ];
    let mut rng_state = 0x9E37_79B9_7F4A_7C15_u64;
    for matrix in [Matrix::Bt601, Matrix::Bt709, Matrix::Bt2020] {
        for full_range in [false, true] {
            let coeffs = YuvCoeffs::new(matrix, full_range);
            let (black_y, white_y) = if full_range { (0, 255) } else { (16, 235) };
            let (rc, gc, bc) = coeffs.chroma_terms(128, 128);
            assert_eq!(coeffs.pixel::<false>(black_y, rc, gc, bc), [0, 0, 0, 255]);
            assert_eq!(coeffs.pixel::<false>(white_y, rc, gc, bc), [255, 255, 255, 255]);
            assert_eq!(coeffs.pixel::<true>(white_y, rc, gc, bc), [255, 255, 255, 255]);

            for &yv in &corners {
                for &uv in &corners {
                    for &vv in &corners {
                        let (r_c, g_c, b_c) = coeffs.chroma_terms(uv, vv);
                        let rgba = coeffs.pixel::<false>(yv, r_c, g_c, b_c);
                        let bgra = coeffs.pixel::<true>(yv, r_c, g_c, b_c);
                        let want = f32_ref_rgb(yv, uv, vv, full_range, matrix);
                        assert_eq!(rgba[3], 255);
                        assert_eq!(bgra, [rgba[2], rgba[1], rgba[0], 255]);
                        for ch in 0..3 {
                            assert!(rgba[ch].abs_diff(want[ch]) <= 1);
                        }
                    }
                }
            }

            for _ in 0..10_000 {
                let word = next_u64(&mut rng_state);
                let (yv, uv, vv) = (word as u8, (word >> 8) as u8, (word >> 16) as u8);
                let (r_c, g_c, b_c) = coeffs.chroma_terms(uv, vv);
                let rgba = coeffs.pixel::<false>(yv, r_c, g_c, b_c);
                let want = f32_ref_rgb(yv, uv, vv, full_range, matrix);
                for ch in 0..3 {
                    assert!(rgba[ch].abs_diff(want[ch]) <= 1);
                }
            }
        }
    }
}

#[test]
fn paired_chroma_handles_odd_dimensions_and_padded_strides() {
    let dims = [(1u32, 1u32), (1, 2), (2, 1), (2, 2), (3, 1), (3, 3), (5, 4), (7, 5), (17, 3)];
    let color = ColorInfo { matrix: Matrix::Bt2020, transfer: Transfer::Hlg, gamut: ColorGamut::Bt2020 };
    for (w, h) in dims {
        let (wu, hu) = (w as usize, h as usize);
        let (uv_w, uv_h) = (wu.div_ceil(2), hu.div_ceil(2));
        let y_stride = wu + 5;
        let y_buf = fill_plane(wu, hu, y_stride, 1, |x, r| ((x * 29 + r * 43 + 7) & 0xFF) as u8);
        for (u_ps, v_ps) in [(1usize, 1usize), (2, 2), (3, 2)] {
            let u_stride = (uv_w - 1) * u_ps + 1 + 4;
            let v_stride = (uv_w - 1) * v_ps + 1 + 3;
            let u_buf = fill_plane(uv_w, uv_h, u_stride, u_ps, |x, r| ((x * 37 + r * 17 + 19) & 0xFF) as u8);
            let v_buf = fill_plane(uv_w, uv_h, v_stride, v_ps, |x, r| ((x * 61 + r * 11 + 53) & 0xFF) as u8);
            for matrix in [Matrix::Bt601, Matrix::Bt709, Matrix::Bt2020] {
                for full_range in [false, true] {
                    let planes = Yuv420Planes {
                        width: w,
                        height: h,
                        y: &y_buf,
                        y_row_stride: y_stride,
                        u: &u_buf,
                        u_row_stride: u_stride,
                        u_pixel_stride: u_ps,
                        v: &v_buf,
                        v_row_stride: v_stride,
                        v_pixel_stride: v_ps,
                        full_range,
                        matrix,
                    };
                    let rgba = yuv420_888_to_rgba8(&planes).unwrap();
                    let bgra = yuv420_888_to_bgra_frame(&planes, color).unwrap();
                    assert_eq!(bgra.format, Format::Bgra);
                    assert_eq!(bgra.color.matrix, Matrix::Bt709);
                    assert_eq!(bgra.color.transfer, Transfer::Hlg);
                    assert_eq!(bgra.color.gamut, ColorGamut::Bt2020);
                    assert!(bgra.planes[1].is_empty());
                    for row in 0..hu {
                        for col in 0..wu {
                            let idx = (row * wu + col) * 4;
                            let yv = y_buf[row * y_stride + col];
                            let uv = u_buf[(row / 2) * u_stride + (col / 2) * u_ps];
                            let vv = v_buf[(row / 2) * v_stride + (col / 2) * v_ps];
                            let want = f32_ref_rgb(yv, uv, vv, full_range, matrix);
                            let px = &rgba[idx..idx + 4];
                            assert_eq!(px[3], 255);
                            assert_eq!(bgra.planes[0][idx..idx + 4], [px[2], px[1], px[0], 255]);
                            for ch in 0..3 {
                                assert!(px[ch].abs_diff(want[ch]) <= 1);
                            }
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn pooled_decode_reuses_single_bgra_plane_and_ignores_malformed_frames() {
    let pool = PlaneBufferPool::new();
    let surface = NativeSurface::new();
    let (w, h) = (6u32, 4u32);
    let y0 = vec![180u8; 24];
    let uv0 = vec![96u8, 176, 96, 176, 96, 176, 96, 176, 96, 176, 96, 176];
    let planes0 = Yuv420Planes {
        width: w,
        height: h,
        y: &y0,
        y_row_stride: 6,
        u: &uv0,
        u_row_stride: 6,
        u_pixel_stride: 2,
        v: &uv0[1..],
        v_row_stride: 6,
        v_pixel_stride: 2,
        full_range: false,
        matrix: Matrix::Bt709,
    };
    let expected0 = yuv420_888_to_bgra_frame(&planes0, ColorInfo::default()).unwrap();
    let (pooled0, orient0, pts0) = decode_frame_to_pooled_frame(
        AndroidDecodedFrame {
            width: w,
            height: h,
            rotation_degrees: 90,
            pts_us: 250_000,
            color: ColorInfo::default(),
            full_range: false,
            pixels: AndroidFramePixels::Yuv420 {
                y: y0.clone(),
                y_row_stride: 6,
                u: uv0.clone(),
                u_row_stride: 6,
                u_pixel_stride: 2,
                v: uv0[1..].to_vec(),
                v_row_stride: 6,
                v_pixel_stride: 2,
            },
        },
        &pool,
    )
    .unwrap();
    assert_eq!(orient0, Orient::ROTATE_90_CW);
    assert!((pts0 - 0.25).abs() < 1e-6);
    assert_eq!(pooled0.as_frame().planes[0], expected0.planes[0]);
    let ptr0 = pooled0.as_frame().planes[0].as_ptr().addr();
    let cap0 = pooled0.as_frame().planes[0].capacity();
    pooled0.push_oriented_to(&surface, 1, orient0).unwrap();
    surface.clear();
    assert_eq!(pool.pooled_planes(), 1);

    let malformed = Yuv420Planes { y: &[0u8; 4], ..planes0 };
    assert!(yuv420_888_to_bgra_pooled(&malformed, ColorInfo::default(), &pool).is_err());
    assert_eq!(pool.pooled_planes(), 1);

    let y1 = vec![48u8; 24];
    let planes1 = Yuv420Planes { y: &y1, ..planes0 };
    let expected1 = yuv420_888_to_bgra_frame(&planes1, ColorInfo::default()).unwrap();
    let pooled1 = yuv420_888_to_bgra_pooled(&planes1, ColorInfo::default(), &pool).unwrap();
    assert_eq!(pooled1.as_frame().planes[0].as_ptr().addr(), ptr0);
    assert_eq!(pooled1.as_frame().planes[0].capacity(), cap0);
    assert_eq!(pooled1.as_frame().planes[0], expected1.planes[0]);
    drop(pooled1);
    assert_eq!(pool.pooled_planes(), 1);

    let rgba: Vec<u8> = (0..96u8).collect();
    let expected_rgba = rgba8_to_bgra_frame(w, h, &rgba, 24, ColorInfo::default()).unwrap();
    let pooled_rgba = rgba8_to_bgra_pooled(w, h, &rgba, 24, ColorInfo::default(), &pool).unwrap();
    assert_eq!(pooled_rgba.as_frame().planes[0].as_ptr().addr(), ptr0);
    assert_eq!(pooled_rgba.as_frame().planes[0], expected_rgba.planes[0]);
    drop(pooled_rgba);
    assert_eq!(pool.pooled_planes(), 1);

    pool.close();
    assert_eq!(pool.pooled_planes(), 0);
    drop(yuv420_888_to_bgra_pooled(&planes1, ColorInfo::default(), &pool).unwrap());
    assert_eq!(pool.pooled_planes(), 0);
}
