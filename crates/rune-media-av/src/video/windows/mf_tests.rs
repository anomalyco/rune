use super::{
    Anchor, LayerColorSpace, MAX_MF_AUDIO_RATE, MAX_MF_TICKS, MAX_MF_VIDEO_DIM,
    MAX_MF_VIDEO_PIXELS, MIN_MF_AUDIO_RATE, MfColorAttrs, biplanar_luma_rows, clamp_aperture,
    even_layer_size, layer_input_space, layer_supports_picture, mf_picture_color,
    mf_picture_color_attrs, mf_wants_p010, normalize_mf_duration_ticks, nv12_luma_rows,
    par_display_width, seconds_to_mf_ticks, validate_mf_audio_rate, validate_mf_coded_size,
};
use crate::native_surface::{
    ByteFrame, ColorGamut, ColorInfo, Format, Matrix, Orient, Transfer, nv12_reference,
    p010_reference,
};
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
        // BT.2020 matrix tags (4 = 10-bit, 5 = 12-bit) map to Matrix::Bt2020.
        (None, Some(4), 2160, Format::Nv12Video, Matrix::Bt2020, LayerColorSpace::StudioG22Bt709),
        (None, Some(5), 2160, Format::Nv12Video, Matrix::Bt2020, LayerColorSpace::StudioG22Bt709),
        // Unknown matrix tags still fall back by height.
        (None, Some(99), 2160, Format::Nv12Video, Matrix::Bt709, LayerColorSpace::StudioG22Bt709),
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
fn mf_p010_hdr10_color_metadata_and_layer_eligibility() {
    // HDR10: limited-range P010, BT.2020 matrix + primaries, PQ (15), MaxCLL beats mastering peak.
    let hdr10 = MfColorAttrs {
        nominal_range: Some(2),
        yuv_matrix: Some(4),
        transfer: Some(15),
        primaries: Some(9),
        max_cll_nits: Some(1200),
        max_mastering_nits: Some(4000),
    };
    assert!(mf_wants_p010(hdr10, false));
    let (fmt, color, peak) = mf_picture_color_attrs(hdr10, true, 2160);
    assert_eq!(fmt, Format::P010Video);
    assert_eq!(
        color,
        ColorInfo { matrix: Matrix::Bt2020, transfer: Transfer::Pq, gamut: ColorGamut::Bt2020 }
    );
    assert_eq!(peak, Some(1200.0));
    assert!(!layer_supports_picture(fmt, color));

    // Zero/absent MaxCLL falls back to mastering display max luminance, clamped to 10,000 nits.
    let mastering_only = MfColorAttrs {
        nominal_range: Some(1),
        transfer: Some(15),
        max_cll_nits: Some(0),
        max_mastering_nits: Some(20_000),
        ..MfColorAttrs::default()
    };
    let (fmt, color, peak) = mf_picture_color_attrs(mastering_only, true, 1080);
    assert_eq!(fmt, Format::P010Full);
    assert_eq!(color.transfer, Transfer::Pq);
    assert_eq!(color.gamut, ColorGamut::Bt2020);
    assert_eq!(color.matrix, Matrix::Bt2020);
    assert_eq!(peak, Some(10_000.0));

    // HLG (16) and Display P3 (13) / DCI-P3 (11) map cleanly; SDR ignores luminance tags.
    let hlg = MfColorAttrs { transfer: Some(16), primaries: Some(9), ..MfColorAttrs::default() };
    assert!(mf_wants_p010(hlg, false));
    let (fmt, color, peak) = mf_picture_color_attrs(hlg, false, 1080);
    assert_eq!(fmt, Format::Nv12Video);
    assert_eq!(color.transfer, Transfer::Hlg);
    assert_eq!(color.gamut, ColorGamut::Bt2020);
    assert_eq!(peak, None);
    assert!(!layer_supports_picture(fmt, color));

    for p3 in [11, 13] {
        let attrs = MfColorAttrs {
            primaries: Some(p3),
            max_cll_nits: Some(1000),
            ..MfColorAttrs::default()
        };
        assert!(!mf_wants_p010(attrs, false));
        let (fmt, color, peak) = mf_picture_color_attrs(attrs, false, 1080);
        assert_eq!(color.gamut, ColorGamut::DisplayP3);
        assert_eq!(color.transfer, Transfer::Srgb);
        assert_eq!(peak, None);
        assert!(!layer_supports_picture(fmt, color));
    }

    // 8-bit SDR BT.709 stays on NV12 and remains eligible for the DComp overlay layer.
    let sdr = MfColorAttrs {
        nominal_range: Some(2),
        yuv_matrix: Some(1),
        transfer: Some(5),
        primaries: Some(2),
        ..MfColorAttrs::default()
    };
    assert!(!mf_wants_p010(sdr, false));
    assert!(mf_wants_p010(sdr, true));
    let (fmt, color, peak) = mf_picture_color_attrs(sdr, false, 1080);
    assert_eq!(fmt, Format::Nv12Video);
    assert_eq!(color, ColorInfo { matrix: Matrix::Bt709, transfer: Transfer::Srgb, gamut: ColorGamut::Srgb });
    assert_eq!(peak, None);
    assert!(layer_supports_picture(fmt, color));
    assert!(!layer_supports_picture(Format::P010Video, color));
    assert!(!layer_supports_picture(
        Format::Nv12Video,
        ColorInfo { matrix: Matrix::Bt2020, transfer: Transfer::Srgb, gamut: ColorGamut::Srgb }
    ));

    // P010 10-bit left-aligned (high-bit) normalization and CPU thumbnail conversion parity.
    let y10 = 512u16 << 6;
    let c10 = 512u16 << 6;
    for (p010_fmt, range) in [(Format::P010Video, Some(2)), (Format::P010Full, Some(1))] {
        let (fmt, color, _) = mf_picture_color_attrs(
            MfColorAttrs { nominal_range: range, yuv_matrix: Some(4), transfer: Some(15), primaries: Some(9), ..MfColorAttrs::default() },
            true,
            2160,
        );
        assert_eq!(fmt, p010_fmt);
        let lin = p010_reference(y10, c10, c10, fmt, color);
        assert!(lin[0] > 0.0 && lin[0].is_finite());
        let luma: Vec<u8> = [y10; 4].into_iter().flat_map(u16::to_le_bytes).collect();
        let chroma: Vec<u8> = [c10; 2].into_iter().flat_map(u16::to_le_bytes).collect();
        let frame = ByteFrame { width: 2, height: 2, format: fmt, color, planes: [luma, chroma] };
        let (w, h, rgba) = crate::video::nv12::byte_frame_to_rgba(&frame, Orient::UP).unwrap();
        assert_eq!((w, h, rgba.len()), (2, 2, 16));
        assert_eq!(rgba[3], 255);
    }
}

