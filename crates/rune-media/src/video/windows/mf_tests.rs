use super::{Anchor, LayerColorSpace, clamp_aperture, layer_input_space, mf_picture_color, nv12_luma_rows};
use crate::native_surface::{ByteFrame, ColorGamut, ColorInfo, Format, Matrix, Orient, Transfer, nv12_reference};
use std::time::Duration;

#[test]
fn anchor_when_handles_tiny_nonfinite_and_out_of_range_inputs_without_panicking() {
    let at = rune_core::time::now();
    let normal = Anchor { at, pos: 2.0, rate: 2.0 };
    assert_eq!(normal.when(5.0), at + Duration::from_millis(1_500));

    for rate in [1e-22, 0.0, -1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let anchor = Anchor { at, pos: 1.0, rate };
        for pos in [0.0, 2.0, -1e20, 1e20, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let _ = anchor.when(pos);
        }
    }
    let anchor = Anchor { at, pos: 1.0, rate: 1.0 };
    assert_eq!(anchor.when(f64::NAN), at);
    assert_eq!(anchor.when(f64::INFINITY), at);
    assert_eq!(anchor.when(-1e20), at);
}

#[test]
fn mf_aperture_clamps_out_of_range_offsets_without_underflow_and_preserves_even_crop() {
    // Neighbouring valid apertures stay exact.
    assert_eq!(clamp_aperture((1920, 1088), 0, 0, 1920, 1080), (0, 0, 1920, 1080));
    assert_eq!(clamp_aperture((1920, 1088), 16, 8, 1280, 720), (16, 8, 1280, 720));

    // Offsets past coded size clamp inside coded without u32 underflow.
    assert_eq!(clamp_aperture((640, 480), 2000, 3000, 640, 480), (638, 478, 2, 2));
    assert_eq!(clamp_aperture((641, 481), 640, 480, 1, 1), (638, 478, 2, 2));
    assert_eq!(clamp_aperture((2, 2), i16::MAX, i16::MAX, i32::MAX, i32::MAX), (0, 0, 2, 2));
    assert_eq!(clamp_aperture((640, 480), -12, -8, 320, 240), (0, 0, 320, 240));
    assert_eq!(clamp_aperture((640, 480), 0, 0, 0, 480), (0, 0, 640, 480));
}

#[test]
fn mf_nv12_luma_rows_checks_pitch_and_buffer_length_before_raw_slice_reads() {
    // Valid 1080-row and 1088-row NV12 buffers pass with exact luma row counts.
    assert_eq!(
        nv12_luma_rows(1920, 1920 * 1080 * 3 / 2, 1088, (0, 0, 1920, 1080)),
        Some(1080)
    );
    assert_eq!(
        nv12_luma_rows(1920, 1920 * 1088 * 3 / 2, 1088, (0, 0, 1920, 1080)),
        Some(1088)
    );

    // Truncated buffer (missing chroma or smaller than crop) is rejected.
    assert_eq!(nv12_luma_rows(640, 640 * 480, 480, (0, 0, 640, 480)), None);
    assert_eq!(nv12_luma_rows(640, 128, 480, (0, 0, 640, 480)), None);

    // Crop wider than pitch, odd crop, or non-positive pitch is rejected.
    assert_eq!(nv12_luma_rows(320, 1_000_000, 480, (0, 0, 640, 480)), None);
    assert_eq!(nv12_luma_rows(640, 1_000_000, 480, (322, 0, 320, 480)), None);
    assert_eq!(nv12_luma_rows(0, 1_000_000, 480, (0, 0, 640, 480)), None);
    assert_eq!(nv12_luma_rows(-640, 1_000_000, 480, (0, 0, 640, 480)), None);
}

