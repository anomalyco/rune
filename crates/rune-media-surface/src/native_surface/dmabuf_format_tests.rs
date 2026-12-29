use super::dmabuf_format::{
    ALPHA_FILL_WGSL, BarrierAspects, BindingPlan, DRM_FORMAT_ABGR16161616F, DRM_FORMAT_ABGR2101010,
    DRM_FORMAT_ABGR8888, DRM_FORMAT_ARGB2101010, DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_INVALID,
    DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_NV12, DRM_FORMAT_P010, DRM_FORMAT_XBGR16161616F,
    DRM_FORMAT_XBGR2101010, DRM_FORMAT_XBGR8888, DRM_FORMAT_XRGB2101010, DRM_FORMAT_XRGB8888,
    DRM_FORMAT_XVYU2101010, DRM_FORMAT_XYUV8888,
    ImportMode, ImportPlan, MAX_DMABUF_DIM, MAX_DMABUF_PLANES, ModifierProps, PlaneMeta,
    RawModifierCandidate, SUPPORTED_FORMATS, SWAP_RB_WGSL, VkFormatTag, barrier_aspects,
    build_import_formats, can_probe_biplanar_direct_sample, check_format_features,
    checked_plane_span, filter_supported_modifiers, format_fourcc, is_explicit_modifier,
    lookup_format, plan_import, plan_import_binding, validate_buffer_planes,
};
use super::{Format, Transfer};

const MOD_INTEL_Y_TILED: u64 = 0x0100_0000_0000_0002;
const MOD_INTEL_Y_TILED_CCS: u64 = 0x0100_0000_0000_0005;
const MOD_INTEL_GEN12_RC_CCS_CC: u64 = 0x0100_0000_0000_0008;
const MOD_AMD_GFX11_TILED: u64 = 0x0200_0000_1800_0904;
const MOD_ARM_AFBC: u64 = 0x0800_0000_0000_0011;

fn base_features() -> rune_gpu::Features {
    rune_gpu::Features::VULKAN_EXTERNAL_MEMORY_DMA_BUF
}

fn plane(offset: u32, stride: u32, modifier: u64, fd_len: i64, dev_ino: Option<(u64, u64)>) -> PlaneMeta {
    PlaneMeta { offset, stride, modifier, fd_len, dev_ino }
}

const fn copy_props(modifier: u64, plane_count: u32, non_disjoint: bool, disjoint: bool) -> ModifierProps {
    ModifierProps {
        modifier,
        plane_count,
        supports_non_disjoint: non_disjoint,
        supports_disjoint: disjoint,
        supports_sampled_non_disjoint: false,
        supports_sampled_disjoint: false,
    }
}

const fn sampled_props(modifier: u64, plane_count: u32, non_disjoint: bool, disjoint: bool) -> ModifierProps {
    ModifierProps {
        modifier,
        plane_count,
        supports_non_disjoint: false,
        supports_disjoint: false,
        supports_sampled_non_disjoint: non_disjoint,
        supports_sampled_disjoint: disjoint,
    }
}

const fn copy_cand(
    modifier: u64,
    plane_count: u32,
    has_transfer_src: bool,
    importable_non_disjoint: bool,
    importable_disjoint: bool,
) -> RawModifierCandidate {
    RawModifierCandidate {
        modifier,
        plane_count,
        has_transfer_src,
        importable_non_disjoint,
        importable_disjoint,
        has_sampled_linear: false,
        sampled_non_disjoint: false,
        sampled_disjoint: false,
    }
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
    assert_eq!(DRM_FORMAT_XYUV8888, u32::from_le_bytes(*b"XYUV"));
    assert_eq!(DRM_FORMAT_XVYU2101010, u32::from_le_bytes(*b"XV30"));
    assert_eq!(DRM_FORMAT_MOD_LINEAR, 0);
    assert_eq!(DRM_FORMAT_MOD_INVALID, 0x00ff_ffff_ffff_ffff);
}

