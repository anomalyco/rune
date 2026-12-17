use super::{decode_thumbnail_frame, downsample_nv12_to_rgba};
use crate::native_surface::{ByteFrame, ColorGamut, ColorInfo, Format, Matrix, Orient, Transfer};
use crate::video::nv12;

fn make_padded_nv12(
    w: usize,
    h: usize,
    y_stride: usize,
    uv_stride: usize,
    tight_last_row: bool,
    mut y_at: impl FnMut(usize, usize) -> u8,
    mut uv_at: impl FnMut(usize, usize) -> [u8; 2],
) -> (Vec<u8>, Vec<u8>) {
    let cw = w.div_ceil(2);
    let ch = h.div_ceil(2);
    let uv_row_bytes = cw * 2;
    let y_len = if tight_last_row { (h - 1) * y_stride + w } else { h * y_stride };
    let uv_len = if tight_last_row { (ch - 1) * uv_stride + uv_row_bytes } else { ch * uv_stride };
    // Fill stride padding with sentinel 0xAA to prove padding bytes never leak into the output.
    let mut y = vec![0xAAu8; y_len];
    let mut uv = vec![0xAAu8; uv_len];
    for row in 0..h {
        for col in 0..w {
            y[row * y_stride + col] = y_at(col, row);
        }
    }
    for row in 0..ch {
        for col in 0..cw {
            let [cb, cr] = uv_at(col, row);
            uv[row * uv_stride + col * 2] = cb;
            uv[row * uv_stride + col * 2 + 1] = cr;
        }
    }
    (y, uv)
}

#[test]
fn downsample_nv12_respects_padded_strides_tight_last_row_and_odd_sizes() {
    let color = ColorInfo { matrix: Matrix::Bt709, transfer: Transfer::Srgb, gamut: ColorGamut::Srgb };
    for tight_last_row in [false, true] {
        let (y, uv) = make_padded_nv12(13, 9, 32, 24, tight_last_row, |_, _| 72, |_, _| [96, 184]);
        let (w, h, got) = downsample_nv12_to_rgba(
            &y, 32, &uv, 24, 13, 9, 5, 3, Format::Nv12Video, color, Orient::UP,
        )
        .expect("downsample 13x9 -> 5x3");
        let ref_frame = ByteFrame {
            width: 5,
            height: 3,
            format: Format::Nv12Video,
            color,
            planes: [vec![72u8; 15], [96u8, 184u8].repeat(6)],
        };
        let (rw, rh, expected) = nv12::byte_frame_to_rgba(&ref_frame, Orient::UP).expect("ref");
        assert_eq!((w, h, got), (rw, rh, expected));
    }

    // Odd 3x3 -> 1x1 matches full-frame decode followed by exact linear-light average.
    let y_vals = [16u8, 80, 140, 50, 110, 190, 90, 160, 235];
    let uv_vals = [[90u8, 150u8], [110, 170], [130, 120], [140, 100]];
    let (y, uv) = make_padded_nv12(
        3,
        3,
        7,
        9,
        true,
        |x, y| y_vals[y * 3 + x],
        |x, y| uv_vals[y * 2 + x],
    );
    let (_, _, got) = downsample_nv12_to_rgba(
        &y, 7, &uv, 9, 3, 3, 1, 1, Format::Nv12Video, color, Orient::UP,
    )
    .expect("3x3 -> 1x1");
    let packed = ByteFrame {
        width: 3,
        height: 3,
        format: Format::Nv12Video,
        color,
        planes: [y_vals.to_vec(), uv_vals.into_iter().flatten().collect()],
    };
    let (_, _, full) = nv12::byte_frame_to_rgba(&packed, Orient::UP).expect("full 3x3");
    let expected = rune_image::downsample_rgba(3, 3, &full, 1, 1).expect("ref downsample");
    for c in 0..4 {
        assert!(
            got[c].abs_diff(expected[c]) <= 1,
            "channel {c}: got {} expected {}",
            got[c],
            expected[c]
        );
    }
}