#[test]
fn mf_biplanar_luma_rows_validates_p010_two_byte_samples() {
    // 1920x1080 P010 needs pitch >= 3840 bytes and 3840 * 1080 * 3 / 2 bytes total.
    assert_eq!(
        biplanar_luma_rows(3840, 3840 * 1080 * 3 / 2, 1088, (0, 0, 1920, 1080), 2),
        Some(1080)
    );
    // Pitch sized for 8-bit NV12 (1920) is rejected for P010 (bpc = 2).
    assert_eq!(
        biplanar_luma_rows(1920, 3840 * 1080 * 3 / 2, 1080, (0, 0, 1920, 1080), 2),
        None
    );
    // Invalid bpc is rejected.
    assert_eq!(biplanar_luma_rows(3840, 3840 * 1080 * 3 / 2, 1080, (0, 0, 1920, 1080), 4), None);
}

#[cfg(all(target_os = "windows", feature = "windows-media"))]
#[test]
fn mf_ten_bit_native_profiles_detect_hevc_vp9_av1_and_p010() {
    use crate::video::windows::mf::is_ten_bit_native_profile;
    use crate::win_com::mf::{
        MFVideoFormat_AV1, MFVideoFormat_HEVC, MFVideoFormat_HEVC_ES, MFVideoFormat_NV12,
        MFVideoFormat_P010, MFVideoFormat_VP90,
    };
    assert!(is_ten_bit_native_profile(MFVideoFormat_P010, None));
    assert!(!is_ten_bit_native_profile(MFVideoFormat_NV12, Some(2)));
    assert!(!is_ten_bit_native_profile(MFVideoFormat_HEVC, Some(1))); // Main 8-bit
    assert!(is_ten_bit_native_profile(MFVideoFormat_HEVC, Some(2))); // Main10
    assert!(is_ten_bit_native_profile(MFVideoFormat_HEVC_ES, Some(2)));
    assert!(!is_ten_bit_native_profile(MFVideoFormat_VP90, Some(1))); // 420_8
    assert!(is_ten_bit_native_profile(MFVideoFormat_VP90, Some(2))); // 420_10
    assert!(!is_ten_bit_native_profile(MFVideoFormat_AV1, Some(1))); // Main_420_8
    assert!(is_ten_bit_native_profile(MFVideoFormat_AV1, Some(2))); // Main_420_10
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

#[test]
fn mf_coded_size_par_and_seek_ticks_reject_oversized_and_clamp_extreme_inputs() {
    assert_eq!(MAX_MF_VIDEO_DIM, 16_384);
    assert_eq!(MAX_MF_VIDEO_PIXELS, 67_108_864);

    for valid in [
        (2, 2),
        (1920, 1088),
        (7680, 4320),
        (8192, 8192),
        (MAX_MF_VIDEO_DIM, 4096),
        (4096, MAX_MF_VIDEO_DIM),
    ] {
        assert_eq!(validate_mf_coded_size(valid), Ok(()), "coded={valid:?}");
    }
    for too_small in [(0, 0), (0, 1080), (1920, 0), (1, 2), (2, 1)] {
        assert_eq!(
            validate_mf_coded_size(too_small).unwrap_err(),
            "video track has no size",
            "coded={too_small:?}"
        );
    }
    for oversized in [
        (MAX_MF_VIDEO_DIM + 1, 2),
        (2, MAX_MF_VIDEO_DIM + 1),
        (MAX_MF_VIDEO_DIM, MAX_MF_VIDEO_DIM),
        (MAX_MF_VIDEO_DIM, 4098),
        (8194, 8192),
        (u32::MAX, 2),
        (u32::MAX, u32::MAX),
    ] {
        assert!(validate_mf_coded_size(oversized).is_err(), "coded={oversized:?}");
    }

    assert_eq!(par_display_width(1920, None), 1920);
    assert_eq!(par_display_width(0, None), 1);
    assert_eq!(par_display_width(MAX_MF_VIDEO_DIM + 500, None), MAX_MF_VIDEO_DIM);
    assert_eq!(par_display_width(640, Some(1 << 32)), 640);
    assert_eq!(par_display_width(0, Some(1 << 32)), 1);
    assert_eq!(par_display_width(u32::MAX, Some(1 << 32)), MAX_MF_VIDEO_DIM);
    assert_eq!(par_display_width(640, Some(1)), 640);
    assert_eq!(par_display_width(640, Some(0)), 640);
    assert_eq!(par_display_width(720, Some((4 << 32) | 3)), 960);
    assert_eq!(par_display_width(1440, Some((4 << 32) | 3)), 1920);
    assert_eq!(par_display_width(1920, Some((1 << 32) | u64::from(u32::MAX))), 1);
    assert_eq!(
        par_display_width(1920, Some((u64::from(u32::MAX) << 32) | 1)),
        MAX_MF_VIDEO_DIM
    );

    for non_positive in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -0.0, -1.0, -1e30, 0.0] {
        assert_eq!(seconds_to_mf_ticks(non_positive), 0, "seconds={non_positive:?}");
    }
    assert_eq!(seconds_to_mf_ticks(0.25), 2_500_000);
    assert_eq!(seconds_to_mf_ticks(1.5), 15_000_000);
    assert_eq!(seconds_to_mf_ticks(900_000_000_000.0), 9_000_000_000_000_000_000);
    assert_eq!(seconds_to_mf_ticks(f64::INFINITY), 0);
    assert!(MAX_MF_TICKS < i64::MAX);
    for huge in [(i64::MAX as f64) / 10_000_000.0, 1e20, 1e30, 1e300, f64::MAX] {
        let ticks = seconds_to_mf_ticks(huge);
        assert_eq!(ticks, MAX_MF_TICKS, "seconds={huge:?}");
        assert!(ticks < i64::MAX, "seconds={huge:?}");
    }
}