#[test]
fn supported_format_mappings_match_vulkan_and_wgpu_formats() {
    let cases = [
        (DRM_FORMAT_ARGB8888, VkFormatTag::B8G8R8A8Unorm, rune_gpu::TextureFormat::Bgra8Unorm, [rune_gpu::TextureFormat::Bgra8Unorm; 2], Format::Bgra, Format::Bgra, Transfer::Srgb, 1, false, false, true),
        (DRM_FORMAT_XRGB8888, VkFormatTag::B8G8R8A8Unorm, rune_gpu::TextureFormat::Bgra8Unorm, [rune_gpu::TextureFormat::Bgra8Unorm; 2], Format::Bgra, Format::Bgra, Transfer::Srgb, 1, true, false, true),
        (DRM_FORMAT_ABGR8888, VkFormatTag::R8G8B8A8Unorm, rune_gpu::TextureFormat::Rgba8Unorm, [rune_gpu::TextureFormat::Rgba8Unorm; 2], Format::Bgra, Format::Bgra, Transfer::Srgb, 1, false, false, true),
        (DRM_FORMAT_XBGR8888, VkFormatTag::R8G8B8A8Unorm, rune_gpu::TextureFormat::Rgba8Unorm, [rune_gpu::TextureFormat::Rgba8Unorm; 2], Format::Bgra, Format::Bgra, Transfer::Srgb, 1, true, false, true),
        (DRM_FORMAT_ABGR2101010, VkFormatTag::A2B10G10R10UnormPack32, rune_gpu::TextureFormat::Rgb10a2Unorm, [rune_gpu::TextureFormat::Rgb10a2Unorm; 2], Format::Bgra, Format::Bgra, Transfer::Srgb, 1, false, false, true),
        (DRM_FORMAT_XBGR2101010, VkFormatTag::A2B10G10R10UnormPack32, rune_gpu::TextureFormat::Rgb10a2Unorm, [rune_gpu::TextureFormat::Rgb10a2Unorm; 2], Format::Bgra, Format::Bgra, Transfer::Srgb, 1, true, false, true),
        (DRM_FORMAT_ARGB2101010, VkFormatTag::A2R10G10B10UnormPack32, rune_gpu::TextureFormat::Rgb10a2Unorm, [rune_gpu::TextureFormat::Rgb10a2Unorm; 2], Format::Bgra, Format::Bgra, Transfer::Srgb, 1, false, true, false),
        (DRM_FORMAT_XRGB2101010, VkFormatTag::A2R10G10B10UnormPack32, rune_gpu::TextureFormat::Rgb10a2Unorm, [rune_gpu::TextureFormat::Rgb10a2Unorm; 2], Format::Bgra, Format::Bgra, Transfer::Srgb, 1, true, true, false),
        (DRM_FORMAT_ABGR16161616F, VkFormatTag::R16G16B16A16Sfloat, rune_gpu::TextureFormat::Rgba16Float, [rune_gpu::TextureFormat::Rgba16Float; 2], Format::Rgba16Float, Format::Rgba16Float, Transfer::Linear, 1, false, false, true),
        (DRM_FORMAT_XBGR16161616F, VkFormatTag::R16G16B16A16Sfloat, rune_gpu::TextureFormat::Rgba16Float, [rune_gpu::TextureFormat::Rgba16Float; 2], Format::Rgba16Float, Format::Rgba16Float, Transfer::Linear, 1, true, false, true),
        (DRM_FORMAT_NV12, VkFormatTag::G8B8R82Plane420Unorm, rune_gpu::TextureFormat::NV12, [rune_gpu::TextureFormat::R8Unorm, rune_gpu::TextureFormat::Rg8Unorm], Format::Nv12Video, Format::Nv12Full, Transfer::Bt709, 2, false, false, false),
        (DRM_FORMAT_P010, VkFormatTag::G10X6B10X6R10X62Plane420Unorm3Pack16, rune_gpu::TextureFormat::P010, [rune_gpu::TextureFormat::R16Unorm, rune_gpu::TextureFormat::Rg16Unorm], Format::P010Video, Format::P010Full, Transfer::Bt709, 2, false, false, false),
        (DRM_FORMAT_XYUV8888, VkFormatTag::R8G8B8A8Unorm, rune_gpu::TextureFormat::Rgba8Unorm, [rune_gpu::TextureFormat::Rgba8Unorm; 2], Format::AyuvVideo, Format::AyuvFull, Transfer::Bt709, 1, false, false, true),
        (DRM_FORMAT_XVYU2101010, VkFormatTag::A2B10G10R10UnormPack32, rune_gpu::TextureFormat::Rgb10a2Unorm, [rune_gpu::TextureFormat::Rgb10a2Unorm; 2], Format::Y410Video, Format::Y410Full, Transfer::Bt709, 1, false, false, true),
    ];
    assert_eq!(cases.len(), SUPPORTED_FORMATS.len());
    for (fourcc, vk, hal, copy, fmt_vid, fmt_full, transfer, planes, opaque, swap_rb, direct_ok) in cases {
        let spec = lookup_format(fourcc).expect("supported fourcc");
        assert_eq!(spec.vk_format, vk);
        assert_eq!(spec.vk_format.can_direct_sample(), direct_ok);
        assert_eq!(spec.can_direct_sample(), direct_ok);
        let planar_ok = planes == 2;
        assert_eq!(spec.vk_format.can_direct_sample_planes(), planar_ok);
        assert_eq!(spec.can_direct_sample_planes(), planar_ok);
        assert_eq!(spec.can_any_direct_sample(), direct_ok || planar_ok);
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

    let single = [plane(0, 4096, DRM_FORMAT_MOD_INVALID, 4096 * 720, Some((1, 10)))];
    let err = validate_buffer_planes(&single, [1024, 720], DRM_FORMAT_ABGR8888).unwrap_err();
    assert!(err.contains("DRM_FORMAT_MOD_INVALID"), "unexpected error: {err}");

    let multi = [
        plane(0, 4096, DRM_FORMAT_MOD_INVALID, 4096 * 720, Some((1, 10))),
        plane(4096 * 720, 4096, DRM_FORMAT_MOD_INVALID, 4096 * 720 + 64, Some((1, 10))),
    ];
    assert!(validate_buffer_planes(&multi, [1024, 720], DRM_FORMAT_ABGR8888).is_err());

    let filtered = filter_supported_modifiers(&[
        copy_cand(DRM_FORMAT_MOD_INVALID, 1, true, true, false),
        copy_cand(MOD_INTEL_Y_TILED, 1, true, true, false),
    ]);
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].modifier, MOD_INTEL_Y_TILED);

    let poisoned = [copy_props(DRM_FORMAT_MOD_INVALID, 1, true, false)];
    let spec = lookup_format(DRM_FORMAT_ABGR8888).unwrap();
    let err = plan_import_binding(spec, DRM_FORMAT_MOD_INVALID, 1, true, &poisoned, base_features())
        .unwrap_err();
    assert!(err.contains("DRM_FORMAT_MOD_INVALID"), "unexpected error: {err}");

    let pairs = build_import_formats(base_features(), |_| &poisoned);
    assert!(pairs.is_empty());
}