#[test]
fn downsample_nv12_averages_in_linear_light_not_gamma_space() {
    // 50% pure black + 50% pure white averages to linear 0.5 -> sRGB 188 (never 128).
    let cases = [
        (Format::Nv12Video, Transfer::Srgb, 16u8, 235u8),
        (Format::Nv12Full, Transfer::Srgb, 0u8, 255u8),
        (Format::Nv12Video, Transfer::Bt709, 16u8, 235u8),
        (Format::Nv12Full, Transfer::Bt709, 0u8, 255u8),
    ];
    for (format, transfer, black_y, white_y) in cases {
        let color = ColorInfo { matrix: Matrix::Bt709, transfer, gamut: ColorGamut::Srgb };
        // Left half black, right half white (8x4 -> 1x1) with padded strides.
        let (y_split, uv_split) = make_padded_nv12(
            8,
            4,
            16,
            16,
            false,
            |x, _| if x < 4 { black_y } else { white_y },
            |_, _| [128, 128],
        );
        let (_, _, split) = downsample_nv12_to_rgba(
            &y_split, 16, &uv_split, 16, 8, 4, 1, 1, format, color, Orient::UP,
        )
        .expect("split linear");
        assert_eq!(split, vec![188, 188, 188, 255], "split {format:?}/{transfer:?}");

        // 4x4 checkerboard -> 2x2 (matches rune-image linear-light checkerboard test).
        let (y_chk, uv_chk) = make_padded_nv12(
            4,
            4,
            8,
            8,
            true,
            |x, y| if (x + y) % 2 == 0 { white_y } else { black_y },
            |_, _| [128, 128],
        );
        let (_, _, chk) = downsample_nv12_to_rgba(
            &y_chk, 8, &uv_chk, 8, 4, 4, 2, 2, format, color, Orient::UP,
        )
        .expect("checkerboard linear");
        assert_eq!(chk, [188u8, 188, 188, 255].repeat(4), "checker {format:?}/{transfer:?}");
    }
}

#[test]
fn downsample_nv12_preserves_bt709_bt601_and_all_eight_orientations() {
    let cases = [
        (Format::Nv12Video, Matrix::Bt709, Transfer::Bt709, [81u8, 90, 240]),
        (Format::Nv12Video, Matrix::Bt601, Transfer::Bt709, [81u8, 90, 240]),
        (Format::Nv12Full, Matrix::Bt709, Transfer::Srgb, [145u8, 54, 34]),
        (Format::Nv12Full, Matrix::Bt601, Transfer::Srgb, [41u8, 240, 110]),
        (Format::Nv12Video, Matrix::Bt709, Transfer::Srgb, [126u8, 128, 128]),
    ];
    for (format, matrix, transfer, [yv, cb, cr]) in cases {
        let color = ColorInfo { matrix, transfer, gamut: ColorGamut::Srgb };
        let (y, uv) = make_padded_nv12(64, 36, 96, 80, false, |_, _| yv, |_, _| [cb, cr]);
        let (tw, th, got) = downsample_nv12_to_rgba(
            &y, 96, &uv, 80, 64, 36, 16, 9, format, color, Orient::UP,
        )
        .expect("downsample to rgba");
        assert_eq!((tw, th), (16, 9));
        let ref_frame = ByteFrame {
            width: 16,
            height: 9,
            format,
            color,
            planes: [vec![yv; 16 * 9], [cb, cr].repeat(8 * 5)],
        };
        let (_, _, expected) = nv12::byte_frame_to_rgba(&ref_frame, Orient::UP).expect("ref");
        assert_eq!(got, expected, "mismatch for {format:?}/{matrix:?}/{transfer:?}");
    }

    // 4-quadrant 32x16 -> 8x4 matches `nv12::byte_frame_to_rgba` of an 8x4 frame across all 8 orients.
    let color = ColorInfo { matrix: Matrix::Bt709, transfer: Transfer::Srgb, gamut: ColorGamut::Srgb };
    let quad_y = |x: usize, y: usize, w: usize, h: usize| match (x >= w / 2, y >= h / 2) {
        (false, false) => 81u8,
        (true, false) => 173,
        (false, true) => 32,
        (true, true) => 235,
    };
    let quad_uv = |cx: usize, cy: usize, cw: usize, ch: usize| match (cx >= cw / 2, cy >= ch / 2) {
        (false, false) => [90u8, 240u8],
        (true, false) => [44, 21],
        (false, true) => [240, 118],
        (true, true) => [128, 128],
    };
    let (y, uv) = make_padded_nv12(32, 16, 48, 40, false, |x, y| quad_y(x, y, 32, 16), |x, y| quad_uv(x, y, 16, 8));
    let (ry, ruv) = make_padded_nv12(8, 4, 8, 8, false, |x, y| quad_y(x, y, 8, 4), |x, y| quad_uv(x, y, 4, 2));
    let ref_small = ByteFrame { width: 8, height: 4, format: Format::Nv12Video, color, planes: [ry, ruv] };
    let all_orients = [
        Orient::UP,
        Orient::ROTATE_90_CW,
        Orient::ROTATE_180,
        Orient::ROTATE_270_CW,
        Orient::FLIP_H,
        Orient::FLIP_V,
        Orient::TRANSPOSE,
        Orient::TRANSVERSE,
    ];
    for orient in all_orients {
        let (gw, gh, got) = downsample_nv12_to_rgba(
            &y, 48, &uv, 40, 32, 16, 8, 4, Format::Nv12Video, color, orient,
        )
        .expect("oriented");
        let (ew, eh, expected) = nv12::byte_frame_to_rgba(&ref_small, orient).expect("ref oriented");
        assert_eq!((gw, gh, got), (ew, eh, expected), "orientation mismatch for {orient:?}");
    }
}

