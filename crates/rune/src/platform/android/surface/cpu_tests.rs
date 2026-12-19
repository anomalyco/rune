#![allow(unsafe_code)]

use std::mem::MaybeUninit;

use super::{
    CopyPixelsError, MAX_CPU_SURFACE_DIM, WINDOW_FORMAT_RGBA_8888, WINDOW_FORMAT_RGBX_8888,
    copy_bgra_to_rgba_strided, sanitize_cpu_surface_size, validate_buffer_layout,
    validate_buffer_layout_with_limit,
};

fn filled<const N: usize>(value: u8) -> [MaybeUninit<u8>; N] {
    [MaybeUninit::new(value); N]
}

/// Reads every byte from a slice whose elements are already initialized.
///
/// # Safety
/// Every element of `slice` must have been initialized prior to calling.
unsafe fn read_init(slice: &[MaybeUninit<u8>]) -> Vec<u8> {
    slice
        .iter()
        .map(|b| {
            // SAFETY: caller guarantees every element in `slice` is initialized.
            unsafe { b.assume_init() }
        })
        .collect()
}

#[test]
fn copies_and_swizzles_tightly_packed_bgra_to_rgba() {
    // Two pixels in BGRA: (B=10, G=20, R=30, A=40), (B=1, G=2, R=3, A=200)
    let src = [10u8, 20, 30, 40, 1, 2, 3, 200];
    let mut dst = filled::<8>(0xAA);
    assert_eq!(
        copy_bgra_to_rgba_strided(&src, 2, 1, &mut dst, 2, 1, 2, false),
        Ok((2, 1))
    );
    // SAFETY: `dst` started initialized via `filled` and only received initialized writes.
    let got = unsafe { read_init(&dst) };
    assert_eq!(got, [30, 20, 10, 40, 3, 2, 1, 200]);

    let mut opaque_dst = filled::<8>(0xAA);
    assert_eq!(
        copy_bgra_to_rgba_strided(&src, 2, 1, &mut opaque_dst, 2, 1, 2, true),
        Ok((2, 1))
    );
    // SAFETY: `opaque_dst` started initialized via `filled` and only received initialized writes.
    let got_opaque = unsafe { read_init(&opaque_dst) };
    assert_eq!(got_opaque, [30, 20, 10, 0xff, 3, 2, 1, 0xff]);
}

#[test]
fn copies_with_stride_greater_than_width_without_touching_padding() {
    // 2x2 source BGRA -> 2x2 dest with stride 4 pixels (16 bytes/row).
    let src = [
        // Row 0
        1, 2, 3, 4, 5, 6, 7, 8, // Row 1
        9, 10, 11, 12, 13, 14, 15, 16,
    ];
    let mut dst = filled::<32>(0xCC);
    assert_eq!(
        copy_bgra_to_rgba_strided(&src, 2, 2, &mut dst, 2, 2, 4, false),
        Ok((2, 2))
    );
    // SAFETY: `dst` started initialized via `filled` and only received initialized writes.
    let got = unsafe { read_init(&dst) };
    assert_eq!(&got[0..8], &[3, 2, 1, 4, 7, 6, 5, 8]);
    assert_eq!(&got[8..16], &[0xCC; 8]);
    assert_eq!(&got[16..24], &[11, 10, 9, 12, 15, 14, 13, 16]);
    assert_eq!(&got[24..32], &[0xCC; 8]);
}

#[test]
fn writes_into_uninitialized_buffer_without_reading_padding() {
    // 1x1 src -> 2x2 dst with stride 3; padding bytes stay uninitialized and are never read.
    let src = [10u8, 20, 30, 128];
    let mut dst = [MaybeUninit::<u8>::uninit(); 24];
    assert_eq!(
        copy_bgra_to_rgba_strided(&src, 1, 1, &mut dst, 2, 2, 3, false),
        Ok((1, 1))
    );
    // SAFETY: row 0 bytes `0..8` were written by `copy_bgra_to_rgba_strided` (1 pixel + fill).
    let row0 = unsafe { read_init(&dst[0..8]) };
    // SAFETY: row 1 bytes `12..20` were written by `copy_bgra_to_rgba_strided` (2-pixel fill).
    let row1 = unsafe { read_init(&dst[12..20]) };
    assert_eq!(row0, [30, 20, 10, 128, 0, 0, 0, 0]);
    assert_eq!(row1, [0, 0, 0, 0, 0, 0, 0, 0]);
}

#[test]
fn clamps_when_dest_is_smaller_and_fills_uncovered_when_dest_is_larger() {
    let src = [
        1, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 255, 10, 11, 12, 255, 13, 14, 15, 255, 16, 17, 18, 255,
    ];
    let mut small = filled::<4>(0xEE);
    assert_eq!(
        copy_bgra_to_rgba_strided(&src, 3, 2, &mut small, 1, 1, 1, false),
        Ok((1, 1))
    );
    // SAFETY: `small` started initialized via `filled` and only received initialized writes.
    let got_small = unsafe { read_init(&small) };
    assert_eq!(got_small, [3, 2, 1, 255]);

    // 1x1 src -> 2x2 dst with stride 3 (padding stays 0x77, uncovered pixels cleared opaque black).
    let tiny = [10u8, 20, 30, 128];
    let mut big = filled::<24>(0x77);
    assert_eq!(
        copy_bgra_to_rgba_strided(&tiny, 1, 1, &mut big, 2, 2, 3, true),
        Ok((1, 1))
    );
    // SAFETY: `big` started initialized via `filled` and only received initialized writes.
    let got_big = unsafe { read_init(&big) };
    assert_eq!(&got_big[0..4], &[30, 20, 10, 0xff]);
    assert_eq!(&got_big[4..8], &[0, 0, 0, 0xff]);
    assert_eq!(&got_big[8..12], &[0x77; 4]);
    assert_eq!(&got_big[12..20], &[0, 0, 0, 0xff, 0, 0, 0, 0xff]);
    assert_eq!(&got_big[20..24], &[0x77; 4]);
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

    let mut dst = [MaybeUninit::uninit(); 16];
    assert_eq!(
        copy_bgra_to_rgba_strided(&[0u8; 12], 2, 2, &mut dst, 2, 2, 2, false),
        Err(CopyPixelsError::SourceTooSmall)
    );
    assert_eq!(
        copy_bgra_to_rgba_strided(
            &[0u8; 16],
            2,
            2,
            &mut [MaybeUninit::uninit(); 12],
            2,
            2,
            2,
            false,
        ),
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