#[test]
fn linear_validation_preserves_legacy_argb8888_and_covers_all_new_formats() {
    let ar24 = [plane(0, 1280 * 4, DRM_FORMAT_MOD_LINEAR, 1280 * 4 * 720, Some((7, 1)))];
    let v = validate_buffer_planes(&ar24, [1280, 720], DRM_FORMAT_ARGB8888).unwrap();
    assert_eq!(v.spec.fourcc, DRM_FORMAT_ARGB8888);
    assert_eq!(v.modifier, DRM_FORMAT_MOD_LINEAR);
    assert!(v.same_backing);
    assert_eq!(v.estimated_bytes, 1280 * 4 * 720);

    let ab24 = [plane(256, 4352, DRM_FORMAT_MOD_LINEAR, 256 + 4352 * 2424, Some((7, 2)))];
    let v = validate_buffer_planes(&ab24, [1080, 2424], DRM_FORMAT_ABGR8888).unwrap();
    assert_eq!(v.spec.hal_format, rune_gpu::TextureFormat::Rgba8Unorm);

    let f16_short = [plane(0, 64 * 4, DRM_FORMAT_MOD_LINEAR, 64 * 4 * 16, None)];
    assert!(validate_buffer_planes(&f16_short, [64, 16], DRM_FORMAT_ABGR16161616F).is_err());
    let f16_ok = [plane(0, 64 * 8, DRM_FORMAT_MOD_LINEAR, 64 * 8 * 16, None)];
    assert!(validate_buffer_planes(&f16_ok, [64, 16], DRM_FORMAT_ABGR16161616F).is_ok());

    let nv12_1plane = [plane(0, 64, DRM_FORMAT_MOD_LINEAR, 64 * 64, Some((7, 3)))];
    assert!(validate_buffer_planes(&nv12_1plane, [64, 64], DRM_FORMAT_NV12).is_err());
    let nv12_2plane = [
        plane(0, 64, DRM_FORMAT_MOD_LINEAR, 64 * 96, Some((7, 3))),
        plane(64 * 64, 64, DRM_FORMAT_MOD_LINEAR, 64 * 96, Some((7, 3))),
    ];
    let v = validate_buffer_planes(&nv12_2plane, [64, 64], DRM_FORMAT_NV12).unwrap();
    assert!(v.same_backing);
    assert_eq!(v.estimated_bytes, 64 * 96);
    assert!(validate_buffer_planes(&nv12_2plane, [63, 64], DRM_FORMAT_NV12).is_err());
    assert!(validate_buffer_planes(&nv12_2plane, [64, 63], DRM_FORMAT_NV12).is_err());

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
    assert_eq!(v.estimated_bytes, 64 * 2 * 96);
    assert_eq!(v.spec.plane_copy_extent([64, 48], 0), [64, 48]);
    assert_eq!(v.spec.plane_copy_extent([64, 48], 1), [32, 24]);

    let two_linear = [
        plane(0, 64 * 4, DRM_FORMAT_MOD_LINEAR, 64 * 4 * 16, Some((7, 6))),
        plane(0, 64, DRM_FORMAT_MOD_LINEAR, 1024, Some((7, 6))),
    ];
    assert!(validate_buffer_planes(&two_linear, [64, 16], DRM_FORMAT_ARGB8888).is_err());
}

