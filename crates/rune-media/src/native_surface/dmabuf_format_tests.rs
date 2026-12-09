use super::dmabuf_format::{
    ALPHA_FILL_WGSL, BarrierAspects, BindingPlan, DRM_FORMAT_ABGR16161616F, DRM_FORMAT_ABGR2101010,
    DRM_FORMAT_ABGR8888, DRM_FORMAT_ARGB2101010, DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_INVALID,
    DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_NV12, DRM_FORMAT_P010, DRM_FORMAT_XBGR16161616F,
    DRM_FORMAT_XBGR2101010, DRM_FORMAT_XBGR8888, DRM_FORMAT_XRGB2101010, DRM_FORMAT_XRGB8888,
    MAX_DMABUF_DIM, MAX_DMABUF_PLANES, ModifierProps, PlaneMeta, RawModifierCandidate,
    SUPPORTED_FORMATS, SWAP_RB_WGSL, VkFormatTag, barrier_aspects, build_import_formats,
    check_format_features, checked_plane_span, filter_supported_modifiers, format_fourcc,
    is_explicit_modifier, lookup_format, plan_import_binding, validate_buffer_planes,
};
use super::{Format, Transfer};

const MOD_INTEL_Y_TILED: u64 = 0x0100_0000_0000_0002;
const MOD_INTEL_Y_TILED_CCS: u64 = 0x0100_0000_0000_0005;
const MOD_INTEL_GEN12_RC_CCS_CC: u64 = 0x0100_0000_0000_0008;
const MOD_AMD_GFX11_TILED: u64 = 0x0200_0000_1800_0904;
const MOD_ARM_AFBC: u64 = 0x0800_0000_0000_0011;

fn base_features() -> wgpu::Features {
    wgpu::Features::VULKAN_EXTERNAL_MEMORY_DMA_BUF
}

fn plane(offset: u32, stride: u32, modifier: u64, fd_len: i64, dev_ino: Option<(u64, u64)>) -> PlaneMeta {
    PlaneMeta { offset, stride, modifier, fd_len, dev_ino }
}

#[test]
fn drm_fourcc_constants_match_kernel_little_endian_codes() {
    assert_eq!(DRM_FORMAT_ARGB8888, u32::from_le_bytes(*b"AR24"));
    assert_eq!(DRM_FORMAT_XRGB8888, u32::from_le_bytes(*b"XR24"));
    assert_eq!(DRM_FORMAT_ABGR8888, u32::from_le_bytes(*b"AB24"));
    assert_eq!(DRM_FORMAT_XBGR8888, u32::from_le_bytes(*b"XB24"));
    assert_eq!(DRM_FORMAT_ABGR2101010, u32::from_le_bytes(*b"AB30"));
    assert_eq!(DRM_FORMAT_XBGR2101010, u32::from_le_bytes(*b"XB30"));
    assert_eq!(DRM_FORMAT_ARGB2101010, u32::from_le_bytes(*b"AR30"));
    assert_eq!(DRM_FORMAT_XRGB2101010, u32::from_le_bytes(*b"XR30"));
    assert_eq!(DRM_FORMAT_ABGR16161616F, u32::from_le_bytes(*b"AB4H"));
    assert_eq!(DRM_FORMAT_XBGR16161616F, u32::from_le_bytes(*b"XB4H"));
    assert_eq!(DRM_FORMAT_NV12, u32::from_le_bytes(*b"NV12"));
    assert_eq!(DRM_FORMAT_P010, u32::from_le_bytes(*b"P010"));
    assert_eq!(DRM_FORMAT_MOD_LINEAR, 0);
    assert_eq!(DRM_FORMAT_MOD_INVALID, 0x00ff_ffff_ffff_ffff);
}

