#[cfg(target_os = "windows")]
use super::windows::format as win_format;
#[cfg(not(target_os = "windows"))]
use super::win_format;

use super::{ColorInfo, Format, Transfer};
use win_format::{
    DXGI_FMT_AYUV, DXGI_FMT_B8G8R8A8_UNORM, DXGI_FMT_NV12, DXGI_FMT_P010,
    DXGI_FMT_R16G16B16A16_FLOAT, DXGI_FMT_Y410,
    D3D12_RES_FLAG_ALLOW_CROSS_ADAPTER, D3D12_RES_FLAG_ALLOW_DEPTH_STENCIL,
    D3D12_RES_FLAG_DENY_SHADER_RESOURCE, D3D12_TEX_LAYOUT_UNKNOWN, MAX_SHARED_DIM,
    copy_plane_formats, d3d11_mip0_subresource, default_color, dxgi_format_label,
    expected_dxgi_format, format_from_dxgi, is_direct_sample_eligible, is_valid_win_handle_raw,
    supports_direct_sample_format, validate_crop_rect, validate_dimensions,
    validate_nt_handle_texture, validate_shared_resource_desc, validate_source_desc,
    with_full_range,
};

#[test]
fn dxgi_format_roundtrip_and_rejection() {
    assert_eq!(format_from_dxgi(DXGI_FMT_B8G8R8A8_UNORM), Ok(Format::Bgra));
    assert_eq!(format_from_dxgi(DXGI_FMT_R16G16B16A16_FLOAT), Ok(Format::Rgba16Float));
    assert_eq!(format_from_dxgi(DXGI_FMT_AYUV), Ok(Format::AyuvVideo));
    assert_eq!(format_from_dxgi(DXGI_FMT_Y410), Ok(Format::Y410Video));
    assert_eq!(format_from_dxgi(DXGI_FMT_NV12), Ok(Format::Nv12Video));
    assert_eq!(format_from_dxgi(DXGI_FMT_P010), Ok(Format::P010Video));

    assert_eq!(expected_dxgi_format(Format::Bgra), DXGI_FMT_B8G8R8A8_UNORM);
    assert_eq!(expected_dxgi_format(Format::Rgba16Float), DXGI_FMT_R16G16B16A16_FLOAT);
    assert_eq!(expected_dxgi_format(Format::Nv12Video), DXGI_FMT_NV12);
    assert_eq!(expected_dxgi_format(Format::Nv12Full), DXGI_FMT_NV12);
    assert_eq!(expected_dxgi_format(Format::P010Video), DXGI_FMT_P010);
    assert_eq!(expected_dxgi_format(Format::P010Full), DXGI_FMT_P010);
    assert_eq!(expected_dxgi_format(Format::AyuvVideo), DXGI_FMT_AYUV);
    assert_eq!(expected_dxgi_format(Format::AyuvFull), DXGI_FMT_AYUV);
    assert_eq!(expected_dxgi_format(Format::Y410Video), DXGI_FMT_Y410);
    assert_eq!(expected_dxgi_format(Format::Y410Full), DXGI_FMT_Y410);

    assert_eq!(dxgi_format_label(Format::Bgra), "BGRA8");
    assert_eq!(dxgi_format_label(Format::Rgba16Float), "RGBA16F");
    assert_eq!(dxgi_format_label(Format::Nv12Video), "NV12");
    assert_eq!(dxgi_format_label(Format::Nv12Full), "NV12");
    assert_eq!(dxgi_format_label(Format::P010Video), "P010");
    assert_eq!(dxgi_format_label(Format::P010Full), "P010");
    assert_eq!(dxgi_format_label(Format::AyuvVideo), "AYUV");
    assert_eq!(dxgi_format_label(Format::AyuvFull), "AYUV");
    assert_eq!(dxgi_format_label(Format::Y410Video), "Y410");
    assert_eq!(dxgi_format_label(Format::Y410Full), "Y410");

    for bad in [0, 28, 61, 105, -1] {
        let err = format_from_dxgi(bad).unwrap_err();
        assert!(err.contains("unsupported DXGI format"), "{bad}: {err}");
    }
}