#[test]
fn mf_picture_color_maps_range_matrix_and_display_referred_transfer() {
    // Media Foundation constants: range 1 = 0..255 (full), 2 = 16..235 (studio), 0 = unknown;
    // matrix 1 = BT.709, 2 = BT.601, 0 = unknown, 4/5 = BT.2020.
    let cases = [
        (Some(2), Some(1), 1080, Format::Nv12Video, Matrix::Bt709, LayerColorSpace::StudioG22Bt709),
        (Some(1), Some(1), 1080, Format::Nv12Full, Matrix::Bt709, LayerColorSpace::FullG22Bt709),
        (Some(2), Some(2), 480, Format::Nv12Video, Matrix::Bt601, LayerColorSpace::StudioG22Bt601),
        (Some(1), Some(2), 480, Format::Nv12Full, Matrix::Bt601, LayerColorSpace::FullG22Bt601),
        // Explicit matrix overrides the height heuristic in both directions.
        (Some(2), Some(1), 480, Format::Nv12Video, Matrix::Bt709, LayerColorSpace::StudioG22Bt709),
        (Some(2), Some(2), 1080, Format::Nv12Video, Matrix::Bt601, LayerColorSpace::StudioG22Bt601),
        // Absent or unknown range defaults to limited/studio range.
        (None, Some(1), 1080, Format::Nv12Video, Matrix::Bt709, LayerColorSpace::StudioG22Bt709),
        (Some(0), Some(1), 1080, Format::Nv12Video, Matrix::Bt709, LayerColorSpace::StudioG22Bt709),
        // Absent or unknown matrix follows height (< 720 -> BT.601, >= 720 -> BT.709).
        (None, None, 718, Format::Nv12Video, Matrix::Bt601, LayerColorSpace::StudioG22Bt601),
        (None, None, 720, Format::Nv12Video, Matrix::Bt709, LayerColorSpace::StudioG22Bt709),
        (None, Some(0), 576, Format::Nv12Video, Matrix::Bt601, LayerColorSpace::StudioG22Bt601),
        (None, Some(0), 1080, Format::Nv12Video, Matrix::Bt709, LayerColorSpace::StudioG22Bt709),
        // Unsupported matrix tags (e.g. BT.2020 = 4) fall back consistently across layer + shader.
        (None, Some(4), 2160, Format::Nv12Video, Matrix::Bt709, LayerColorSpace::StudioG22Bt709),
    ];

    for (range, matrix_attr, height, want_fmt, want_matrix, want_space) in cases {
        let (fmt, color) = mf_picture_color(range, matrix_attr, height);
        assert_eq!(fmt, want_fmt, "range={range:?} matrix={matrix_attr:?} h={height}");
        assert_eq!(
            color,
            ColorInfo { matrix: want_matrix, transfer: Transfer::Srgb, gamut: ColorGamut::Srgb },
            "range={range:?} matrix={matrix_attr:?} h={height}"
        );
        assert_eq!(layer_input_space(color.matrix, fmt), want_space);
    }
}

#[test]
fn mf_picture_color_matches_dcomp_g22_brightness_across_shader_and_cpu_paths() {
    // Exact limited-range BT.709 neutral-chroma table from issue #4593:
    // DComp G22 layer displays Y without camera-OETF lift; shader and CPU nv12 paths must match.
    let (format, color) = mf_picture_color(Some(2), Some(1), 1080);
    let expected_rows: &[(u8, u8)] = &[
        (16, 0),
        (30, 16),
        (54, 44),
        (128, 130),
        (180, 191),
        (235, 255),
    ];
    for &(y, want) in expected_rows {
        let lin = nv12_reference(y, 128, 128, format, color);
        let linear_target_u8 = (rune_core::color::srgb_encode(lin[0].clamp(0.0, 1.0)) * 255.0).round() as u8;
        assert_eq!(linear_target_u8, want, "linear-target shader mismatch at Y={y}");

        let frame = ByteFrame {
            width: 2,
            height: 2,
            format,
            color,
            planes: [vec![y; 4], vec![128, 128]],
        };
        let Ok((w, h, rgba)) = crate::video::nv12::byte_frame_to_rgba(&frame, Orient::UP) else {
            panic!("byte_frame_to_rgba failed for Y={y}");
        };
        assert_eq!((w, h), (2, 2));
        assert_eq!([rgba[0], rgba[1], rgba[2], rgba[3]], [want, want, want, 255], "CPU nv12 mismatch at Y={y}");
    }

    // Full range (0..255) preserves every neutral luma code exactly across both matrices.
    for matrix_attr in [1, 2] {
        let (full_fmt, full_color) = mf_picture_color(Some(1), Some(matrix_attr), 1080);
        for y in [0u8, 16, 30, 54, 128, 180, 235, 255] {
            let lin = nv12_reference(y, 128, 128, full_fmt, full_color);
            let encoded = (rune_core::color::srgb_encode(lin[0].clamp(0.0, 1.0)) * 255.0).round() as u8;
            assert_eq!(encoded, y, "full-range mismatch at matrix={matrix_attr} Y={y}");
        }
    }

    // Exhaustive studio-range (16..=235) parity between linear-target sRGB round-trip and G22 layer.
    for y in 16u8..=235 {
        let g22_layer = (((f32::from(y) - 16.0) / 219.0) * 255.0).round() as u8;
        let lin = nv12_reference(y, 128, 128, format, color);
        let shader_u8 = (rune_core::color::srgb_encode(lin[0].clamp(0.0, 1.0)) * 255.0).round() as u8;
        assert_eq!(shader_u8, g22_layer, "studio-range Y={y} diverged from DComp G22");
    }
}