#[test]
fn supported_format_mappings_match_vulkan_and_wgpu_formats() {
    let cases = [
        (DRM_FORMAT_ARGB8888, VkFormatTag::B8G8R8A8Unorm, wgpu::TextureFormat::Bgra8Unorm, [wgpu::TextureFormat::Bgra8Unorm; 2], Format::Bgra, Format::Bgra, Transfer::Srgb, 1, false, false),
        (DRM_FORMAT_XRGB8888, VkFormatTag::B8G8R8A8Unorm, wgpu::TextureFormat::Bgra8Unorm, [wgpu::TextureFormat::Bgra8Unorm; 2], Format::Bgra, Format::Bgra, Transfer::Srgb, 1, true, false),
        (DRM_FORMAT_ABGR8888, VkFormatTag::R8G8B8A8Unorm, wgpu::TextureFormat::Rgba8Unorm, [wgpu::TextureFormat::Rgba8Unorm; 2], Format::Bgra, Format::Bgra, Transfer::Srgb, 1, false, false),
        (DRM_FORMAT_XBGR8888, VkFormatTag::R8G8B8A8Unorm, wgpu::TextureFormat::Rgba8Unorm, [wgpu::TextureFormat::Rgba8Unorm; 2], Format::Bgra, Format::Bgra, Transfer::Srgb, 1, true, false),
        (DRM_FORMAT_ABGR2101010, VkFormatTag::A2B10G10R10UnormPack32, wgpu::TextureFormat::Rgb10a2Unorm, [wgpu::TextureFormat::Rgb10a2Unorm; 2], Format::Bgra, Format::Bgra, Transfer::Srgb, 1, false, false),
        (DRM_FORMAT_XBGR2101010, VkFormatTag::A2B10G10R10UnormPack32, wgpu::TextureFormat::Rgb10a2Unorm, [wgpu::TextureFormat::Rgb10a2Unorm; 2], Format::Bgra, Format::Bgra, Transfer::Srgb, 1, true, false),
        (DRM_FORMAT_ARGB2101010, VkFormatTag::A2R10G10B10UnormPack32, wgpu::TextureFormat::Rgb10a2Unorm, [wgpu::TextureFormat::Rgb10a2Unorm; 2], Format::Bgra, Format::Bgra, Transfer::Srgb, 1, false, true),
        (DRM_FORMAT_XRGB2101010, VkFormatTag::A2R10G10B10UnormPack32, wgpu::TextureFormat::Rgb10a2Unorm, [wgpu::TextureFormat::Rgb10a2Unorm; 2], Format::Bgra, Format::Bgra, Transfer::Srgb, 1, true, true),
        (DRM_FORMAT_ABGR16161616F, VkFormatTag::R16G16B16A16Sfloat, wgpu::TextureFormat::Rgba16Float, [wgpu::TextureFormat::Rgba16Float; 2], Format::Rgba16Float, Format::Rgba16Float, Transfer::Linear, 1, false, false),
        (DRM_FORMAT_XBGR16161616F, VkFormatTag::R16G16B16A16Sfloat, wgpu::TextureFormat::Rgba16Float, [wgpu::TextureFormat::Rgba16Float; 2], Format::Rgba16Float, Format::Rgba16Float, Transfer::Linear, 1, true, false),
        (DRM_FORMAT_NV12, VkFormatTag::G8B8R82Plane420Unorm, wgpu::TextureFormat::NV12, [wgpu::TextureFormat::R8Unorm, wgpu::TextureFormat::Rg8Unorm], Format::Nv12Video, Format::Nv12Full, Transfer::Bt709, 2, false, false),
        (DRM_FORMAT_P010, VkFormatTag::G10X6B10X6R10X62Plane420Unorm3Pack16, wgpu::TextureFormat::P010, [wgpu::TextureFormat::R16Unorm, wgpu::TextureFormat::Rg16Unorm], Format::P010Video, Format::P010Full, Transfer::Bt709, 2, false, false),
    ];
    assert_eq!(cases.len(), SUPPORTED_FORMATS.len());
    for (fourcc, vk, hal, copy, fmt_vid, fmt_full, transfer, planes, opaque, swap_rb) in cases {
        let spec = lookup_format(fourcc).expect("supported fourcc");
        assert_eq!(spec.vk_format, vk);
        assert_eq!(spec.hal_format, hal);
        assert_eq!(spec.copy_formats, copy);
        assert_eq!(spec.surface_format(false), fmt_vid);
        assert_eq!(spec.surface_format(true), fmt_full);
        assert_eq!(spec.default_transfer, transfer);
        assert_eq!(spec.logical_planes, planes);
        assert_eq!(spec.opaque_alpha, opaque);
        assert_eq!(spec.swap_rb, swap_rb);
        assert_eq!(spec.needs_render_target(), opaque || swap_rb);
    }
    assert!(lookup_format(u32::from_le_bytes(*b"RGB3")).is_none());
    assert!(lookup_format(0).is_none());
    assert_eq!(format_fourcc(DRM_FORMAT_ABGR8888), "0x34324241 ('AB24')");
    assert_eq!(format_fourcc(0x0001_0203), "0x10203");
}