#[cfg(all(target_os = "windows", feature = "windows-media"))]
#[test]
#[allow(unsafe_code)]
fn mf_buffer_lock_guard_unlocks_2d_and_1d_buffers_on_drop_and_unwind() {
    use super::super::mf::MfBufferLockGuard;
    use crate::win_com::mf::{IMF2DBuffer2, IMFMediaBuffer, MF2DBuffer_LockFlags};
    use crate::win_com::{ComInterface, DxWrapper, Guid, HResult, IUnknownVtbl};
    use core::ffi::c_void;
    use core::mem::{align_of, offset_of, size_of};
    use core::ptr;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[repr(C)]
    #[allow(dead_code)]
    struct FakeMediaBufferVtbl {
        base: IUnknownVtbl,
        lock: unsafe extern "system" fn(*mut c_void, *mut *mut u8, *mut u32, *mut u32) -> HResult,
        unlock: unsafe extern "system" fn(*mut c_void) -> HResult,
        _pad_5: usize,
        set_current_length: unsafe extern "system" fn(*mut c_void, u32) -> HResult,
        _pad_7: usize,
    }

    #[repr(C)]
    #[allow(dead_code)]
    struct Fake2DBuffer2Vtbl {
        base: IUnknownVtbl,
        _pad_3: usize,
        unlock_2d: unsafe extern "system" fn(*mut c_void) -> HResult,
        _pad_5_9: [usize; 5],
        lock_2d_size: unsafe extern "system" fn(
            *mut c_void,
            MF2DBuffer_LockFlags,
            *mut *mut u8,
            *mut i32,
            *mut *mut u8,
            *mut u32,
        ) -> HResult,
        _pad_11: usize,
    }

    #[repr(C)]
    #[allow(dead_code)]
    struct FakeObj<V> {
        vtbl: *const V,
        unlocks: *const AtomicUsize,
    }

    const _: () = {
        assert!(size_of::<FakeMediaBufferVtbl>() == size_of::<<IMFMediaBuffer as ComInterface>::Vtbl>());
        assert!(align_of::<FakeMediaBufferVtbl>() == align_of::<<IMFMediaBuffer as ComInterface>::Vtbl>());
        assert!(offset_of!(FakeMediaBufferVtbl, unlock) == 4 * size_of::<usize>());
        assert!(size_of::<Fake2DBuffer2Vtbl>() == size_of::<<IMF2DBuffer2 as ComInterface>::Vtbl>());
        assert!(align_of::<Fake2DBuffer2Vtbl>() == align_of::<<IMF2DBuffer2 as ComInterface>::Vtbl>());
        assert!(offset_of!(Fake2DBuffer2Vtbl, unlock_2d) == 4 * size_of::<usize>());
    };

    unsafe extern "system" fn qi(_: *mut c_void, _: *const Guid, ppv: *mut *mut c_void) -> HResult {
        if !ppv.is_null() {
            // SAFETY: Caller supplies a writable out-pointer per COM `QueryInterface` rules.
            unsafe { ppv.write(ptr::null_mut()) };
        }
        HResult::E_NOINTERFACE
    }
    unsafe extern "system" fn add_ref(_: *mut c_void) -> u32 { 1 }
    unsafe extern "system" fn release(_: *mut c_void) -> u32 { 1 }
    unsafe extern "system" fn lock_1d(
        _: *mut c_void,
        _: *mut *mut u8,
        _: *mut u32,
        _: *mut u32,
    ) -> HResult {
        HResult::E_NOTIMPL
    }
    unsafe extern "system" fn set_current_length(_: *mut c_void, _: u32) -> HResult {
        HResult::E_NOTIMPL
    }
    unsafe extern "system" fn lock_2d_size(
        _: *mut c_void,
        _: MF2DBuffer_LockFlags,
        _: *mut *mut u8,
        _: *mut i32,
        _: *mut *mut u8,
        _: *mut u32,
    ) -> HResult {
        HResult::E_NOTIMPL
    }
    unsafe extern "system" fn unlock_1d(this: *mut c_void) -> HResult {
        // SAFETY: `this` points to a live `FakeObj<FakeMediaBufferVtbl>` for the guard's lifetime.
        let obj = unsafe { &*this.cast::<FakeObj<FakeMediaBufferVtbl>>().cast_const() };
        // SAFETY: `obj.unlocks` references a live `AtomicUsize` outliving `obj`.
        unsafe { &*obj.unlocks }.fetch_add(1, Ordering::SeqCst);
        HResult::S_OK
    }
    unsafe extern "system" fn unlock_2d(this: *mut c_void) -> HResult {
        // SAFETY: `this` points to a live `FakeObj<Fake2DBuffer2Vtbl>` for the guard's lifetime.
        let obj = unsafe { &*this.cast::<FakeObj<Fake2DBuffer2Vtbl>>().cast_const() };
        // SAFETY: `obj.unlocks` references a live `AtomicUsize` outliving `obj`.
        unsafe { &*obj.unlocks }.fetch_add(1, Ordering::SeqCst);
        HResult::S_OK
    }

    const BASE_VTBL: IUnknownVtbl = IUnknownVtbl {
        QueryInterface: qi,
        AddRef: add_ref,
        Release: release,
    };
    static ONE_D_VTBL: FakeMediaBufferVtbl = FakeMediaBufferVtbl {
        base: BASE_VTBL,
        lock: lock_1d,
        unlock: unlock_1d,
        _pad_5: 0,
        set_current_length,
        _pad_7: 0,
    };
    static TWO_D_VTBL: Fake2DBuffer2Vtbl = Fake2DBuffer2Vtbl {
        base: BASE_VTBL,
        _pad_3: 0,
        unlock_2d,
        _pad_5_9: [0; 5],
        lock_2d_size,
        _pad_11: 0,
    };

    let unlocks_1d = AtomicUsize::new(0);
    let obj_1d = FakeObj { vtbl: &ONE_D_VTBL, unlocks: ptr::from_ref(&unlocks_1d) };
    let raw_1d: *mut c_void = ptr::from_ref(&obj_1d).cast_mut().cast();
    // SAFETY: `raw_1d` points to a live `#[repr(C)]` object whose vtable matches `IMFMediaBuffer`'s
    // COM ABI layout and outlives `buf_1d`.
    let buf_1d = unsafe { IMFMediaBuffer::from_raw_borrowed(&raw_1d) }.expect("non-null 1D fake");

    let unlocks_2d = AtomicUsize::new(0);
    let obj_2d = FakeObj { vtbl: &TWO_D_VTBL, unlocks: ptr::from_ref(&unlocks_2d) };
    let raw_2d: *mut c_void = ptr::from_ref(&obj_2d).cast_mut().cast();
    // SAFETY: `raw_2d` points to a live `#[repr(C)]` object whose vtable matches `IMF2DBuffer2`'s
    // COM ABI layout and outlives `buf_2d`.
    let buf_2d = unsafe { IMF2DBuffer2::from_raw_borrowed(&raw_2d) }.expect("non-null 2D fake");

    let guard_1d = MfBufferLockGuard::OneD(buf_1d);
    assert_eq!(unlocks_1d.load(Ordering::SeqCst), 0);
    drop(guard_1d);
    assert_eq!(unlocks_1d.load(Ordering::SeqCst), 1);

    let unwind_1d = catch_unwind(AssertUnwindSafe(|| {
        let _guard = MfBufferLockGuard::OneD(buf_1d);
        panic!("simulated unwind holding 1D MF buffer lock");
    }));
    assert!(unwind_1d.is_err());
    assert_eq!(unlocks_1d.load(Ordering::SeqCst), 2);
    assert_eq!(unlocks_2d.load(Ordering::SeqCst), 0);

    let guard_2d = MfBufferLockGuard::TwoD(buf_2d);
    assert_eq!(unlocks_2d.load(Ordering::SeqCst), 0);
    drop(guard_2d);
    assert_eq!(unlocks_2d.load(Ordering::SeqCst), 1);

    let unwind_2d = catch_unwind(AssertUnwindSafe(|| {
        let _guard = MfBufferLockGuard::TwoD(buf_2d);
        panic!("simulated unwind holding 2D MF buffer lock");
    }));
    assert!(unwind_2d.is_err());
    assert_eq!(unlocks_2d.load(Ordering::SeqCst), 2);
    assert_eq!(unlocks_1d.load(Ordering::SeqCst), 2);
}