#[test]
fn explicit_nonlinear_and_multiplane_modifiers_validate_properly() {
    let tiled = [plane(0, 4608, MOD_INTEL_Y_TILED, 4608 * 2432, Some((1, 42)))];
    let v = validate_buffer_planes(&tiled, [1080, 2424], DRM_FORMAT_ABGR8888).unwrap();
    assert_eq!(v.modifier, MOD_INTEL_Y_TILED);
    assert!(v.same_backing);

    let ccs_cc = [
        plane(0, 4096, MOD_INTEL_GEN12_RC_CCS_CC, 4096 * 1024 + 16384 + 64, Some((1, 99))),
        plane(4096 * 1024, 128, MOD_INTEL_GEN12_RC_CCS_CC, 4096 * 1024 + 16384 + 64, Some((1, 99))),
        plane(4096 * 1024 + 16384, 0, MOD_INTEL_GEN12_RC_CCS_CC, 4096 * 1024 + 16384 + 64, Some((1, 99))),
    ];
    let v = validate_buffer_planes(&ccs_cc, [1024, 1024], DRM_FORMAT_ABGR8888).unwrap();
    assert!(v.same_backing);
    assert_eq!(v.estimated_bytes, 4096 * 1024 + 16384 + 64);

    let afbc = [plane(0, 0, MOD_ARM_AFBC, 65536, Some((1, 77)))];
    assert!(validate_buffer_planes(&afbc, [128, 128], DRM_FORMAT_XBGR8888).is_ok());

    let bad_off = [plane(65536, 4096, MOD_AMD_GFX11_TILED, 65536, Some((1, 78)))];
    assert!(validate_buffer_planes(&bad_off, [128, 128], DRM_FORMAT_ABGR8888).is_err());

    let mismatch = [
        plane(0, 4096, MOD_INTEL_Y_TILED_CCS, 8192, Some((1, 80))),
        plane(4096, 64, MOD_INTEL_Y_TILED, 8192, Some((1, 80))),
    ];
    let err = validate_buffer_planes(&mismatch, [64, 64], DRM_FORMAT_ABGR8888).unwrap_err();
    assert!(err.contains("doesn't match plane 0 modifier"), "unexpected error: {err}");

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

    let neg_len = [plane(0, 64, DRM_FORMAT_MOD_LINEAR, -1, None)];
    assert!(validate_buffer_planes(&neg_len, [16, 1], DRM_FORMAT_ARGB8888).is_err());
    let zero_len = [plane(0, 64, MOD_INTEL_Y_TILED, 0, None)];
    assert!(validate_buffer_planes(&zero_len, [16, 1], DRM_FORMAT_ABGR8888).is_err());

    let short = [plane(16, 64, DRM_FORMAT_MOD_LINEAR, 16 + 64 * 4 - 1, None)];
    assert!(validate_buffer_planes(&short, [16, 4], DRM_FORMAT_ARGB8888).is_err());

    let huge = [plane(u32::MAX, u32::MAX, DRM_FORMAT_MOD_LINEAR, i64::MAX, None)];
    assert!(validate_buffer_planes(&huge, [1, MAX_DMABUF_DIM], DRM_FORMAT_ARGB8888).is_ok());
    let huge_short = [plane(u32::MAX, u32::MAX, DRM_FORMAT_MOD_LINEAR, 1_000_000, None)];
    assert!(validate_buffer_planes(&huge_short, [1, MAX_DMABUF_DIM], DRM_FORMAT_ARGB8888).is_err());

    assert!(checked_plane_span(0, u64::MAX, 2).unwrap_err().contains("overflows u64"));
    assert!(checked_plane_span(u64::MAX, 1, 1).unwrap_err().contains("overflows u64"));
    assert_eq!(checked_plane_span(10, 20, 3).unwrap(), 70);
}