#[test]
fn drm_format_mod_invalid_is_unconditionally_rejected_everywhere() {
    assert!(!is_explicit_modifier(DRM_FORMAT_MOD_INVALID));
    assert!(is_explicit_modifier(DRM_FORMAT_MOD_LINEAR));
    assert!(is_explicit_modifier(MOD_INTEL_Y_TILED));
    assert!(is_explicit_modifier(MOD_AMD_GFX11_TILED));

    // Buffer validation rejects DRM_FORMAT_MOD_INVALID for both single- and multi-plane inputs.
    let single = [plane(0, 4096, DRM_FORMAT_MOD_INVALID, 4096 * 720, Some((1, 10)))];
    let err = validate_buffer_planes(&single, [1024, 720], DRM_FORMAT_ABGR8888).unwrap_err();
    assert!(err.contains("DRM_FORMAT_MOD_INVALID"), "unexpected error: {err}");

    let multi = [
        plane(0, 4096, DRM_FORMAT_MOD_INVALID, 4096 * 720, Some((1, 10))),
        plane(4096 * 720, 4096, DRM_FORMAT_MOD_INVALID, 4096 * 720 + 64, Some((1, 10))),
    ];
    assert!(validate_buffer_planes(&multi, [1024, 720], DRM_FORMAT_ABGR8888).is_err());

    // Modifier filtering strips DRM_FORMAT_MOD_INVALID even if a buggy driver advertises it.
    let filtered = filter_supported_modifiers(&[
        RawModifierCandidate {
            modifier: DRM_FORMAT_MOD_INVALID,
            plane_count: 1,
            has_transfer_src: true,
            importable_non_disjoint: true,
            importable_disjoint: false,
        },
        RawModifierCandidate {
            modifier: MOD_INTEL_Y_TILED,
            plane_count: 1,
            has_transfer_src: true,
            importable_non_disjoint: true,
            importable_disjoint: false,
        },
    ]);
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].modifier, MOD_INTEL_Y_TILED);

    // Import binding rejects DRM_FORMAT_MOD_INVALID even if injected directly into ModifierProps.
    let poisoned = [ModifierProps {
        modifier: DRM_FORMAT_MOD_INVALID,
        plane_count: 1,
        supports_non_disjoint: true,
        supports_disjoint: false,
    }];
    let spec = lookup_format(DRM_FORMAT_ABGR8888).unwrap();
    let err = plan_import_binding(spec, DRM_FORMAT_MOD_INVALID, 1, true, &poisoned, base_features())
        .unwrap_err();
    assert!(err.contains("DRM_FORMAT_MOD_INVALID"), "unexpected error: {err}");

    // `build_import_formats` also refuses to emit DRM_FORMAT_MOD_INVALID if passed poisoned props.
    let pairs = build_import_formats(base_features(), |_| &poisoned);
    assert!(pairs.is_empty());
}

