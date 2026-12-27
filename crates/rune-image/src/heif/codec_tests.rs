use std::mem::MaybeUninit;
use std::ptr;

use super::copy_strided_plane_ptr;
use crate::ImageLimits;
use crate::heif::HeifError;

/// Builds a strided backing buffer where only each row's active bytes are initialized and all
/// inter-row and trailing stride padding bytes remain `MaybeUninit::uninit()`.
fn strided_uninit_plane(rows: &[&[u8]], stride: usize) -> Vec<MaybeUninit<u8>> {
    let mut buf = vec![MaybeUninit::<u8>::uninit(); rows.len() * stride];
    for (y, row) in rows.iter().enumerate() {
        assert!(row.len() <= stride);
        let start = y * stride;
        for (x, &byte) in row.iter().enumerate() {
            buf[start + x].write(byte);
        }
    }
    buf
}

#[test]
fn copy_strided_plane_ptr_skips_uninitialized_inter_row_padding() {
    let limits = ImageLimits::new();

    // 3x2 RGB8 (row_bytes = 9) with 16-byte aligned stride -> 7 uninit bytes between rows.
    let rgb_buf = strided_uninit_plane(
        &[
            &[1, 2, 3, 4, 5, 6, 7, 8, 9],
            &[10, 11, 12, 13, 14, 15, 16, 17, 18],
        ],
        16,
    );
    // SAFETY: Each row `0..2` has 9 initialized bytes at `stride = 16`.
    let rgb = unsafe {
        copy_strided_plane_ptr(rgb_buf.as_ptr().cast::<u8>(), 3, 2, 16, false, false, limits)
    }
    .unwrap();
    assert_eq!(
        rgb,
        vec![
            1, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 255,
            10, 11, 12, 255, 13, 14, 15, 255, 16, 17, 18, 255,
        ]
    );

    // 2x2 RGBA8 (row_bytes = 8) with 16-byte stride -> 8 uninit bytes between rows.
    let rgba_buf = strided_uninit_plane(
        &[
            &[10, 20, 30, 255, 40, 50, 60, 128],
            &[70, 80, 90, 64, 100, 110, 120, 0],
        ],
        16,
    );
    // SAFETY: Each row `0..2` has 8 initialized bytes at `stride = 16`.
    let rgba = unsafe {
        copy_strided_plane_ptr(rgba_buf.as_ptr().cast::<u8>(), 2, 2, 16, true, false, limits)
    }
    .unwrap();
    assert_eq!(
        rgba,
        vec![
            10, 20, 30, 255, 40, 50, 60, 128,
            70, 80, 90, 64, 100, 110, 120, 0,
        ]
    );

    // Premultiplied 2x2 RGBA8 with uninit inter-row padding unpremultiplies cleanly.
    let premul_buf = strided_uninit_plane(
        &[
            &[64, 32, 0, 128, 99, 88, 77, 0],
            &[200, 150, 100, 255, 255, 255, 255, 128],
        ],
        12,
    );
    // SAFETY: Each row `0..2` has 8 initialized bytes at `stride = 12`.
    let straight = unsafe {
        copy_strided_plane_ptr(premul_buf.as_ptr().cast::<u8>(), 2, 2, 12, true, true, limits)
    }
    .unwrap();
    assert_eq!(&straight[0..4], &[128, 64, 0, 128]);
    assert_eq!(&straight[4..8], &[0, 0, 0, 0]);
    assert_eq!(&straight[8..12], &[200, 150, 100, 255]);
    assert_eq!(&straight[12..16], &[255, 255, 255, 128]);

    // Single-row RGB8 with trailing uninit padding.
    let one_row = strided_uninit_plane(&[&[21, 22, 23]], 16);
    // SAFETY: Row 0 has 3 initialized bytes at `stride = 16`.
    let single = unsafe {
        copy_strided_plane_ptr(one_row.as_ptr().cast::<u8>(), 1, 1, 16, false, false, limits)
    }
    .unwrap();
    assert_eq!(single, vec![21, 22, 23, 255]);
}

#[test]
fn copy_strided_plane_ptr_rejects_null_invalid_stride_address_wrap_and_over_budget() {
    let limits = ImageLimits::new();
    let dummy = [0u8; 32];

    // SAFETY: All calls below fail pre-slice validation before reading through the pointer.
    unsafe {
        assert!(matches!(
            copy_strided_plane_ptr(ptr::null(), 2, 2, 8, true, false, limits),
            Err(HeifError::DecodeFailed(_))
        ));
        assert!(matches!(
            copy_strided_plane_ptr(dummy.as_ptr(), 2, 2, 7, true, false, limits),
            Err(HeifError::InvalidInput(_))
        ));
        assert!(matches!(
            copy_strided_plane_ptr(dummy.as_ptr(), 1, 2, isize::MAX as usize, true, false, limits),
            Err(HeifError::InvalidInput(_))
        ));
        assert!(matches!(
            copy_strided_plane_ptr(
                dummy.as_ptr(),
                1,
                1,
                (isize::MAX as usize) + 1,
                true,
                false,
                limits,
            ),
            Err(HeifError::InvalidInput(_))
        ));
        let wrapping_ptr = ptr::without_provenance::<u8>(usize::MAX - 4);
        assert!(matches!(
            copy_strided_plane_ptr(wrapping_ptr, 2, 2, 8, true, false, limits),
            Err(HeifError::InvalidInput(_))
        ));
        let tiny = ImageLimits::new().with_max_side(1);
        assert_eq!(
            copy_strided_plane_ptr(dummy.as_ptr(), 2, 2, 8, true, false, tiny),
            Err(HeifError::OverBudget { width: 2, height: 2 })
        );
    }
}
