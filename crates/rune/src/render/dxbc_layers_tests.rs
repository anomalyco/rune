//! Windows DX12 precompiled `.dxbc` freshness, passthrough load, and pipeline integration tests
//! for drop-shadow (`alpha_blur` + `composite`), inline `cutout`, and `motion_blur` layers.

#![allow(unsafe_code)]

use super::tests::{PairedDxbcExpect, capture, verify_paired_dxbc};

#[test]
fn drop_shadow_cutout_motion_blur_dxbc_is_fresh() {
    capture();
    let Some(gpu) = crate::render::Gpu::test_headless() else {
        return;
    };
    let renderer = crate::render::Renderer::new(&gpu.device, rune_gpu::TextureFormat::Bgra8Unorm);

    verify_paired_dxbc(
        PairedDxbcExpect {
            name: "drop_shadow_alpha_blur",
            vs_entry: "vs",
            fs_entry: "fs",
            wgsl: crate::render::drop_shadow_alpha_blur_wgsl,
            abi_now: crate::render::drop_shadow_alpha_blur_abi_hash(),
            blobs: super::drop_shadow_alpha_blur_blobs().unwrap_or([&[]; 2]),
            fresh: super::DROP_SHADOW_ALPHA_BLUR_FRESH,
            rec_wgsl: super::DROP_SHADOW_ALPHA_BLUR_DXBC_WGSL_BLAKE3,
            rec_vs: super::DROP_SHADOW_ALPHA_BLUR_DXBC_VS_BLAKE3,
            rec_fs: super::DROP_SHADOW_ALPHA_BLUR_DXBC_FS_BLAKE3,
            rec_abi: super::DROP_SHADOW_ALPHA_BLUR_DXBC_ABI_FNV64,
        },
        || renderer.make_drop_shadow_alpha_blur(&gpu.device),
    );
    verify_paired_dxbc(
        PairedDxbcExpect {
            name: "drop_shadow_composite",
            vs_entry: "vs",
            fs_entry: "fs",
            wgsl: &crate::render::drop_shadow_composite_wgsl(),
            abi_now: crate::render::drop_shadow_composite_abi_hash(),
            blobs: super::drop_shadow_composite_blobs().unwrap_or([&[]; 2]),
            fresh: super::DROP_SHADOW_COMPOSITE_FRESH,
            rec_wgsl: super::DROP_SHADOW_COMPOSITE_DXBC_WGSL_BLAKE3,
            rec_vs: super::DROP_SHADOW_COMPOSITE_DXBC_VS_BLAKE3,
            rec_fs: super::DROP_SHADOW_COMPOSITE_DXBC_FS_BLAKE3,
            rec_abi: super::DROP_SHADOW_COMPOSITE_DXBC_ABI_FNV64,
        },
        || renderer.make_drop_shadow_composite(&gpu.device),
    );
    verify_paired_dxbc(
        PairedDxbcExpect {
            name: "cutout",
            vs_entry: "vs",
            fs_entry: "fs",
            wgsl: &crate::render::cutout_wgsl(),
            abi_now: crate::render::cutout_abi_hash(),
            blobs: super::cutout_blobs().unwrap_or([&[]; 2]),
            fresh: super::CUTOUT_FRESH,
            rec_wgsl: super::CUTOUT_DXBC_WGSL_BLAKE3,
            rec_vs: super::CUTOUT_DXBC_VS_BLAKE3,
            rec_fs: super::CUTOUT_DXBC_FS_BLAKE3,
            rec_abi: super::CUTOUT_DXBC_ABI_FNV64,
        },
        || renderer.make_cutout(&gpu.device),
    );
    verify_paired_dxbc(
        PairedDxbcExpect {
            name: "motion_blur",
            vs_entry: "vs",
            fs_entry: "fs",
            wgsl: &crate::render::motion_blur_wgsl(),
            abi_now: crate::render::motion_blur_abi_hash(),
            blobs: super::motion_blur_blobs().unwrap_or([&[]; 2]),
            fresh: super::MOTION_BLUR_FRESH,
            rec_wgsl: super::MOTION_BLUR_DXBC_WGSL_BLAKE3,
            rec_vs: super::MOTION_BLUR_DXBC_VS_BLAKE3,
            rec_fs: super::MOTION_BLUR_DXBC_FS_BLAKE3,
            rec_abi: super::MOTION_BLUR_DXBC_ABI_FNV64,
        },
        || renderer.make_motion_blur(&gpu.device),
    );
}