#[test]
fn mf_audio_rate_duration_ticks_and_even_layer_size_bounds() {
    assert_eq!(MIN_MF_AUDIO_RATE, 8_000);
    assert_eq!(MAX_MF_AUDIO_RATE, 384_000);
    for rate in [MIN_MF_AUDIO_RATE, 44_100, 48_000, MAX_MF_AUDIO_RATE] {
        assert_eq!(validate_mf_audio_rate(rate), Ok(()), "rate={rate}");
    }
    for rate in [0, 1, MIN_MF_AUDIO_RATE - 1, MAX_MF_AUDIO_RATE + 1, u32::MAX] {
        assert!(validate_mf_audio_rate(rate).is_err(), "rate={rate}");
    }

    assert_eq!(normalize_mf_duration_ticks(0), 0.0);
    assert_eq!(normalize_mf_duration_ticks(10_000_000), 1.0);
    assert_eq!(normalize_mf_duration_ticks(25_000_000), 2.5);
    let max_secs = normalize_mf_duration_ticks(MAX_MF_TICKS as u64);
    assert!(max_secs.is_finite() && max_secs > 0.0);
    assert_eq!(normalize_mf_duration_ticks(MAX_MF_TICKS as u64 + 1), 0.0);
    assert_eq!(normalize_mf_duration_ticks(i64::MAX as u64), 0.0);
    assert_eq!(normalize_mf_duration_ticks(u64::MAX), 0.0);

    assert_eq!(even_layer_size((0, 1)), (2, 2));
    assert_eq!(even_layer_size((2, 3)), (2, 4));
    assert_eq!(even_layer_size((1920, 1081)), (1920, 1082));
    assert_eq!(
        even_layer_size((MAX_MF_VIDEO_DIM - 1, MAX_MF_VIDEO_DIM)),
        (MAX_MF_VIDEO_DIM, MAX_MF_VIDEO_DIM)
    );
    assert_eq!(
        even_layer_size((MAX_MF_VIDEO_DIM + 1, u32::MAX)),
        (MAX_MF_VIDEO_DIM, MAX_MF_VIDEO_DIM)
    );
}