#[test]
fn linear_validation_preserves_legacy_argb8888_and_covers_all_new_formats() {
    // Classic ARGB8888 linear single plane (exact boundary).
    let ar24 = [plane(0, 1280 * 4, DRM_FORMAT_MOD_LINEAR, 1280 * 4 * 720, Some((7, 1)))];
    let v = validate_buffer_planes(&ar24, [1280, 720], DRM_FORMAT_ARGB8888).unwrap();
    assert_eq!(v.spec.fourcc, DRM_FORMAT_ARGB8888);
    assert_eq!(v.modifier, DRM_FORMAT_MOD_LINEAR);
    assert!(v.same_backing);
    assert_eq!(v.estimated_bytes, 1280 * 4 * 720);

    // Issue #4657 AB24 1080x2424 with offset + stride padding.
    let ab24 = [plane(256, 4352, DRM_FORMAT_MOD_LINEAR, 256 + 4352 * 2424, Some((7, 2)))];
    let v = validate_buffer_planes(&ab24, [1080, 2424], DRM_FORMAT_ABGR8888).unwrap();
    assert_eq!(v.spec.hal_format, wgpu::TextureFormat::Rgba8Unorm);

    // ABGR16161616F requires 8 bytes per pixel when linear.
    let f16_short = [plane(0, 64 * 4, DRM_FORMAT_MOD_LINEAR, 64 * 4 * 16, None)];
    assert!(validate_buffer_planes(&f16_short, [64, 16], DRM_FORMAT_ABGR16161616F).is_err());
    let f16_ok = [plane(0, 64 * 8, DRM_FORMAT_MOD_LINEAR, 64 * 8 * 16, None)];
    assert!(validate_buffer_planes(&f16_ok, [64, 16], DRM_FORMAT_ABGR16161616F).is_ok());

    // Linear NV12 requires 2 planes and even dimensions.
    let nv12_1plane = [plane(0, 64, DRM_FORMAT_MOD_LINEAR, 64 * 64, Some((7, 3)))];
    assert!(validate_buffer_planes(&nv12_1plane, [64, 64], DRM_FORMAT_NV12).is_err());
    let nv12_2plane = [
        plane(0, 64, DRM_FORMAT_MOD_LINEAR, 64 * 96, Some((7, 3))),
        plane(64 * 64, 64, DRM_FORMAT_MOD_LINEAR, 64 * 96, Some((7, 3))),
    ];
    let v = validate_buffer_planes(&nv12_2plane, [64, 64], DRM_FORMAT_NV12).unwrap();
    assert!(v.same_backing);
    // Shared inode counted once in estimated_bytes.
    assert_eq!(v.estimated_bytes, 64 * 96);
    assert!(validate_buffer_planes(&nv12_2plane, [63, 64], DRM_FORMAT_NV12).is_err());
    assert!(validate_buffer_planes(&nv12_2plane, [64, 63], DRM_FORMAT_NV12).is_err());

    // Linear P010 requires 2 bytes/sample (width*2 for Y and width*2 for interleaved 16-bit CbCr).
    let p010_narrow_uv = [
        plane(0, 64 * 2, DRM_FORMAT_MOD_LINEAR, 64 * 2 * 96, Some((7, 4))),
        plane(64 * 2 * 64, 64, DRM_FORMAT_MOD_LINEAR, 64 * 2 * 96, Some((7, 4))),
    ];
    assert!(validate_buffer_planes(&p010_narrow_uv, [64, 64], DRM_FORMAT_P010).is_err());
    let p010_ok = [
        plane(0, 64 * 2, DRM_FORMAT_MOD_LINEAR, 64 * 2 * 64, Some((7, 4))),
        plane(0, 64 * 2, DRM_FORMAT_MOD_LINEAR, 64 * 2 * 32, Some((7, 5))),
    ];
    let v = validate_buffer_planes(&p010_ok, [64, 64], DRM_FORMAT_P010).unwrap();
    assert!(!v.same_backing);
    // Distinct inodes summed in estimated_bytes.
    assert_eq!(v.estimated_bytes, 64 * 2 * 96);
    assert_eq!(v.spec.plane_copy_extent([64, 48], 0), [64, 48]);
    assert_eq!(v.spec.plane_copy_extent([64, 48], 1), [32, 24]);

    // Linear packed format rejects extra plane.
    let two_linear = [
        plane(0, 64 * 4, DRM_FORMAT_MOD_LINEAR, 64 * 4 * 16, Some((7, 6))),
        plane(0, 64, DRM_FORMAT_MOD_LINEAR, 1024, Some((7, 6))),
    ];
    assert!(validate_buffer_planes(&two_linear, [64, 16], DRM_FORMAT_ARGB8888).is_err());
}

