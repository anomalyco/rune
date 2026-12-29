use super::*;
use crate::native_surface::{ColorGamut, ColorInfo, Format, Matrix, Transfer};

fn test_picture(format: Format, matrix: Matrix) -> Picture {
    Picture {
        coded: (1920, 1088),
        crop: (0, 0, 1920, 1080),
        natural: (1920, 1080),
        format,
        color: ColorInfo { matrix, transfer: Transfer::Srgb, gamut: ColorGamut::Srgb },
        hdr_peak_nits: None,
        orient: Orient::UP,
        frame_duration: Some(1.0 / 30.0),
    }
}

#[test]
fn every_layer_gets_an_id_no_other_layer_had() {
    let ids = [next_id(), next_id(), next_id()];
    assert!(ids[0] != 0 && ids[0] < ids[1] && ids[1] < ids[2], "{ids:?}");
}

#[test]
fn dxgi_input_and_output_spaces_use_display_referred_g22() {
    assert_eq!(OUTPUT_COLOR_SPACE, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709);

    let cases = [
        (Matrix::Bt709, Format::Nv12Video, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709),
        (Matrix::Bt709, Format::Nv12Full, DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P709),
        (Matrix::Bt601, Format::Nv12Video, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P601),
        (Matrix::Bt601, Format::Nv12Full, DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P601),
        // Non-full fallback defaults to studio G22 matching `mf_picture_color`.
        (Matrix::Bt709, Format::Bgra, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709),
        (Matrix::Bt601, Format::Bgra, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P601),
    ];
    for (matrix, format, want) in cases {
        let pic = test_picture(format, matrix);
        assert_eq!(input_space(&pic), want, "{matrix:?} {format:?}");
    }
}

#[test]
fn mf_picture_color_pairs_srgb_transfer_with_matching_dxgi_g22_space() {
    let (format, color) = super::super::machine::mf_picture_color(Some(2), Some(1), 1080);
    assert_eq!(format, Format::Nv12Video);
    assert_eq!(color, ColorInfo { matrix: Matrix::Bt709, transfer: Transfer::Srgb, gamut: ColorGamut::Srgb });
    let pic = Picture {
        coded: (1920, 1080),
        crop: (0, 0, 1920, 1080),
        natural: (1920, 1080),
        format,
        color,
        hdr_peak_nits: None,
        orient: Orient::UP,
        frame_duration: None,
    };
    assert_eq!(input_space(&pic), OUTPUT_COLOR_SPACE);
}
