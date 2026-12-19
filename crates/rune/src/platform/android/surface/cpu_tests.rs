use super::{
    CopyPixelsError, MAX_CPU_SURFACE_DIM, WINDOW_FORMAT_RGBA_8888, WINDOW_FORMAT_RGBX_8888,
    copy_bgra_to_rgba_strided, sanitize_cpu_surface_size, validate_buffer_layout,
    validate_buffer_layout_with_limit,
};

#[test]
fn copies_and_swizzles_tightly_packed_bgra_to_rgba() {
    // Two pixels in BGRA: (B=10, G=20, R=30, A=40), (B=1, G=2, R=3, A=200)
    let src = [10u8, 20, 30, 40, 1, 2, 3, 200];
    let mut dst = [0xAAu8; 8];
    assert_eq!(
        copy_bgra_to_rgba_strided(&src, 2, 1, &mut dst, 2, 1, 2, false),
        Ok((2, 1))
    );
    assert_eq!(dst, [30, 20, 10, 40, 3, 2, 1, 200]);

    let mut opaque_dst = [0xAAu8; 8];
    assert_eq!(
        copy_bgra_to_rgba_strided(&src, 2, 1, &mut opaque_dst, 2, 1, 2, true),
        Ok((2, 1))
    );
    assert_eq!(opaque_dst, [30, 20, 10, 0xff, 3, 2, 1, 0xff]);
}

#[test]
fn copies_with_stride_greater_than_width_without_touching_padding() {
    // 2x2 source BGRA -> 2x2 dest with stride 4 pixels (16 bytes/row).
    let src = [
        // Row 0
        1, 2, 3, 4, 5, 6, 7, 8, // Row 1
        9, 10, 11, 12, 13, 14, 15, 16,
    ];
    let mut dst = [0xCCu8; 32];
    assert_eq!(
        copy_bgra_to_rgba_strided(&src, 2, 2, &mut dst, 2, 2, 4, false),
        Ok((2, 2))
    );
    assert_eq!(&dst[0..8], &[3, 2, 1, 4, 7, 6, 5, 8]);
    assert_eq!(&dst[8..16], &[0xCC; 8]);
    assert_eq!(&dst[16..24], &[11, 10, 9, 12, 15, 14, 13, 16]);
    assert_eq!(&dst[24..32], &[0xCC; 8]);
}

#[test]
fn clamps_when_dest_is_smaller_and_fills_uncovered_when_dest_is_larger() {
    let src = [
        1, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 255, 10, 11, 12, 255, 13, 14, 15, 255, 16, 17, 18, 255,
    ];
    let mut small = [0xEEu8; 4];
    assert_eq!(
        copy_bgra_to_rgba_strided(&src, 3, 2, &mut small, 1, 1, 1, false),
        Ok((1, 1))
    );
    assert_eq!(small, [3, 2, 1, 255]);

    // 1x1 src -> 2x2 dst with stride 3 (padding stays 0x77, uncovered pixels cleared opaque black).
    let tiny = [10u8, 20, 30, 128];
    let mut big = [0x77u8; 24];
    assert_eq!(
        copy_bgra_to_rgba_strided(&tiny, 1, 1, &mut big, 2, 2, 3, true),
        Ok((1, 1))
    );
    assert_eq!(&big[0..4], &[30, 20, 10, 0xff]);
    assert_eq!(&big[4..8], &[0, 0, 0, 0xff]);
    assert_eq!(&big[8..12], &[0x77; 4]);
    assert_eq!(&big[12..20], &[0, 0, 0, 0xff, 0, 0, 0, 0xff]);
    assert_eq!(&big[20..24], &[0x77; 4]);
}

#[test]
fn rejects_null_bits_stride_smaller_than_width_zero_dims_format_and_overflow() {
    assert_eq!(
        validate_buffer_layout(4, 4, 4, 4, 4, true, WINDOW_FORMAT_RGBA_8888),
        Err(CopyPixelsError::NullBits)
    );
    assert_eq!(
        validate_buffer_layout(4, 4, 4, 4, 4, false, 4), // WINDOW_FORMAT_RGB_565
        Err(CopyPixelsError::UnsupportedFormat(4))
    );
    assert!(validate_buffer_layout(4, 4, 4, 4, 4, false, WINDOW_FORMAT_RGBX_8888).is_ok());

    for (sw, sh, dw, dh, stride) in [
        (0, 4, 4, 4, 4),
        (4, 0, 4, 4, 4),
        (4, 4, 0, 4, 4),
        (4, 4, 4, 0, 4),
        (4, 4, -1, 4, 4),
        (4, 4, 4, -2, 4),
    ] {
        assert_eq!(
            validate_buffer_layout(sw, sh, dw, dh, stride, false, WINDOW_FORMAT_RGBA_8888),
            Err(CopyPixelsError::ZeroDimensions),
            "expected ZeroDimensions for ({sw}, {sh}, {dw}, {dh}, {stride})"
        );
    }

    assert_eq!(
        validate_buffer_layout(4, 4, 4, 4, 3, false, WINDOW_FORMAT_RGBA_8888),
        Err(CopyPixelsError::StrideSmallerThanWidth)
    );
    assert_eq!(
        validate_buffer_layout(4, 4, 4, 4, -4, false, WINDOW_FORMAT_RGBA_8888),
        Err(CopyPixelsError::StrideSmallerThanWidth)
    );

    // 2^31 * 2^31 * 4 overflows both u32 and usize/isize::MAX on 32-bit and 64-bit targets.
    assert_eq!(
        validate_buffer_layout(
            4,
            4,
            i32::MAX,
            i32::MAX,
            i32::MAX,
            false,
            WINDOW_FORMAT_RGBA_8888
        ),
        Err(CopyPixelsError::Overflow)
    );
    assert_eq!(
        validate_buffer_layout(u32::MAX, u32::MAX, 4, 4, 4, false, WINDOW_FORMAT_RGBA_8888),
        Err(CopyPixelsError::Overflow)
    );
    assert_eq!(
        validate_buffer_layout_with_limit(4, 4, 4, 4, 4, false, WINDOW_FORMAT_RGBA_8888, 63),
        Err(CopyPixelsError::Overflow)
    );

    let mut dst = [0u8; 16];
    assert_eq!(
        copy_bgra_to_rgba_strided(&[0u8; 12], 2, 2, &mut dst, 2, 2, 2, false),
        Err(CopyPixelsError::SourceTooSmall)
    );
    assert_eq!(
        copy_bgra_to_rgba_strided(&[0u8; 16], 2, 2, &mut [0u8; 12], 2, 2, 2, false),
        Err(CopyPixelsError::DestinationTooSmall)
    );
}

#[test]
fn sanitize_cpu_surface_size_handles_zero_non_finite_and_clamping() {
    assert_eq!(
        sanitize_cpu_surface_size((0.0, 100.0), 2.0),
        ((2, 200), (1.0, 100.0), 2.0, true)
    );
    assert_eq!(sanitize_cpu_surface_size((f32::NAN, 100.0), 2.0).3, true);
    assert_eq!(
        sanitize_cpu_surface_size((360.0, 800.0), 3.0),
        ((1080, 2400), (360.0, 800.0), 3.0, false)
    );
    assert_eq!(
        sanitize_cpu_surface_size((50000.0, 50000.0), 2.0).0,
        (MAX_CPU_SURFACE_DIM, MAX_CPU_SURFACE_DIM)
    );
    assert_eq!(
        sanitize_cpu_surface_size((100.0, 50.0), 0.0),
        ((100, 50), (100.0, 50.0), 1.0, false)
    );
}