#[test]
fn explicit_nonlinear_and_multiplane_modifiers_validate_properly() {
    // Issue #4657 core case: single-plane tiled AB24 (1080x2424).
    let tiled = [plane(0, 4608, MOD_INTEL_Y_TILED, 4608 * 2432, Some((1, 42)))];
    let v = validate_buffer_planes(&tiled, [1080, 2424], DRM_FORMAT_ABGR8888).unwrap();
    assert_eq!(v.modifier, MOD_INTEL_Y_TILED);
    assert!(v.same_backing);

    // Gen12 RC_CCS_CC has 3 planes where plane 1 (CCS) has small stride and plane 2 (clear color)
    // is a 64-byte record with stride 0. Must NOT be falsely rejected by linear width*bpp rules.
    let ccs_cc = [
        plane(0, 4096, MOD_INTEL_GEN12_RC_CCS_CC, 4096 * 1024 + 16384 + 64, Some((1, 99))),
        plane(4096 * 1024, 128, MOD_INTEL_GEN12_RC_CCS_CC, 4096 * 1024 + 16384 + 64, Some((1, 99))),
        plane(4096 * 1024 + 16384, 0, MOD_INTEL_GEN12_RC_CCS_CC, 4096 * 1024 + 16384 + 64, Some((1, 99))),
    ];
    let v = validate_buffer_planes(&ccs_cc, [1024, 1024], DRM_FORMAT_ABGR8888).unwrap();
    assert!(v.same_backing);
    assert_eq!(v.estimated_bytes, 4096 * 1024 + 16384 + 64);

    // ARM AFBC with stride == 0 on plane 0 is accepted if offset < fd_len.
    let afbc = [plane(0, 0, MOD_ARM_AFBC, 65536, Some((1, 77)))];
    assert!(validate_buffer_planes(&afbc, [128, 128], DRM_FORMAT_XBGR8888).is_ok());

    // Non-linear offset >= fd_len is rejected.
    let bad_off = [plane(65536, 4096, MOD_AMD_GFX11_TILED, 65536, Some((1, 78)))];
    assert!(validate_buffer_planes(&bad_off, [128, 128], DRM_FORMAT_ABGR8888).is_err());

    // Mismatched modifiers across planes are rejected.
    let mismatch = [
        plane(0, 4096, MOD_INTEL_Y_TILED_CCS, 8192, Some((1, 80))),
        plane(4096, 64, MOD_INTEL_Y_TILED, 8192, Some((1, 80))),
    ];
    let err = validate_buffer_planes(&mismatch, [64, 64], DRM_FORMAT_ABGR8888).unwrap_err();
    assert!(err.contains("doesn't match plane 0 modifier"), "unexpected error: {err}");

    // Empty planes and > MAX_DMABUF_PLANES are rejected.
    assert!(validate_buffer_planes(&[], [64, 64], DRM_FORMAT_ABGR8888).is_err());
    let five = vec![plane(0, 64, MOD_AMD_GFX11_TILED, 4096, Some((1, 81))); MAX_DMABUF_PLANES + 1];
    assert!(validate_buffer_planes(&five, [64, 64], DRM_FORMAT_ABGR8888).is_err());
}