#[test]
fn plan_import_binding_enforces_plane_count_disjoint_and_unlisted_modifiers() {
    let ab24 = lookup_format(DRM_FORMAT_ABGR8888).unwrap();
    let nv12 = lookup_format(DRM_FORMAT_NV12).unwrap();
    let mods = [
        copy_props(MOD_INTEL_Y_TILED, 1, true, false),
        copy_props(MOD_INTEL_Y_TILED_CCS, 2, true, true),
        copy_props(MOD_AMD_GFX11_TILED, 2, true, false),
        copy_props(MOD_ARM_AFBC, 2, false, true),
    ];

    assert_eq!(
        plan_import_binding(ab24, MOD_INTEL_Y_TILED, 1, true, &mods, base_features()).unwrap(),
        BindingPlan::SinglePlane
    );

    let err = plan_import_binding(ab24, MOD_INTEL_Y_TILED, 2, true, &mods, base_features()).unwrap_err();
    assert!(err.contains("expects 1 plane(s), got 2"), "{err}");
    let err = plan_import_binding(ab24, MOD_INTEL_Y_TILED_CCS, 1, true, &mods, base_features()).unwrap_err();
    assert!(err.contains("expects 2 plane(s), got 1"), "{err}");

    let err = plan_import_binding(ab24, DRM_FORMAT_MOD_LINEAR, 1, true, &mods, base_features()).unwrap_err();
    assert!(err.contains("isn't supported"), "{err}");

    assert_eq!(
        plan_import_binding(ab24, MOD_INTEL_Y_TILED_CCS, 2, true, &mods, base_features()).unwrap(),
        BindingPlan::NonDisjointMultiPlane
    );
    assert_eq!(
        plan_import_binding(ab24, MOD_INTEL_Y_TILED_CCS, 2, false, &mods, base_features()).unwrap(),
        BindingPlan::DisjointMultiPlane
    );
    let err = plan_import_binding(ab24, MOD_AMD_GFX11_TILED, 2, false, &mods, base_features()).unwrap_err();
    assert!(err.contains("DISJOINT"), "{err}");
    assert_eq!(
        plan_import_binding(ab24, MOD_ARM_AFBC, 2, true, &mods, base_features()).unwrap(),
        BindingPlan::DisjointMultiPlane
    );

    assert_eq!(barrier_aspects(ab24, BindingPlan::SinglePlane), BarrierAspects::Color);
    assert_eq!(barrier_aspects(ab24, BindingPlan::NonDisjointMultiPlane), BarrierAspects::Color);
    assert_eq!(barrier_aspects(ab24, BindingPlan::DisjointMultiPlane), BarrierAspects::Color);
    assert_eq!(barrier_aspects(nv12, BindingPlan::NonDisjointMultiPlane), BarrierAspects::Color);
    assert_eq!(barrier_aspects(nv12, BindingPlan::DisjointMultiPlane), BarrierAspects::Biplanar);
}