#[test]
fn range_toggle_default_color_and_plane_copy_targets() {
    assert_eq!(with_full_range(Format::Bgra, true), Format::Bgra);
    assert_eq!(with_full_range(Format::Rgba16Float, true), Format::Rgba16Float);
    assert_eq!(with_full_range(Format::Nv12Video, true), Format::Nv12Full);
    assert_eq!(with_full_range(Format::Nv12Full, false), Format::Nv12Video);
    assert_eq!(with_full_range(Format::P010Video, true), Format::P010Full);
    assert_eq!(with_full_range(Format::P010Full, false), Format::P010Video);
    assert_eq!(with_full_range(Format::AyuvVideo, true), Format::AyuvFull);
    assert_eq!(with_full_range(Format::AyuvFull, false), Format::AyuvVideo);
    assert_eq!(with_full_range(Format::Y410Video, true), Format::Y410Full);
    assert_eq!(with_full_range(Format::Y410Full, false), Format::Y410Video);

    assert_eq!(default_color(Format::Bgra), ColorInfo::default());
    assert_eq!(default_color(Format::Rgba16Float).transfer, Transfer::Linear);
    for yuv in [
        Format::Nv12Video,
        Format::Nv12Full,
        Format::P010Video,
        Format::P010Full,
        Format::AyuvVideo,
        Format::AyuvFull,
        Format::Y410Video,
        Format::Y410Full,
    ] {
        assert_eq!(default_color(yuv).transfer, Transfer::Bt709);
    }

    assert_eq!(
        copy_plane_formats(Format::Bgra),
        ([rune_gpu::TextureFormat::Bgra8Unorm, rune_gpu::TextureFormat::Bgra8Unorm], false)
    );
    assert_eq!(
        copy_plane_formats(Format::Rgba16Float),
        ([rune_gpu::TextureFormat::Rgba16Float, rune_gpu::TextureFormat::Rgba16Float], false)
    );
    assert_eq!(
        copy_plane_formats(Format::Nv12Video),
        ([rune_gpu::TextureFormat::R8Unorm, rune_gpu::TextureFormat::Rg8Unorm], true)
    );
    assert_eq!(
        copy_plane_formats(Format::P010Full),
        ([rune_gpu::TextureFormat::R16Unorm, rune_gpu::TextureFormat::Rg16Unorm], true)
    );
    assert_eq!(
        copy_plane_formats(Format::AyuvVideo),
        ([rune_gpu::TextureFormat::AYUV, rune_gpu::TextureFormat::AYUV], false)
    );
    assert_eq!(
        copy_plane_formats(Format::Y410Full),
        ([rune_gpu::TextureFormat::Y410, rune_gpu::TextureFormat::Y410], false)
    );
}

#[test]
fn dimension_crop_and_handle_validation() {
    assert!(validate_dimensions([1, 1], Format::Bgra).is_ok());
    assert!(validate_dimensions([5, 3], Format::Rgba16Float).is_ok());
    assert!(validate_dimensions([6, 5], Format::AyuvVideo).is_ok());
    assert!(validate_dimensions([5, 3], Format::Y410Full).is_ok());
    assert!(validate_crop_rect([6, 5], [1, 1, 3, 3], Format::AyuvFull).is_ok());
    assert!(validate_crop_rect([6, 5], [1, 1, 3, 3], Format::Y410Video).is_ok());
    assert!(validate_dimensions([16, 16], Format::Nv12Video).is_ok());
    assert!(validate_dimensions([MAX_SHARED_DIM, MAX_SHARED_DIM], Format::P010Video).is_ok());

    for bad in [[0, 16], [16, 0], [MAX_SHARED_DIM + 1, 16], [16, MAX_SHARED_DIM + 1]] {
        assert_eq!(
            validate_dimensions(bad, Format::Bgra).unwrap_err(),
            "video size must be 1..16384"
        );
    }
    for odd in [[15, 16], [16, 15], [3, 3]] {
        assert_eq!(
            validate_dimensions(odd, Format::Nv12Video).unwrap_err(),
            "NV12/P010 requires even dimensions"
        );
        assert_eq!(
            validate_dimensions(odd, Format::P010Full).unwrap_err(),
            "NV12/P010 requires even dimensions"
        );
    }

    // Valid coded-to-visible crop (1920x1088 -> 1920x1080) and even sub-crop.
    assert_eq!(
        validate_crop_rect([1920, 1088], [0, 0, 1920, 1080], Format::P010Video),
        Ok([0, 0, 1920, 1080])
    );
    assert_eq!(
        validate_crop_rect([64, 64], [2, 4, 32, 24], Format::Nv12Video),
        Ok([2, 4, 32, 24])
    );
    assert_eq!(
        validate_crop_rect([64, 64], [1, 0, 32, 24], Format::Nv12Video).unwrap_err(),
        "NV12/P010 crop origin must be even"
    );
    assert!(validate_crop_rect([64, 64], [1, 1, 31, 23], Format::Bgra).is_ok());
    assert!(
        validate_crop_rect([64, 64], [32, 0, 34, 16], Format::Nv12Video)
            .unwrap_err()
            .contains("exceeds texture bounds")
    );
    assert!(
        validate_crop_rect([64, 64], [u32::MAX - 1, 0, 2, 2], Format::Nv12Video)
            .unwrap_err()
            .contains("overflows")
    );

    assert!(!is_valid_win_handle_raw(std::ptr::null_mut()));
    assert!(!is_valid_win_handle_raw((-1_isize) as *mut std::ffi::c_void));
    assert!(is_valid_win_handle_raw(0x1234usize as *mut std::ffi::c_void));
}