#[test]
fn dimensions_bounds_and_stride_offset_overflow_are_rejected() {
    let ok_p = [plane(0, 4, DRM_FORMAT_MOD_LINEAR, 4, None)];
    assert!(validate_buffer_planes(&ok_p, [0, 1], DRM_FORMAT_ARGB8888).is_err());
    assert!(validate_buffer_planes(&ok_p, [1, 0], DRM_FORMAT_ARGB8888).is_err());
    assert!(validate_buffer_planes(&ok_p, [MAX_DMABUF_DIM + 1, 1], DRM_FORMAT_ARGB8888).is_err());
    assert!(validate_buffer_planes(&ok_p, [1, MAX_DMABUF_DIM + 1], DRM_FORMAT_ARGB8888).is_err());

    // Negative / zero fd length from lseek fails cleanly.
    let neg_len = [plane(0, 64, DRM_FORMAT_MOD_LINEAR, -1, None)];
    assert!(validate_buffer_planes(&neg_len, [16, 1], DRM_FORMAT_ARGB8888).is_err());
    let zero_len = [plane(0, 64, MOD_INTEL_Y_TILED, 0, None)];
    assert!(validate_buffer_planes(&zero_len, [16, 1], DRM_FORMAT_ABGR8888).is_err());

    // 1 byte short fails for linear.
    let short = [plane(16, 64, DRM_FORMAT_MOD_LINEAR, 16 + 64 * 4 - 1, None)];
    assert!(validate_buffer_planes(&short, [16, 4], DRM_FORMAT_ARGB8888).is_err());

    // Max u32 offset + max u32 stride * MAX_DMABUF_DIM computes without u64 wrap.
    let huge = [plane(u32::MAX, u32::MAX, DRM_FORMAT_MOD_LINEAR, i64::MAX, None)];
    assert!(validate_buffer_planes(&huge, [1, MAX_DMABUF_DIM], DRM_FORMAT_ARGB8888).is_ok());
    let huge_short = [plane(u32::MAX, u32::MAX, DRM_FORMAT_MOD_LINEAR, 1_000_000, None)];
    assert!(validate_buffer_planes(&huge_short, [1, MAX_DMABUF_DIM], DRM_FORMAT_ARGB8888).is_err());

    // Direct u64 overflow tests on `checked_plane_span`.
    assert!(checked_plane_span(0, u64::MAX, 2).unwrap_err().contains("overflows u64"));
    assert!(checked_plane_span(u64::MAX, 1, 1).unwrap_err().contains("overflows u64"));
    assert_eq!(checked_plane_span(10, 20, 3).unwrap(), 70);
}

#[test]
fn plan_import_binding_enforces_plane_count_disjoint_and_unlisted_modifiers() {
    let ab24 = lookup_format(DRM_FORMAT_ABGR8888).unwrap();
    let nv12 = lookup_format(DRM_FORMAT_NV12).unwrap();
    let mods = [
        ModifierProps {
            modifier: MOD_INTEL_Y_TILED,
            plane_count: 1,
            supports_non_disjoint: true,
            supports_disjoint: false,
        },
        ModifierProps {
            modifier: MOD_INTEL_Y_TILED_CCS,
            plane_count: 2,
            supports_non_disjoint: true,
            supports_disjoint: true,
        },
        ModifierProps {
            modifier: MOD_AMD_GFX11_TILED,
            plane_count: 2,
            supports_non_disjoint: true,
            supports_disjoint: false,
        },
        ModifierProps {
            modifier: MOD_ARM_AFBC,
            plane_count: 2,
            supports_non_disjoint: false,
            supports_disjoint: true,
        },
    ];

    // Single plane tiled -> SinglePlane.
    assert_eq!(
        plan_import_binding(ab24, MOD_INTEL_Y_TILED, 1, true, &mods, base_features()).unwrap(),
        BindingPlan::SinglePlane
    );

    // Plane count mismatches rejected with expected/got numbers.
    let err = plan_import_binding(ab24, MOD_INTEL_Y_TILED, 2, true, &mods, base_features()).unwrap_err();
    assert!(err.contains("expects 1 plane(s), got 2"), "{err}");
    let err = plan_import_binding(ab24, MOD_INTEL_Y_TILED_CCS, 1, true, &mods, base_features()).unwrap_err();
    assert!(err.contains("expects 2 plane(s), got 1"), "{err}");

    // Unlisted explicit modifier rejected.
    let err = plan_import_binding(ab24, DRM_FORMAT_MOD_LINEAR, 1, true, &mods, base_features()).unwrap_err();
    assert!(err.contains("isn't supported"), "{err}");

    // Multi-plane shared backing prefers NonDisjointMultiPlane when supported.
    assert_eq!(
        plan_import_binding(ab24, MOD_INTEL_Y_TILED_CCS, 2, true, &mods, base_features()).unwrap(),
        BindingPlan::NonDisjointMultiPlane
    );
    // Multi-plane distinct fds selects DisjointMultiPlane when supported.
    assert_eq!(
        plan_import_binding(ab24, MOD_INTEL_Y_TILED_CCS, 2, false, &mods, base_features()).unwrap(),
        BindingPlan::DisjointMultiPlane
    );
    // Multi-plane distinct fds rejected when driver lacks DISJOINT support.
    let err = plan_import_binding(ab24, MOD_AMD_GFX11_TILED, 2, false, &mods, base_features()).unwrap_err();
    assert!(err.contains("DISJOINT"), "{err}");
    // Driver that ONLY supports disjoint uses DisjointMultiPlane even with shared backing.
    assert_eq!(
        plan_import_binding(ab24, MOD_ARM_AFBC, 2, true, &mods, base_features()).unwrap(),
        BindingPlan::DisjointMultiPlane
    );

    // Barrier aspect masks satisfy Vulkan VUID rules for single-plane, CCS, and disjoint NV12.
    assert_eq!(barrier_aspects(ab24, BindingPlan::SinglePlane), BarrierAspects::Color);
    assert_eq!(barrier_aspects(ab24, BindingPlan::NonDisjointMultiPlane), BarrierAspects::Color);
    assert_eq!(barrier_aspects(ab24, BindingPlan::DisjointMultiPlane), BarrierAspects::Color);
    assert_eq!(barrier_aspects(nv12, BindingPlan::NonDisjointMultiPlane), BarrierAspects::Color);
    assert_eq!(barrier_aspects(nv12, BindingPlan::DisjointMultiPlane), BarrierAspects::Biplanar);
}