#[test]
fn plan_import_prefers_direct_sample_and_falls_back_to_copy_cleanly() {
    let both_1 = [ModifierProps {
        modifier: MOD_INTEL_Y_TILED,
        plane_count: 1,
        supports_non_disjoint: true,
        supports_disjoint: false,
        supports_sampled_non_disjoint: true,
        supports_sampled_disjoint: false,
    }];
    let copy_only_1 = [copy_props(DRM_FORMAT_MOD_LINEAR, 1, true, false)];
    let sampled_only_1 = [sampled_props(MOD_ARM_AFBC, 1, true, false)];
    let all_feats = base_features()
        | rune_gpu::Features::TEXTURE_FORMAT_NV12
        | rune_gpu::Features::TEXTURE_FORMAT_P010
        | rune_gpu::Features::TEXTURE_FORMAT_16BIT_NORM;

    // Direct-sampleable alpha formats select DirectSample { opaque_alpha: false }.
    for fourcc in [
        DRM_FORMAT_ARGB8888,
        DRM_FORMAT_ABGR8888,
        DRM_FORMAT_ABGR2101010,
        DRM_FORMAT_ABGR16161616F,
    ] {
        let spec = lookup_format(fourcc).unwrap();
        assert_eq!(
            plan_import(spec, MOD_INTEL_Y_TILED, 1, true, &both_1, all_feats, false).unwrap(),
            ImportPlan {
                binding: BindingPlan::SinglePlane,
                mode: ImportMode::DirectSample { opaque_alpha: false },
            }
        );
        // SAMPLED-only modifier (without TRANSFER_SRC) still imports directly.
        assert_eq!(
            plan_import(spec, MOD_ARM_AFBC, 1, true, &sampled_only_1, all_feats, false).unwrap(),
            ImportPlan {
                binding: BindingPlan::SinglePlane,
                mode: ImportMode::DirectSample { opaque_alpha: false },
            }
        );
        // TRANSFER_SRC-only modifier falls back to Copy.
        assert_eq!(
            plan_import(spec, DRM_FORMAT_MOD_LINEAR, 1, true, &copy_only_1, all_feats, false)
                .unwrap(),
            ImportPlan { binding: BindingPlan::SinglePlane, mode: ImportMode::Copy }
        );
    }

    // Direct-sampleable opaque XRGB/XBGR formats use DirectSample { opaque_alpha: true } (swizzle).
    for fourcc in [
        DRM_FORMAT_XRGB8888,
        DRM_FORMAT_XBGR8888,
        DRM_FORMAT_XBGR2101010,
        DRM_FORMAT_XBGR16161616F,
    ] {
        let spec = lookup_format(fourcc).unwrap();
        assert_eq!(
            plan_import(spec, MOD_INTEL_Y_TILED, 1, true, &both_1, all_feats, false).unwrap(),
            ImportPlan {
                binding: BindingPlan::SinglePlane,
                mode: ImportMode::DirectSample { opaque_alpha: true },
            }
        );
    }

    // AR30/XR30 (R<->B swizzle) always use Copy fallback.
    for fourcc in [DRM_FORMAT_ARGB2101010, DRM_FORMAT_XRGB2101010] {
        let spec = lookup_format(fourcc).unwrap();
        assert_eq!(
            plan_import(spec, MOD_INTEL_Y_TILED, 1, true, &both_1, all_feats, false).unwrap(),
            ImportPlan { binding: BindingPlan::SinglePlane, mode: ImportMode::Copy }
        );
        // SAMPLED-only modifier without TRANSFER_SRC cannot import AR30/XR30.
        assert!(
            plan_import(spec, MOD_ARM_AFBC, 1, true, &sampled_only_1, all_feats, false).is_err()
        );
    }
    let both_2 = [ModifierProps {
        modifier: MOD_INTEL_Y_TILED_CCS,
        plane_count: 2,
        supports_non_disjoint: true,
        supports_disjoint: true,
        supports_sampled_non_disjoint: true,
        supports_sampled_disjoint: true,
    }];
    let copy_only_2 = [copy_props(DRM_FORMAT_MOD_LINEAR, 2, true, true)];
    let sampled_only_2 = [sampled_props(MOD_ARM_AFBC, 2, true, true)];
    // NV12/P010 direct-sample via per-plane views when probed, and fall back to Copy otherwise.
    for fourcc in [DRM_FORMAT_NV12, DRM_FORMAT_P010] {
        let spec = lookup_format(fourcc).unwrap();
        assert_eq!(
            plan_import(spec, MOD_INTEL_Y_TILED_CCS, 2, true, &both_2, all_feats, false).unwrap(),
            ImportPlan {
                binding: BindingPlan::NonDisjointMultiPlane,
                mode: ImportMode::DirectSamplePlanes,
            }
        );
        assert_eq!(
            plan_import(spec, MOD_INTEL_Y_TILED_CCS, 2, false, &both_2, all_feats, false).unwrap(),
            ImportPlan {
                binding: BindingPlan::DisjointMultiPlane,
                mode: ImportMode::DirectSamplePlanes,
            }
        );
        assert_eq!(
            plan_import(spec, DRM_FORMAT_MOD_LINEAR, 2, true, &copy_only_2, all_feats, false)
                .unwrap(),
            ImportPlan { binding: BindingPlan::NonDisjointMultiPlane, mode: ImportMode::Copy }
        );
        assert_eq!(
            plan_import(spec, MOD_ARM_AFBC, 2, false, &sampled_only_2, all_feats, false).unwrap(),
            ImportPlan {
                binding: BindingPlan::DisjointMultiPlane,
                mode: ImportMode::DirectSamplePlanes,
            }
        );
        // prefer_copy(true) chooses Copy when TRANSFER_SRC is importable, and falls back to
        // DirectSamplePlanes on SAMPLED-only modifiers instead of failing.
        assert_eq!(
            plan_import(spec, MOD_INTEL_Y_TILED_CCS, 2, true, &both_2, all_feats, true).unwrap(),
            ImportPlan { binding: BindingPlan::NonDisjointMultiPlane, mode: ImportMode::Copy }
        );
        assert_eq!(
            plan_import(spec, MOD_ARM_AFBC, 2, true, &sampled_only_2, all_feats, true).unwrap(),
            ImportPlan {
                binding: BindingPlan::NonDisjointMultiPlane,
                mode: ImportMode::DirectSamplePlanes,
            }
        );
    }

    // Multi-plane direct sample with non-disjoint sampled + disjoint copy falls back to Copy
    // when planes come from distinct fds (`same_backing == false`), and uses DirectSample when
    // planes share one fd (`same_backing == true`).
    let asymmetric_2 = [ModifierProps {
        modifier: MOD_AMD_GFX11_TILED,
        plane_count: 2,
        supports_non_disjoint: true,
        supports_disjoint: true,
        supports_sampled_non_disjoint: true,
        supports_sampled_disjoint: false,
    }];
    let ab24 = lookup_format(DRM_FORMAT_ABGR8888).unwrap();
    assert_eq!(
        plan_import(ab24, MOD_AMD_GFX11_TILED, 2, true, &asymmetric_2, all_feats, false).unwrap(),
        ImportPlan {
            binding: BindingPlan::NonDisjointMultiPlane,
            mode: ImportMode::DirectSample { opaque_alpha: false },
        }
    );
    assert_eq!(
        plan_import(ab24, MOD_AMD_GFX11_TILED, 2, false, &asymmetric_2, all_feats, false).unwrap(),
        ImportPlan { binding: BindingPlan::DisjointMultiPlane, mode: ImportMode::Copy }
    );
    assert_eq!(
        plan_import(ab24, MOD_AMD_GFX11_TILED, 2, true, &asymmetric_2, all_feats, true).unwrap(),
        ImportPlan { binding: BindingPlan::NonDisjointMultiPlane, mode: ImportMode::Copy }
    );
    assert_eq!(
        plan_import(ab24, MOD_ARM_AFBC, 1, true, &sampled_only_1, all_feats, true).unwrap(),
        ImportPlan {
            binding: BindingPlan::SinglePlane,
            mode: ImportMode::DirectSample { opaque_alpha: false },
        }
    );
    let nv12 = lookup_format(DRM_FORMAT_NV12).unwrap();
    assert_eq!(
        plan_import(nv12, MOD_AMD_GFX11_TILED, 2, false, &asymmetric_2, all_feats, false).unwrap(),
        ImportPlan { binding: BindingPlan::DisjointMultiPlane, mode: ImportMode::Copy }
    );
}