#[cfg(all(target_os = "windows", feature = "windows-media"))]
#[test]
#[allow(unsafe_code)]
fn mf_refresh_sound_tracks_16khz_mono_aac_lc_format_change() {
    use super::super::mf::{self, Decode, MfBufferLockGuard, Sound, Target};
    use super::super::still::ComGuard;
    use super::super::super::{Kind, MediaStream};
    use crate::win_com::mf::{
        MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED, MF_SOURCE_READERF_ENDOFSTREAM,
    };
    use std::sync::Arc;

    fn mp4_box(tag: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(8 + body.len());
        out.extend_from_slice(&((8 + body.len()) as u32).to_be_bytes());
        out.extend_from_slice(tag);
        out.extend_from_slice(body);
        out
    }
    fn full_box(tag: &[u8; 4], ver_flags: u32, body: &[u8]) -> Vec<u8> {
        let mut buf = Vec::with_capacity(4 + body.len());
        buf.extend_from_slice(&ver_flags.to_be_bytes());
        buf.extend_from_slice(body);
        mp4_box(tag, &buf)
    }
    fn aac_lc_16k_mono_mp4(frames: u32) -> Vec<u8> {
        // Silent mono AAC-LC raw_data_block: ID_SCE(0), tag(0), global_gain(0),
        // ics_info(long, max_sfb=0, no predictor), no pulse/tns/gain, ID_END(7).
        const FRAME: [u8; 4] = [0x00, 0x00, 0x00, 0x07];
        const RATE: u32 = 16_000;
        let dur = frames * 1024;
        let unity: [u8; 36] = {
            let mut m = [0u8; 36];
            m[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
            m[16..20].copy_from_slice(&0x0001_0000u32.to_be_bytes());
            m[32..36].copy_from_slice(&0x4000_0000u32.to_be_bytes());
            m
        };
        let ftyp = mp4_box(b"ftyp", b"isom\0\0\x02\0isomiso2mp41");
        let mut mvhd_b = vec![0u8; 8];
        mvhd_b.extend_from_slice(&RATE.to_be_bytes());
        mvhd_b.extend_from_slice(&dur.to_be_bytes());
        mvhd_b.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        mvhd_b.extend_from_slice(&0x0100u16.to_be_bytes());
        mvhd_b.extend_from_slice(&[0u8; 10]);
        mvhd_b.extend_from_slice(&unity);
        mvhd_b.extend_from_slice(&[0u8; 24]);
        mvhd_b.extend_from_slice(&2u32.to_be_bytes());
        let mut tkhd_b = vec![0u8; 8];
        tkhd_b.extend_from_slice(&1u32.to_be_bytes());
        tkhd_b.extend_from_slice(&0u32.to_be_bytes());
        tkhd_b.extend_from_slice(&dur.to_be_bytes());
        tkhd_b.extend_from_slice(&[0u8; 12]);
        tkhd_b.extend_from_slice(&0x0100u16.to_be_bytes());
        tkhd_b.extend_from_slice(&0u16.to_be_bytes());
        tkhd_b.extend_from_slice(&unity);
        tkhd_b.extend_from_slice(&[0u8; 8]);
        let mut mdhd_b = vec![0u8; 8];
        mdhd_b.extend_from_slice(&RATE.to_be_bytes());
        mdhd_b.extend_from_slice(&dur.to_be_bytes());
        mdhd_b.extend_from_slice(&[0x55, 0xC4, 0, 0]);
        let mut hdlr_b = vec![0u8; 4];
        hdlr_b.extend_from_slice(b"soun");
        hdlr_b.extend_from_slice(&[0u8; 12]);
        hdlr_b.extend_from_slice(b"SoundHandler\0");
        let mut dref_b = 1u32.to_be_bytes().to_vec();
        dref_b.extend_from_slice(&full_box(b"url ", 1, &[]));
        // ESDS with 2-byte AudioSpecificConfig [0x14, 0x08] (AAC-LC, 16 kHz, mono).
        let esds = full_box(
            b"esds",
            0,
            &[
                0x03, 0x19, 0x00, 0x01, 0x00, 0x04, 0x11, 0x40, 0x15, 0x00, 0x03, 0x00, 0x00,
                0x00, 0x7D, 0x00, 0x00, 0x00, 0x3E, 0x80, 0x05, 0x02, 0x14, 0x08, 0x06, 0x01,
                0x02,
            ],
        );
        let mut mp4a_b = vec![0u8; 6];
        mp4a_b.extend_from_slice(&1u16.to_be_bytes());
        mp4a_b.extend_from_slice(&[0u8; 8]);
        mp4a_b.extend_from_slice(&1u16.to_be_bytes());
        mp4a_b.extend_from_slice(&16u16.to_be_bytes());
        mp4a_b.extend_from_slice(&0u32.to_be_bytes());
        mp4a_b.extend_from_slice(&(RATE << 16).to_be_bytes());
        mp4a_b.extend_from_slice(&esds);
        let mut stsd_b = 1u32.to_be_bytes().to_vec();
        stsd_b.extend_from_slice(&mp4_box(b"mp4a", &mp4a_b));
        let stts = full_box(b"stts", 0, &[1u32.to_be_bytes(), frames.to_be_bytes(), 1024u32.to_be_bytes()].concat());
        let stsc = full_box(b"stsc", 0, &[1u32.to_be_bytes(), 1u32.to_be_bytes(), frames.to_be_bytes(), 1u32.to_be_bytes()].concat());
        let stsz = full_box(b"stsz", 0, &[(FRAME.len() as u32).to_be_bytes(), frames.to_be_bytes()].concat());
        let stco = full_box(b"stco", 0, &[1u32.to_be_bytes(), 0u32.to_be_bytes()].concat());
        let stbl = mp4_box(b"stbl", &[full_box(b"stsd", 0, &stsd_b), stts, stsc, stsz, stco].concat());
        let minf = mp4_box(b"minf", &[full_box(b"smhd", 0, &[0u8; 4]), mp4_box(b"dinf", &full_box(b"dref", 0, &dref_b)), stbl].concat());
        let mdia = mp4_box(b"mdia", &[full_box(b"mdhd", 0, &mdhd_b), full_box(b"hdlr", 0, &hdlr_b), minf].concat());
        let trak = mp4_box(b"trak", &[full_box(b"tkhd", 3, &tkhd_b), mdia].concat());
        let mut moov = mp4_box(b"moov", &[full_box(b"mvhd", 0, &mvhd_b), trak].concat());
        let mdat_off = (ftyp.len() + moov.len() + 8) as u32;
        let tail = moov.len() - 4;
        moov[tail..].copy_from_slice(&mdat_off.to_be_bytes());
        let mut mdat_b = Vec::with_capacity(frames as usize * FRAME.len());
        for _ in 0..frames {
            mdat_b.extend_from_slice(&FRAME);
        }
        [ftyp, moov, mp4_box(b"mdat", &mdat_b)].concat()
    }

    let _com = ComGuard::init_mta().expect("MTA COM");
    let lib = mf::library().expect("Media Foundation library");
    let stream = MediaStream::from_bytes(Arc::from(aac_lc_16k_mono_mp4(4).into_boxed_slice()), "audio/mp4", "mp4");
    let source = lib.resolve(&Target::Stream { stream, ext: "mp4".into() }).expect("resolve AAC MP4");
    let mut opened = mf::open(lib, source, Kind::Audio, Decode::Cpu, true).expect("open AAC MP4");
    let audio = opened.audio.expect("audio stream index");
    let initial = opened.sound.expect("initial tentative sound format");
    assert!((1..=8).contains(&initial.channels), "initial={initial:?}");
    assert_eq!(mf::refresh_sound(&opened.reader, audio, 0).expect("no-op refresh"), None);

    let mut refreshed = None;
    let mut first_len = None;
    for _ in 0..16 {
        let read = mf::read(&mut opened.reader, audio).expect("read audio sample");
        assert_eq!(read.stream, audio);
        if read.flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 != 0 {
            refreshed = mf::refresh_sound(&opened.reader, audio, read.flags).expect("refresh sound");
        }
        if let Some(sample) = read.sample {
            // SAFETY: `sample` is a live decoded audio sample returned by `ReadSample`.
            let buf = unsafe { sample.ConvertToContiguousBuffer() }.expect("contiguous buffer");
            let (mut ptr, mut len) = (std::ptr::null_mut(), 0u32);
            // SAFETY: locking `buf` exclusively to inspect its byte length; unlocked by guard.
            unsafe { buf.Lock(&mut ptr, None, Some(&mut len)) }.expect("lock buffer");
            let _lock = MfBufferLockGuard::OneD(&buf);
            first_len = Some(len);
            break;
        }
        if read.flags & MF_SOURCE_READERF_ENDOFSTREAM.0 != 0 {
            break;
        }
    }
    assert_eq!(
        refreshed,
        Some(Sound { channels: 1, rate: 16_000 }),
        "expected CURRENTMEDIATYPECHANGED on packet 0 (initial={initial:?})"
    );
    assert_eq!(first_len, Some(1024 * 4));
    assert_eq!(mf::refresh_sound(&opened.reader, audio, 0).expect("no-op refresh after change"), None);
    mf::deselect_stream(&mut opened.reader, audio);
    // SAFETY: `raw()` is a live source reader on this thread.
    assert!(!unsafe { opened.reader.raw().GetStreamSelection(audio) }.expect("stream selection"));
}