#[test]
fn shared_resource_and_source_descriptor_validation() {
    assert!(
        validate_shared_resource_desc(
            true,
            3840,
            2160,
            16,
            1,
            1,
            DXGI_FMT_P010,
            [3840, 2160],
            Format::P010Video,
            15,
            "NT handle",
        )
        .is_ok()
    );
    assert!(
        validate_shared_resource_desc(
            true,
            3840,
            2160,
            16,
            1,
            1,
            DXGI_FMT_P010,
            [3840, 2160],
            Format::P010Video,
            16,
            "NT handle",
        )
        .unwrap_err()
        .contains("out of bounds")
    );
    assert!(
        validate_shared_resource_desc(
            true,
            1920,
            1080,
            1,
            1,
            1,
            DXGI_FMT_NV12,
            [1920, 1080],
            Format::P010Video,
            0,
            "\"foo\"",
        )
        .unwrap_err()
        .contains("P010")
    );
    assert!(
        validate_shared_resource_desc(
            false,
            16,
            16,
            1,
            1,
            1,
            DXGI_FMT_B8G8R8A8_UNORM,
            [16, 16],
            Format::Bgra,
            0,
            "NT handle",
        )
        .is_err()
    );

    assert!(validate_source_desc(1920, 1088, 1, 20, 1, 19, true).is_ok());
    assert!(validate_source_desc(1920, 1088, 4, 20, 1, 19, false).is_ok());
    assert!(validate_source_desc(1920, 1088, 4, 20, 1, 19, true).is_err());
    assert!(validate_source_desc(1920, 1088, 1, 20, 4, 0, false).is_err());
    assert!(validate_source_desc(1920, 1088, 1, 20, 1, 20, false).is_err());

    for cpu_only in [Format::Rgbx, Format::Bgrx] {
        let err = validate_shared_resource_desc(
            true,
            16,
            16,
            1,
            1,
            1,
            DXGI_FMT_B8G8R8A8_UNORM,
            [16, 16],
            cpu_only,
            0,
            "NT handle",
        )
        .unwrap_err();
        assert!(err.contains("CPU ByteFrame"), "{cpu_only:?}: {err}");
    }

    assert_eq!(d3d11_mip0_subresource(5, 1), Ok(5));
    assert_eq!(d3d11_mip0_subresource(5, 3), Ok(15));
    assert!(d3d11_mip0_subresource(u32::MAX, 2).is_err());
}