#[test]
fn biplanar_direct_sample_probe_requires_all_vulkan_prerequisites() {
    assert!(can_probe_biplanar_direct_sample(true, true, true, true));
    assert!(!can_probe_biplanar_direct_sample(false, true, true, true));
    assert!(!can_probe_biplanar_direct_sample(true, false, true, true));
    assert!(!can_probe_biplanar_direct_sample(true, true, false, true));
    assert!(!can_probe_biplanar_direct_sample(true, true, true, false));
}

#[test]
fn feature_gating_controls_import_formats_and_plan_binding() {
    let linear_1 = [copy_props(DRM_FORMAT_MOD_LINEAR, 1, true, false)];
    let linear_2 = [copy_props(DRM_FORMAT_MOD_LINEAR, 2, true, true)];
    let lookup = |tag: VkFormatTag| match tag {
        VkFormatTag::G8B8R82Plane420Unorm | VkFormatTag::G10X6B10X6R10X62Plane420Unorm3Pack16 => {
            linear_2.as_slice()
        }
        _ => linear_1.as_slice(),
    };

    assert!(build_import_formats(rune_gpu::Features::empty(), lookup).is_empty());
    assert!(check_format_features(lookup_format(DRM_FORMAT_ARGB8888).unwrap(), rune_gpu::Features::empty()).is_err());

    let base_pairs = build_import_formats(base_features(), lookup);
    assert_eq!(base_pairs.len(), 12);
    assert!(base_pairs.contains(&(DRM_FORMAT_XYUV8888, DRM_FORMAT_MOD_LINEAR)));
    assert!(base_pairs.contains(&(DRM_FORMAT_XVYU2101010, DRM_FORMAT_MOD_LINEAR)));
    assert!(base_pairs.contains(&(DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR)));
    assert!(base_pairs.contains(&(DRM_FORMAT_ABGR8888, DRM_FORMAT_MOD_LINEAR)));
    assert!(base_pairs.contains(&(DRM_FORMAT_XRGB8888, DRM_FORMAT_MOD_LINEAR)));
    assert!(base_pairs.contains(&(DRM_FORMAT_XBGR8888, DRM_FORMAT_MOD_LINEAR)));
    assert!(base_pairs.contains(&(DRM_FORMAT_ABGR2101010, DRM_FORMAT_MOD_LINEAR)));
    assert!(base_pairs.contains(&(DRM_FORMAT_ARGB2101010, DRM_FORMAT_MOD_LINEAR)));
    assert!(base_pairs.contains(&(DRM_FORMAT_ABGR16161616F, DRM_FORMAT_MOD_LINEAR)));
    assert!(!base_pairs.iter().any(|(f, _)| *f == DRM_FORMAT_NV12 || *f == DRM_FORMAT_P010));

    // SAMPLED-only modifier is advertised for direct-sampleable formats (including NV12/P010 when
    // per-plane sampling was probed as supported), never AR30/XR30.
    let sampled_only = [sampled_props(MOD_ARM_AFBC, 1, true, false)];
    let sampled_only_2 = [sampled_props(MOD_ARM_AFBC, 2, true, false)];
    let all_feats = base_features()
        | rune_gpu::Features::TEXTURE_FORMAT_NV12
        | rune_gpu::Features::TEXTURE_FORMAT_P010
        | rune_gpu::Features::TEXTURE_FORMAT_16BIT_NORM;
    let sampled_pairs = build_import_formats(all_feats, |tag| {
        if tag.can_direct_sample_planes() {
            sampled_only_2.as_slice()
        } else {
            sampled_only.as_slice()
        }
    });
    assert_eq!(sampled_pairs.len(), 12);
    assert!(sampled_pairs.contains(&(DRM_FORMAT_XYUV8888, MOD_ARM_AFBC)));
    assert!(sampled_pairs.contains(&(DRM_FORMAT_XVYU2101010, MOD_ARM_AFBC)));
    assert!(sampled_pairs.contains(&(DRM_FORMAT_ARGB8888, MOD_ARM_AFBC)));
    assert!(sampled_pairs.contains(&(DRM_FORMAT_XRGB8888, MOD_ARM_AFBC)));
    assert!(sampled_pairs.contains(&(DRM_FORMAT_NV12, MOD_ARM_AFBC)));
    assert!(sampled_pairs.contains(&(DRM_FORMAT_P010, MOD_ARM_AFBC)));
    assert!(!sampled_pairs.iter().any(|(f, _)| {
        matches!(*f, DRM_FORMAT_ARGB2101010 | DRM_FORMAT_XRGB2101010)
    }));

    let nv12_spec = lookup_format(DRM_FORMAT_NV12).unwrap();
    assert!(plan_import_binding(nv12_spec, DRM_FORMAT_MOD_LINEAR, 2, true, &linear_2, base_features()).is_err());
    let with_nv12 = base_features() | rune_gpu::Features::TEXTURE_FORMAT_NV12;
    assert!(plan_import_binding(nv12_spec, DRM_FORMAT_MOD_LINEAR, 2, true, &linear_2, with_nv12).is_ok());
    assert!(build_import_formats(with_nv12, lookup).contains(&(DRM_FORMAT_NV12, DRM_FORMAT_MOD_LINEAR)));

    let p010_spec = lookup_format(DRM_FORMAT_P010).unwrap();
    let only_p010 = base_features() | rune_gpu::Features::TEXTURE_FORMAT_P010;
    let only_16norm = base_features() | rune_gpu::Features::TEXTURE_FORMAT_16BIT_NORM;
    let both_p010 = only_p010 | rune_gpu::Features::TEXTURE_FORMAT_16BIT_NORM;
    assert!(check_format_features(p010_spec, only_p010).is_err());
    assert!(check_format_features(p010_spec, only_16norm).is_err());
    assert!(!build_import_formats(only_p010, lookup).iter().any(|(f, _)| *f == DRM_FORMAT_P010));
    assert!(!build_import_formats(only_16norm, lookup).iter().any(|(f, _)| *f == DRM_FORMAT_P010));
    assert!(plan_import_binding(p010_spec, DRM_FORMAT_MOD_LINEAR, 2, true, &linear_2, both_p010).is_ok());
    assert!(build_import_formats(both_p010, lookup).contains(&(DRM_FORMAT_P010, DRM_FORMAT_MOD_LINEAR)));

    // Packed 4:4:4 formats accept odd dimensions on a single 4 B/px linear plane.
    let odd_plane = [PlaneMeta { offset: 0, stride: 24, modifier: DRM_FORMAT_MOD_LINEAR, fd_len: 120, dev_ino: Some((1, 99)) }];
    assert!(validate_buffer_planes(&odd_plane, [6, 5], DRM_FORMAT_XYUV8888).is_ok());
    assert!(validate_buffer_planes(&odd_plane, [6, 5], DRM_FORMAT_XVYU2101010).is_ok());
}