#[test]
fn drop_shadow_cutout_motion_blur_dxbc_loads_and_builds_pipelines() {
    let Some(gpu) = crate::render::Gpu::test_headless() else {
        return;
    };
    let cases: [(
        &str,
        [&[u8]; 2],
        bool,
        fn(&rune_gpu::Device, &str) -> Option<super::Shaders>,
        String,
    ); 4] = [
        (
            "drop_shadow_alpha_blur",
            super::drop_shadow_alpha_blur_blobs().expect("DROP_SHADOW_ALPHA_BLUR DXBC"),
            super::DROP_SHADOW_ALPHA_BLUR_FRESH,
            super::drop_shadow_alpha_blur,
            crate::render::drop_shadow_alpha_blur_wgsl.to_owned(),
        ),
        (
            "drop_shadow_composite",
            super::drop_shadow_composite_blobs().expect("DROP_SHADOW_COMPOSITE DXBC"),
            super::DROP_SHADOW_COMPOSITE_FRESH,
            super::drop_shadow_composite,
            crate::render::drop_shadow_composite_wgsl(),
        ),
        (
            "cutout",
            super::cutout_blobs().expect("CUTOUT DXBC"),
            super::CUTOUT_FRESH,
            super::cutout,
            crate::render::cutout_wgsl(),
        ),
        (
            "motion_blur",
            super::motion_blur_blobs().expect("MOTION_BLUR DXBC"),
            super::MOTION_BLUR_FRESH,
            super::motion_blur,
            crate::render::motion_blur_wgsl(),
        ),
    ];
    for (name, [vs, fs], fresh, load, wgsl) in cases {
        assert!(
            !vs.is_empty() && vs.starts_with(b"DXBC"),
            "{name}.vs.dxbc magic"
        );
        assert!(
            !fs.is_empty() && fs.starts_with(b"DXBC"),
            "{name}.fs.dxbc magic"
        );
        assert!(fresh, "{name} DXBC must be fresh");
        assert!(load(&gpu.device, &wgsl).is_some(), "{name} DXBC must load");
        assert!(
            super::with_dxbc_enabled(false, || load(&gpu.device, &wgsl)).is_none(),
            "{name} must honor disable toggle",
        );
    }

    let format = rune_gpu::TextureFormat::Bgra8Unorm;
    let r = crate::render::Renderer::new(&gpu.device, format);

    let mut ds = crate::render::layers::drop_shadow::DropShadowPipelines::new_with_key(
        &gpu.device,
        &r.bind_layout,
        Some(r.uber_key),
    );
    ds.ensure_blur_pipeline(&gpu.device);
    ds.ensure_composite(&gpu.device, format, crate::render::BlendMode::Normal);
    assert_eq!(
        ds.used_precompiled_dxbc(),
        (true, true),
        "drop shadow must build from precompiled DXBC"
    );
    ds.drop_shader_modules();
    assert_eq!(ds.has_shader_modules(), (false, false));

    let mut cutout = crate::render::layers::cutout::InlineCutoutPipelines::new_with_key(
        &gpu.device,
        &r.bind_layout,
        Some(r.uber_key),
    );
    cutout.ensure(&gpu.device, format);
    assert!(
        cutout.used_precompiled_dxbc(),
        "cutout must build from precompiled DXBC"
    );
    cutout.drop_shader_module();
    assert!(!cutout.has_shader_module());

    let mut mb = crate::render::layers::motion_blur::MotionBlurPipelines::new_with_key(
        &gpu.device,
        &r.bind_layout,
        Some(r.uber_key),
    );
    mb.ensure(&gpu.device, format, crate::render::BlendMode::Normal);
    assert!(
        mb.used_precompiled_dxbc(),
        "motion blur must build from precompiled DXBC"
    );
    mb.drop_shader_module();
    assert!(!mb.has_shader_module());
}