#[test]
fn nt_handle_texture_validation_rejects_cpu_only_formats_before_wrap() {
    let valid_handle = std::ptr::without_provenance_mut(0x1234);

    for bad_handle in [
        std::ptr::null_mut(),
        std::ptr::without_provenance_mut((-1_isize) as usize),
    ] {
        assert_eq!(
            validate_nt_handle_texture(bad_handle, [16, 16], Format::Bgra).unwrap_err(),
            "invalid D3D12 shared texture handle"
        );
    }

    // CPU-only opaque formats must be rejected before `OwnedHandle::from_raw_handle` is called.
    for cpu_only in [Format::Rgbx, Format::Bgrx] {
        let err = validate_nt_handle_texture(valid_handle, [16, 16], cpu_only).unwrap_err();
        assert!(err.contains("CPU ByteFrame"), "{cpu_only:?}: {err}");
    }

    assert_eq!(
        validate_nt_handle_texture(valid_handle, [0, 16], Format::Bgra).unwrap_err(),
        "video size must be 1..16384"
    );
    assert_eq!(
        validate_nt_handle_texture(valid_handle, [15, 16], Format::Nv12Video).unwrap_err(),
        "NV12/P010 requires even dimensions"
    );

    for supported in [
        Format::Bgra,
        Format::Rgba16Float,
        Format::Nv12Video,
        Format::Nv12Full,
        Format::P010Video,
        Format::P010Full,
        Format::AyuvVideo,
        Format::AyuvFull,
        Format::Y410Video,
        Format::Y410Full,
    ] {
        assert!(
            validate_nt_handle_texture(valid_handle, [16, 16], supported).is_ok(),
            "{supported:?} should be accepted"
        );
    }
}

#[test]
fn direct_sample_eligibility_fails_closed() {
    for eligible in [
        Format::Bgra,
        Format::Rgba16Float,
        Format::Nv12Video,
        Format::Nv12Full,
        Format::P010Video,
        Format::P010Full,
    ] {
        assert!(supports_direct_sample_format(eligible), "{eligible:?}");
        assert!(
            is_direct_sample_eligible(
                eligible,
                true,
                1,
                0,
                1,
                1,
                1 | 32, // ALLOW_RENDER_TARGET | ALLOW_SIMULTANEOUS_ACCESS
                D3D12_TEX_LAYOUT_UNKNOWN,
            ),
            "{eligible:?} single-slice 2D should be eligible"
        );
    }

    // Packed 4:4:4 YCbCr and CPU-only formats stay on the copy path.
    for fallback in [
        Format::AyuvVideo,
        Format::AyuvFull,
        Format::Y410Video,
        Format::Y410Full,
        Format::Rgbx,
        Format::Bgrx,
    ] {
        assert!(!supports_direct_sample_format(fallback), "{fallback:?}");
        assert!(!is_direct_sample_eligible(
            fallback,
            true,
            1,
            0,
            1,
            1,
            0,
            D3D12_TEX_LAYOUT_UNKNOWN,
        ));
    }

    // Non-2D, multi-slice, non-zero slice, mipmapped, MSAA, disallowed flags, and row-major layout.
    let ok = |tex2d, arr, slice, mips, samples, flags, layout| {
        is_direct_sample_eligible(Format::Bgra, tex2d, arr, slice, mips, samples, flags, layout)
    };
    assert!(!ok(false, 1, 0, 1, 1, 0, D3D12_TEX_LAYOUT_UNKNOWN));
    assert!(!ok(true, 2, 0, 1, 1, 0, D3D12_TEX_LAYOUT_UNKNOWN));
    assert!(!ok(true, 0, 0, 1, 1, 0, D3D12_TEX_LAYOUT_UNKNOWN));
    assert!(!ok(true, 1, 1, 1, 1, 0, D3D12_TEX_LAYOUT_UNKNOWN));
    assert!(!ok(true, 1, 0, 2, 1, 0, D3D12_TEX_LAYOUT_UNKNOWN));
    assert!(!ok(true, 1, 0, 1, 4, 0, D3D12_TEX_LAYOUT_UNKNOWN));
    assert!(!ok(true, 1, 0, 1, 1, D3D12_RES_FLAG_DENY_SHADER_RESOURCE, D3D12_TEX_LAYOUT_UNKNOWN));
    assert!(!ok(true, 1, 0, 1, 1, D3D12_RES_FLAG_ALLOW_DEPTH_STENCIL, D3D12_TEX_LAYOUT_UNKNOWN));
    assert!(!ok(true, 1, 0, 1, 1, D3D12_RES_FLAG_ALLOW_CROSS_ADAPTER, D3D12_TEX_LAYOUT_UNKNOWN));
    assert!(!ok(true, 1, 0, 1, 1, 0, 1)); // D3D12_TEXTURE_LAYOUT_ROW_MAJOR
}