#[test]
fn feature_gating_controls_import_formats_and_plan_binding() {
    let linear_1 = [ModifierProps {
        modifier: DRM_FORMAT_MOD_LINEAR,
        plane_count: 1,
        supports_non_disjoint: true,
        supports_disjoint: false,
    }];
    let linear_2 = [ModifierProps {
        modifier: DRM_FORMAT_MOD_LINEAR,
        plane_count: 2,
        supports_non_disjoint: true,
        supports_disjoint: true,
    }];
    let lookup = |tag: VkFormatTag| match tag {
        VkFormatTag::G8B8R82Plane420Unorm | VkFormatTag::G10X6B10X6R10X62Plane420Unorm3Pack16 => {
            linear_2.as_slice()
        }
        _ => linear_1.as_slice(),
    };

    // Without VULKAN_EXTERNAL_MEMORY_DMA_BUF: nothing advertised, everything rejected.
    assert!(build_import_formats(wgpu::Features::empty(), lookup).is_empty());
    assert!(check_format_features(lookup_format(DRM_FORMAT_ARGB8888).unwrap(), wgpu::Features::empty()).is_err());

    // Base feature alone advertises all 10 RGB/f16 formats, excludes NV12 and P010.
    let base_pairs = build_import_formats(base_features(), lookup);
    assert_eq!(base_pairs.len(), 10);
    assert!(base_pairs.contains(&(DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR)));
    assert!(base_pairs.contains(&(DRM_FORMAT_ABGR8888, DRM_FORMAT_MOD_LINEAR)));
    assert!(base_pairs.contains(&(DRM_FORMAT_XRGB8888, DRM_FORMAT_MOD_LINEAR)));
    assert!(base_pairs.contains(&(DRM_FORMAT_XBGR8888, DRM_FORMAT_MOD_LINEAR)));
    assert!(base_pairs.contains(&(DRM_FORMAT_ABGR2101010, DRM_FORMAT_MOD_LINEAR)));
    assert!(base_pairs.contains(&(DRM_FORMAT_ARGB2101010, DRM_FORMAT_MOD_LINEAR)));
    assert!(base_pairs.contains(&(DRM_FORMAT_ABGR16161616F, DRM_FORMAT_MOD_LINEAR)));
    assert!(!base_pairs.iter().any(|(f, _)| *f == DRM_FORMAT_NV12 || *f == DRM_FORMAT_P010));

    // NV12 requires TEXTURE_FORMAT_NV12.
    let nv12_spec = lookup_format(DRM_FORMAT_NV12).unwrap();
    assert!(plan_import_binding(nv12_spec, DRM_FORMAT_MOD_LINEAR, 2, true, &linear_2, base_features()).is_err());
    let with_nv12 = base_features() | wgpu::Features::TEXTURE_FORMAT_NV12;
    assert!(plan_import_binding(nv12_spec, DRM_FORMAT_MOD_LINEAR, 2, true, &linear_2, with_nv12).is_ok());
    assert!(build_import_formats(with_nv12, lookup).contains(&(DRM_FORMAT_NV12, DRM_FORMAT_MOD_LINEAR)));

    // P010 requires BOTH TEXTURE_FORMAT_P010 AND TEXTURE_FORMAT_16BIT_NORM.
    let p010_spec = lookup_format(DRM_FORMAT_P010).unwrap();
    let only_p010 = base_features() | wgpu::Features::TEXTURE_FORMAT_P010;
    let only_16norm = base_features() | wgpu::Features::TEXTURE_FORMAT_16BIT_NORM;
    let both_p010 = only_p010 | wgpu::Features::TEXTURE_FORMAT_16BIT_NORM;
    assert!(check_format_features(p010_spec, only_p010).is_err());
    assert!(check_format_features(p010_spec, only_16norm).is_err());
    assert!(!build_import_formats(only_p010, lookup).iter().any(|(f, _)| *f == DRM_FORMAT_P010));
    assert!(!build_import_formats(only_16norm, lookup).iter().any(|(f, _)| *f == DRM_FORMAT_P010));
    assert!(plan_import_binding(p010_spec, DRM_FORMAT_MOD_LINEAR, 2, true, &linear_2, both_p010).is_ok());
    assert!(build_import_formats(both_p010, lookup).contains(&(DRM_FORMAT_P010, DRM_FORMAT_MOD_LINEAR)));
}