#[test]
fn decode_thumbnail_frame_handles_orientation_sar_and_bounds_errors() {
    let color = ColorInfo { matrix: Matrix::Bt709, transfer: Transfer::Bt709, gamut: ColorGamut::Srgb };
    let frame = ByteFrame {
        width: 24,
        height: 12,
        format: Format::Nv12Video,
        color,
        planes: [vec![126u8; 24 * 12], vec![128u8; 24 * 6]],
    };
    let (w, h, rgba) =
        decode_thumbnail_frame(&frame, Orient::ROTATE_90_CW, (12, 24), 8).expect("rotated");
    assert_eq!((w, h, rgba.len()), (4, 8, 4 * 8 * 4));

    let (w, h, rgba) = decode_thumbnail_frame(&frame, Orient::UP, (48, 12), 0).expect("sar");
    assert_eq!((w, h, rgba.len()), (24, 6, 24 * 6 * 4));

    let (w, h, rgba) = decode_thumbnail_frame(&frame, Orient::UP, (24, 12), 320).expect("identity");
    assert_eq!((w, h, rgba.len()), (24, 12, 24 * 12 * 4));

    let y = vec![128u8; 16];
    let uv = vec![128u8; 8];
    let call = |y: &[u8], ys, uv: &[u8], uvs, sw, sh, dw, dh, fmt| {
        downsample_nv12_to_rgba(y, ys, uv, uvs, sw, sh, dw, dh, fmt, color, Orient::UP)
    };
    assert!(call(&y, 4, &uv, 4, 0, 4, 1, 1, Format::Nv12Video).is_err());
    assert!(call(&y, 4, &uv, 4, 4, 0, 1, 1, Format::Nv12Video).is_err());
    assert!(call(&y, 4, &uv, 4, 4, 4, 0, 1, Format::Nv12Video).is_err());
    assert!(call(&y, 4, &uv, 4, 4, 4, 1, 0, Format::Nv12Video).is_err());
    assert!(call(&y, 4, &uv, 4, 4, 4, 5, 2, Format::Nv12Video).is_err());
    assert!(call(&y, 3, &uv, 4, 4, 4, 2, 2, Format::Nv12Video).is_err());
    assert!(call(&y, 4, &uv, 2, 4, 4, 2, 2, Format::Nv12Video).is_err());
    assert!(call(&y[..15], 4, &uv, 4, 4, 4, 2, 2, Format::Nv12Video).is_err());
    assert!(call(&y, 4, &uv[..7], 4, 4, 4, 2, 2, Format::Nv12Video).is_err());
    assert!(call(&y, usize::MAX, &uv, 4, 4, 4, 2, 2, Format::Nv12Video).is_err());
    assert!(call(&y, 4, &uv, 4, 4, 4, 2, 2, Format::Bgra).is_err());
}