#[test]
fn filter_supported_modifiers_preserves_order_dedups_and_rejects_unusable_entries() {
    let raw = [
        copy_cand(1, 0, true, true, false),
        copy_cand(2, 5, true, true, false),
        copy_cand(3, 1, false, true, false),
        copy_cand(4, 1, true, false, false),
        copy_cand(DRM_FORMAT_MOD_INVALID, 1, true, true, true),
        // SAMPLED-only (no TRANSFER_SRC) -> kept with sampled flags set.
        RawModifierCandidate {
            modifier: MOD_ARM_AFBC,
            plane_count: 1,
            has_transfer_src: false,
            importable_non_disjoint: false,
            importable_disjoint: false,
            has_sampled_linear: true,
            sampled_non_disjoint: true,
            sampled_disjoint: false,
        },
        // Valid tiled (both copy and sampled) -> kept second.
        RawModifierCandidate {
            modifier: MOD_AMD_GFX11_TILED,
            plane_count: 2,
            has_transfer_src: true,
            importable_non_disjoint: true,
            importable_disjoint: true,
            has_sampled_linear: true,
            sampled_non_disjoint: true,
            sampled_disjoint: false,
        },
        // Duplicate of MOD_AMD_GFX11_TILED -> skipped.
        copy_cand(MOD_AMD_GFX11_TILED, 1, true, true, false),
        // Valid linear (copy-only) -> kept third, order preserved.
        copy_cand(DRM_FORMAT_MOD_LINEAR, 1, true, true, false),
    ];
    let filtered = filter_supported_modifiers(&raw);
    assert_eq!(
        filtered,
        vec![
            sampled_props(MOD_ARM_AFBC, 1, true, false),
            ModifierProps {
                modifier: MOD_AMD_GFX11_TILED,
                plane_count: 2,
                supports_non_disjoint: true,
                supports_disjoint: true,
                supports_sampled_non_disjoint: true,
                supports_sampled_disjoint: false,
            },
            copy_props(DRM_FORMAT_MOD_LINEAR, 1, true, false),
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