#[test]
fn filter_supported_modifiers_preserves_order_dedups_and_rejects_unusable_entries() {
    let raw = [
        // Invalid plane count 0 -> dropped.
        RawModifierCandidate { modifier: 1, plane_count: 0, has_transfer_src: true, importable_non_disjoint: true, importable_disjoint: false },
        // Plane count > 4 -> dropped.
        RawModifierCandidate { modifier: 2, plane_count: 5, has_transfer_src: true, importable_non_disjoint: true, importable_disjoint: false },
        // Missing TRANSFER_SRC -> dropped.
        RawModifierCandidate { modifier: 3, plane_count: 1, has_transfer_src: false, importable_non_disjoint: true, importable_disjoint: false },
        // Not importable -> dropped.
        RawModifierCandidate { modifier: 4, plane_count: 1, has_transfer_src: true, importable_non_disjoint: false, importable_disjoint: false },
        // Implicit DRM_FORMAT_MOD_INVALID -> dropped.
        RawModifierCandidate { modifier: DRM_FORMAT_MOD_INVALID, plane_count: 1, has_transfer_src: true, importable_non_disjoint: true, importable_disjoint: true },
        // Valid tiled (kept first).
        RawModifierCandidate { modifier: MOD_AMD_GFX11_TILED, plane_count: 2, has_transfer_src: true, importable_non_disjoint: true, importable_disjoint: true },
        // Duplicate of MOD_AMD_GFX11_TILED -> skipped.
        RawModifierCandidate { modifier: MOD_AMD_GFX11_TILED, plane_count: 1, has_transfer_src: true, importable_non_disjoint: true, importable_disjoint: false },
        // Valid linear (kept second, order preserved).
        RawModifierCandidate { modifier: DRM_FORMAT_MOD_LINEAR, plane_count: 1, has_transfer_src: true, importable_non_disjoint: true, importable_disjoint: false },
    ];
    let filtered = filter_supported_modifiers(&raw);
    assert_eq!(
        filtered,
        vec![
            ModifierProps { modifier: MOD_AMD_GFX11_TILED, plane_count: 2, supports_non_disjoint: true, supports_disjoint: true },
            ModifierProps { modifier: DRM_FORMAT_MOD_LINEAR, plane_count: 1, supports_non_disjoint: true, supports_disjoint: false },
        ]
    );
}

#[test]
fn inline_post_process_wgsl_declares_expected_entry_points() {
    assert!(ALPHA_FILL_WGSL.contains("fn vs_fill("));
    assert!(ALPHA_FILL_WGSL.contains("fn fs_alpha_one("));
    assert!(SWAP_RB_WGSL.contains("fn vs_swizzle("));
    assert!(SWAP_RB_WGSL.contains("fn fs_swap_rb("));
    assert!(SWAP_RB_WGSL.contains("fn fs_swap_rb_opaque("));
}