#[test]
fn d3d12_frame_desc_validation_accepts_nv12_p010_and_fails_closed() {
    use win_format::validate_d3d12_frame_desc;

    assert_eq!(
        validate_d3d12_frame_desc(
            true,
            1920,
            1088,
            1,
            1,
            1,
            DXGI_FMT_NV12,
            32, // ALLOW_SIMULTANEOUS_ACCESS
            D3D12_TEX_LAYOUT_UNKNOWN,
        ),
        Ok(([1920, 1088], Format::Nv12Video))
    );
    assert_eq!(
        validate_d3d12_frame_desc(
            true,
            3840,
            2160,
            1,
            1,
            1,
            DXGI_FMT_P010,
            0,
            D3D12_TEX_LAYOUT_UNKNOWN,
        ),
        Ok(([3840, 2160], Format::P010Video))
    );

    // Non-biplanar or unknown formats.
    for bad_fmt in [
        DXGI_FMT_B8G8R8A8_UNORM,
        DXGI_FMT_R16G16B16A16_FLOAT,
        DXGI_FMT_AYUV,
        DXGI_FMT_Y410,
        0,
        28,
    ] {
        let err = validate_d3d12_frame_desc(
            true, 16, 16, 1, 1, 1, bad_fmt, 0, D3D12_TEX_LAYOUT_UNKNOWN,
        )
        .unwrap_err();
        assert!(err.contains("NV12 or P010"), "fmt {bad_fmt}: {err}");
    }

    // Dimension and even-size checks.
    assert!(validate_d3d12_frame_desc(false, 16, 16, 1, 1, 1, DXGI_FMT_NV12, 0, 0).is_err());
    assert!(validate_d3d12_frame_desc(true, u64::MAX, 16, 1, 1, 1, DXGI_FMT_NV12, 0, 0).is_err());
    assert!(validate_d3d12_frame_desc(true, 0, 16, 1, 1, 1, DXGI_FMT_NV12, 0, 0).is_err());
    assert!(
        validate_d3d12_frame_desc(
            true,
            u64::from(MAX_SHARED_DIM) + 2,
            16,
            1,
            1,
            1,
            DXGI_FMT_NV12,
            0,
            0,
        )
        .is_err()
    );
    assert!(validate_d3d12_frame_desc(true, 15, 16, 1, 1, 1, DXGI_FMT_NV12, 0, 0).is_err());
    assert!(validate_d3d12_frame_desc(true, 16, 15, 1, 1, 1, DXGI_FMT_P010, 0, 0).is_err());

    // Array, mip, MSAA, disallowed flags, and non-UNKNOWN layout.
    assert!(validate_d3d12_frame_desc(true, 16, 16, 0, 1, 1, DXGI_FMT_NV12, 0, 0).is_err());
    assert!(validate_d3d12_frame_desc(true, 16, 16, 2, 1, 1, DXGI_FMT_NV12, 0, 0).is_err());
    assert!(validate_d3d12_frame_desc(true, 16, 16, 1, 2, 1, DXGI_FMT_NV12, 0, 0).is_err());
    assert!(validate_d3d12_frame_desc(true, 16, 16, 1, 1, 4, DXGI_FMT_NV12, 0, 0).is_err());
    for bad_flag in [
        D3D12_RES_FLAG_DENY_SHADER_RESOURCE,
        D3D12_RES_FLAG_ALLOW_DEPTH_STENCIL,
        D3D12_RES_FLAG_ALLOW_CROSS_ADAPTER,
    ] {
        assert!(
            validate_d3d12_frame_desc(true, 16, 16, 1, 1, 1, DXGI_FMT_NV12, bad_flag, 0).is_err()
        );
    }
    assert!(validate_d3d12_frame_desc(true, 16, 16, 1, 1, 1, DXGI_FMT_NV12, 0, 1).is_err());
}