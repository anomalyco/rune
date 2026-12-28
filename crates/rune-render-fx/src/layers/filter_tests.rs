//! Unit tests for `layers::filter` sampler selection, mip-level counts, planner pool separation,
//! rotation-to-affine conversion, and filtered WGSL invariants.

use std::f32::consts::FRAC_PI_2;
use std::sync::atomic::{AtomicBool, Ordering};

use super::{
    FILTERED_WGSL, FilteredAffinePipelines, apply_mip_generation_outcome,
    apply_nested_mip_outcome, backend_supports_runtime_wgsl, cache_ready_for_mips,
    cache_ready_with_children, downgrade_filtered_layers, filtered_source, mip_sampler_anisotropy,
    mip_sampler_descriptor, rotate_to_affine, uses_mip0_fallback,
};
use crate::layers::cutout::InlineCutout;
use crate::layers::encode::mip_guard::MipDegradedSet;
use crate::layers::plan::{Describe, Disposition, Held, Kept, Layer, Move, Planned, Planner, Pools};
use crate::{Blend, BlendMode, LayerFilter, NO_CLIP, layer_mip_level_count, mip_chain_bytes};

#[derive(Clone, Copy)]
struct TestHeld(Held);

impl Describe for TestHeld {
    fn held(&self) -> Held {
        self.0
    }
}

fn test_layer(w: f32, h: f32, filter: LayerFilter, mips: bool, cache: Option<(u64, u64)>) -> Layer {
    let rect = [0.0, 0.0, w, h];
    Layer {
        begin: 0,
        end: 2,
        parent: None,
        edges: rect,
        vis: rect,
        clip: NO_CLIP,
        limit: rect,
        fade: [0; 4],
        opacity: 0.5,
        blend: Blend::SourceOver,
        blend_mode: BlendMode::Normal,
        isolated: false,
        filter,
        mips,
        blur: 0.0,
        blur_atlas: false,
        shader: None,
        mask: None,
        motion_blur: None,
        motion_blur_reach: [0.0; 2],
        scroll_fade_blur: None,
        drop_shadow: None,
        drop_shadow_reach: [0.0; 4], render_effect: None, render_effect_reach: [0.0; 4],
        fade_stops: None,
        support: 0.0,
        cache,
        cached_hit: false,
        planned: Planned::Inline,
        turn: None,
        free: false,
        hw_bilinear: false,
        frame: rect,
        hole: [0.0; 4],
        inline_cutout: InlineCutout::None, dither: Default::default(),
    }
}

#[test]
fn mip_sampler_selection_matches_backend_anisotropy_guarantees() {
    for backend in [
        rune_gpu::Backend::Metal,
        rune_gpu::Backend::Dx12,
        rune_gpu::Backend::BrowserWebGpu,
    ] {
        assert_eq!(mip_sampler_anisotropy(backend), 16, "{backend:?}");
        let desc = mip_sampler_descriptor(backend);
        assert_eq!(desc.mag_filter, rune_gpu::FilterMode::Linear);
        assert_eq!(desc.min_filter, rune_gpu::FilterMode::Linear);
        assert_eq!(desc.mipmap_filter, rune_gpu::MipmapFilterMode::Linear);
        assert_eq!(desc.address_mode_u, rune_gpu::AddressMode::ClampToEdge);
        assert_eq!(desc.address_mode_v, rune_gpu::AddressMode::ClampToEdge);
        assert_eq!(desc.address_mode_w, rune_gpu::AddressMode::ClampToEdge);
        assert_eq!(desc.anisotropy_clamp, 16);
    }
    for backend in [
        rune_gpu::Backend::Vulkan,
        rune_gpu::Backend::Gl,
        rune_gpu::Backend::Noop,
    ] {
        assert_eq!(mip_sampler_anisotropy(backend), 1, "{backend:?}");
        let desc = mip_sampler_descriptor(backend);
        assert_eq!(desc.mag_filter, rune_gpu::FilterMode::Linear);
        assert_eq!(desc.min_filter, rune_gpu::FilterMode::Linear);
        assert_eq!(desc.mipmap_filter, rune_gpu::MipmapFilterMode::Linear);
        assert_eq!(desc.anisotropy_clamp, 1);
    }
}

#[test]
fn uses_filtered_composite_routes_only_non_default_standard_layers() {
    assert!(!test_layer(64.0, 64.0, LayerFilter::Linear, false, None).uses_filtered_composite());
    assert!(test_layer(64.0, 64.0, LayerFilter::Nearest, false, None).uses_filtered_composite());
    assert!(test_layer(64.0, 64.0, LayerFilter::Sharp, false, None).uses_filtered_composite());
    assert!(test_layer(64.0, 64.0, LayerFilter::Linear, true, None).uses_filtered_composite());

    let mut masked = test_layer(64.0, 64.0, LayerFilter::Nearest, true, None);
    masked.mask = Some(0);
    assert!(!masked.uses_filtered_composite());

    let mut shadowed = test_layer(64.0, 64.0, LayerFilter::Sharp, false, None);
    shadowed.drop_shadow = Some(0);
    assert!(!shadowed.uses_filtered_composite());

    let mut blurred = test_layer(64.0, 64.0, LayerFilter::Nearest, false, None);
    blurred.motion_blur = Some(0);
    assert!(!blurred.uses_filtered_composite());
}

#[test]
fn planner_separates_mipped_and_unmipped_spares_and_retained_caches() {
    let mut planner = Planner::default();
    let plain_spare = [TestHeld(Held {
        size: [64, 64],
        bytes: 64 * 64 * 4,
        cache: None,
        last_used: 1,
        content: [0.0; 2],
        mipped: false,
    })];
    let slots: [Option<TestHeld>; 1] = [None];
    let mipped_layer = [test_layer(64.0, 64.0, LayerFilter::Linear, true, None)];
    planner.decide(
        &mipped_layer,
        &Pools { slots: &slots, retained: &[], spare: &plain_spare, bpp: 4 },
        1024 * 1024,
        true,
        4096,
        4096,
    );
    assert!(
        planner.moves.contains(&Move::Create { slot: 0, size: [64, 64] }),
        "mipped layer must not claim unmipped spare: {:?}",
        planner.moves
    );

    let levels = layer_mip_level_count(64, 64);
    assert_eq!(levels, 7);
    let mipped_bytes = mip_chain_bytes(64, 64, levels, 1, 4);
    assert!(mipped_bytes > 64 * 64 * 4);
    let mipped_spare = [TestHeld(Held {
        size: [64, 64],
        bytes: mipped_bytes,
        cache: None,
        last_used: 1,
        content: [0.0; 2],
        mipped: true,
    })];
    planner.decide(
        &mipped_layer,
        &Pools { slots: &slots, retained: &[], spare: &mipped_spare, bpp: 4 },
        1024 * 1024,
        true,
        4096,
        4096,
    );
    assert!(
        planner.moves.contains(&Move::Set { slot: 0, from: Kept::Spare(0) }),
        "mipped layer reuses matching mipped spare: {:?}",
        planner.moves
    );

    // An unmipped retained cache must miss when the layer turns on mips (even with the same key).
    let retained_plain = [TestHeld(Held {
        size: [64, 64],
        bytes: 64 * 64 * 4,
        cache: Some((7, 99)),
        last_used: 1,
        content: [64.0, 64.0],
        mipped: false,
    })];
    let cached_mipped = [test_layer(64.0, 64.0, LayerFilter::Linear, true, Some((7, 99)))];
    planner.decide(
        &cached_mipped,
        &Pools { slots: &slots, retained: &retained_plain, spare: &[], bpp: 4 },
        1024 * 1024,
        true,
        4096,
        4096,
    );
    assert!(matches!(planner.dispositions[0], Disposition::Render { .. }));
    assert!(planner.moves.contains(&Move::Create { slot: 0, size: [64, 64] }));
}

#[test]
fn rotate_to_affine_matches_quarter_turn_about_pivot() {
    let [a, b, c, d, tx, ty] = rotate_to_affine(FRAC_PI_2, [10.0, 20.0]);
    let (x, y) = (15.0_f32, 20.0_f32);
    let sx = a * x + b * y + tx;
    let sy = c * x + d * y + ty;
    assert!((sx - 10.0).abs() < 1e-5, "sx={sx}");
    assert!((sy - 25.0).abs() < 1e-5, "sy={sy}");
}

#[test]
fn filtered_wgsl_preserves_uniform_derivatives_and_avoids_reserved_filter_ident() {
    let src = filtered_source();
    assert!(src.contains("clip_alpha_stops"));
    assert!(FILTERED_WGSL.contains("textureSampleGrad"));
    assert!(!FILTERED_WGSL.contains("let filter ="));
    let dpdx_pos = FILTERED_WGSL.find("dpdx(p)").expect("dpdx(p)");
    let dpdy_pos = FILTERED_WGSL.find("dpdy(p)").expect("dpdy(p)");
    let discard_pos = FILTERED_WGSL.find("discard;").expect("discard;");
    assert!(dpdx_pos < discard_pos && dpdy_pos < discard_pos);
}

#[test]
fn runtime_wgsl_availability_gates_direct_native_backends() {
    for backend in [
        rune_gpu::Backend::Metal,
        rune_gpu::Backend::Dx12,
        rune_gpu::Backend::Vulkan,
    ] {
        assert!(!backend_supports_runtime_wgsl(backend, false), "{backend:?}");
        assert!(backend_supports_runtime_wgsl(backend, true), "{backend:?}");
    }
    for backend in [
        rune_gpu::Backend::BrowserWebGpu,
        rune_gpu::Backend::Gl,
        rune_gpu::Backend::Noop,
    ] {
        assert!(backend_supports_runtime_wgsl(backend, false), "{backend:?}");
        assert!(backend_supports_runtime_wgsl(backend, true), "{backend:?}");
    }
}

#[test]
fn unavailable_filtered_pipelines_stay_cached_and_downgrade_plan() {
    let mut cache = FilteredAffinePipelines::unavailable();
    assert!(cache.is_unavailable());
    assert!(cache.get(rune_gpu::TextureFormat::Rgba8Unorm, BlendMode::Normal).is_none());
    cache.drop_shader_module();
    assert!(cache.is_unavailable(), "dropping shader module must not clear unavailable flag");

    let mut plan = [
        test_layer(64.0, 64.0, LayerFilter::Nearest, false, None),
        test_layer(64.0, 64.0, LayerFilter::Sharp, true, Some((1, 2))),
        test_layer(64.0, 64.0, LayerFilter::Linear, true, None),
    ];
    downgrade_filtered_layers(&mut plan);
    for layer in &plan {
        assert_eq!(layer.filter, LayerFilter::Linear);
        assert!(!layer.mips);
        assert!(!layer.uses_filtered_composite());
    }
}

#[test]
fn mip_generation_failure_marks_mip0_fallback_and_blocks_caching() {
    let mips_valid = AtomicBool::new(true);
    let sync = crate::layers::encode::TargetEncodeSync::default();

    // A failure on a multi-mip target must clear stale `mips_valid = true`, leave `encode_sync`
    // unconfirmed/unrecorded, route sampling to mip-0 fallback, and block cache retention.
    assert!(!apply_mip_generation_outcome(&mips_valid, &sync, true, false));
    assert!(!mips_valid.load(Ordering::Acquire));
    assert!(!sync.is_confirmed());
    assert!(!sync.has_unsubmitted());
    assert!(uses_mip0_fallback(true, &mips_valid));
    assert!(!cache_ready_for_mips(4, &mips_valid));

    // Succeeding restores `mips_valid`, full mip-chain sampling, and cache readiness.
    assert!(apply_mip_generation_outcome(&mips_valid, &sync, true, true));
    assert!(mips_valid.load(Ordering::Acquire));
    assert!(!uses_mip0_fallback(true, &mips_valid));
    assert!(cache_ready_for_mips(4, &mips_valid));

    // Targets without mip generation clear `mips_valid` without failing encode, and single-mip
    // targets stay cache-ready without requesting a mip-0 fallback bind group.
    assert!(apply_mip_generation_outcome(&mips_valid, &sync, false, false));
    assert!(!mips_valid.load(Ordering::Acquire));
    assert!(!uses_mip0_fallback(false, &mips_valid));
    assert!(cache_ready_for_mips(1, &mips_valid));
}

#[cfg(not(target_arch = "wasm32"))]
fn test_device_and_queue() -> Option<(rune_gpu::Device, rune_gpu::Queue)> {
    let (opts, desc) = (
        rune_gpu::RequestAdapterOptions::default(),
        rune_gpu::DeviceDescriptor::default(),
    );
    let inst = rune_gpu::Instance::new(rune_gpu::InstanceDescriptor::new_without_display_handle());
    if let Ok(a) = rune_core::task::block_on(inst.request_adapter(&opts))
        && let Ok(pair) = rune_core::task::block_on(a.request_device(&desc))
    {
        return Some(pair);
    }
    #[cfg(feature = "test-gpu-noop")]
    {
        let mut id = rune_gpu::InstanceDescriptor::new_without_display_handle();
        (id.backends, id.backend_options.noop.enable) = (rune_gpu::Backends::NOOP, true);
        let a =
            rune_core::task::block_on(rune_gpu::Instance::new(id).request_adapter(&opts)).ok()?;
        rune_core::task::block_on(a.request_device(&desc)).ok()
    }
    #[cfg(not(feature = "test-gpu-noop"))]
    {
        None
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn test_device() -> Option<rune_gpu::Device> {
    test_device_and_queue().map(|(d, _)| d)
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn generate_layer_mipmaps_failure_clears_mips_valid_and_invalidates_confirmed_sync() {
    use std::sync::{Arc, Mutex};

    use super::generate_layer_mipmaps;
    use crate::layers::Layers;
    use crate::layers::encode::{EncodeTracker, TargetEncodeSync};

    let Some(device) = test_device() else {
        return;
    };
    let bad_tex = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("unsupported mipmap layer target"),
        size: rune_gpu::Extent3d { width: 8, height: 8, depth_or_array_layers: 1 },
        mip_level_count: 4,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: rune_gpu::TextureFormat::Rgba8Uint,
        usage: rune_gpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    let single_tex = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("single mip layer target"),
        size: rune_gpu::Extent3d { width: 8, height: 8, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: rune_gpu::TextureFormat::Rgba8Unorm,
        usage: rune_gpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });

    let tracker = EncodeTracker::default();
    let sync = Arc::new(TargetEncodeSync::default());
    let mut prev_encoder =
        device.create_command_encoder(&rune_gpu::CommandEncoderDescriptor { label: None });
    let seq = tracker.alloc_seq();
    sync.on_record(seq);
    tracker.record_encoder_one(&mut prev_encoder, Arc::clone(&sync), seq);
    tracker.confirm_submit(&prev_encoder);
    assert!(sync.is_confirmed());

    let mut encoder =
        device.create_command_encoder(&rune_gpu::CommandEncoderDescriptor { label: None });
    let mut layers = Layers::default();
    assert!(!generate_layer_mipmaps(&layers, &mut encoder, &bad_tex));

    layers.mipmap_gen = Some(Mutex::new(rune_gpu::MipmapGenerator::new(&device)));
    let mips_valid = AtomicBool::new(true);
    let ok = generate_layer_mipmaps(&layers, &mut encoder, &bad_tex);
    assert!(!ok, "integer Rgba8Uint mipmap generation must fail across all backends");
    assert!(!apply_mip_generation_outcome(&mips_valid, &sync, true, ok));
    assert!(!mips_valid.load(Ordering::Acquire));
    assert!(!sync.is_confirmed(), "failed mipgen must invalidate previously confirmed sync");
    assert!(uses_mip0_fallback(true, &mips_valid));
    assert!(!cache_ready_for_mips(bad_tex.mip_level_count(), &mips_valid));

    assert!(generate_layer_mipmaps(&layers, &mut encoder, &single_tex));

    let mut unavailable = FilteredAffinePipelines::unavailable();
    unavailable.ensure(&device, rune_gpu::TextureFormat::Rgba8Unorm, BlendMode::Normal);
    unavailable.ensure_for_format(&device, rune_gpu::TextureFormat::Rgba8Unorm);
    assert!(unavailable.is_unavailable());
    assert!(unavailable.get(rune_gpu::TextureFormat::Rgba8Unorm, BlendMode::Normal).is_none());

    drop(encoder);
    drop(prev_encoder);
}

#[test]
fn nested_mip_failure_propagates_to_parent_and_blocks_caching() {
    let rect = [0.0, 0.0, 64.0, 64.0];
    let make = |parent| {
        let mut l = test_layer(64.0, 64.0, LayerFilter::Linear, false, None);
        l.parent = parent;
        l
    };
    let plan = [
        make(None),    // 0: root Render
        make(Some(0)), // 1: Inline pass-through
        make(Some(1)), // 2: ScrollFadeBlur pass-through (strips + direct interior)
        make(Some(2)), // 3: mipped child Render
        make(Some(0)), // 4: isolated Render boundary
        make(Some(4)), // 5: grandchild Render under isolated boundary
        make(Some(0)), // 6: Skip boundary
        make(Some(6)), // 7: child under Skip
    ];
    let disps = [
        Disposition::Render { rect, cache: None },
        Disposition::Inline,
        Disposition::ScrollFadeBlur { rect },
        Disposition::Render { rect, cache: None },
        Disposition::Render { rect, cache: None },
        Disposition::Render { rect, cache: None },
        Disposition::Skip,
        Disposition::Render { rect, cache: None },
    ];

    // Child mip failure propagates through Inline and ScrollFadeBlur (marking both ScrollFadeBlur
    // and the enclosing root Render).
    let mut degraded = MipDegradedSet::new(plan.len());
    degraded.mark_enclosing(&plan, &disps, 3);
    assert!(degraded.is_degraded(2));
    assert!(degraded.is_degraded(0));
    assert!(!degraded.is_degraded(4));

    // Propagation stops at a materialized Render boundary so a valid skipped/cached child does not
    // taint its grandparent until the boundary itself renders or is un-ready.
    let mut isolated = MipDegradedSet::new(plan.len());
    isolated.mark_enclosing(&plan, &disps, 5);
    assert!(isolated.is_degraded(4));
    assert!(!isolated.is_degraded(0));
    isolated.mark_enclosing(&plan, &disps, 4);
    assert!(isolated.is_degraded(0));

    // Propagation stops at Disposition::Skip without tainting enclosing targets.
    let mut skipped = MipDegradedSet::new(plan.len());
    skipped.mark_enclosing(&plan, &disps, 7);
    assert!(!skipped.is_degraded(0));

    // A degraded child blocks caching and recording for both single-mip parents and multi-mip
    // parents whose own mip generation succeeded, then recovers on a clean encode.
    let child_degraded = AtomicBool::new(false);
    let parent_mips_valid = AtomicBool::new(true);
    let sync = crate::layers::encode::TargetEncodeSync::default();
    assert!(!apply_nested_mip_outcome(&child_degraded, &sync, true, true));
    assert!(child_degraded.load(Ordering::Acquire));
    assert!(!sync.is_confirmed());
    assert!(!cache_ready_with_children(1, &AtomicBool::new(false), &child_degraded));
    assert!(!cache_ready_with_children(4, &parent_mips_valid, &child_degraded));

    assert!(apply_nested_mip_outcome(&child_degraded, &sync, true, false));
    assert!(!child_degraded.load(Ordering::Acquire));
    assert!(cache_ready_with_children(1, &AtomicBool::new(false), &child_degraded));
    assert!(cache_ready_with_children(4, &parent_mips_valid, &child_degraded));

    assert!(!apply_nested_mip_outcome(&child_degraded, &sync, false, false));
    assert!(!child_degraded.load(Ordering::Acquire));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn nested_child_mip_failure_invalidates_parent_and_allows_retry() {
    use std::sync::Arc;

    use bytemuck::Zeroable;

    use super::target_cache_ready;
    use crate::{
        HostDeviceHooks, Instance, KIND_RECT, LayerSpec, OFFSCREEN_FORMAT, Offscreen, Renderer,
        RendererFxAccessExt as _,
    };

    struct LiveHostHooks;
    impl HostDeviceHooks for LiveHostHooks {
        fn is_lost(&self) -> bool { false }
        fn error_gen(&self) -> u64 { 0 }
        fn is_lost_or_terminal_failed(&self) -> bool { false }
        fn with_live_device_for_trim(&self, _f: &mut dyn FnMut(&rune_gpu::Device)) {}
    }

    crate::install_fx_bootstrap();
    let Some((device, queue)) = test_device_and_queue() else {
        return;
    };
    let size = (128u32, 128u32);
    let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
    renderer.set_host_hooks(Some(Arc::new(LiveHostHooks)));
    let target = Offscreen::new(&device, size.0, size.1);
    let mut atlas = rune_text::Atlas::new();
    let build = |parent_alpha: f32| {
        vec![
            Instance::begin_layer(
                [8.0, 8.0, 96.0, 96.0],
                NO_CLIP,
                LayerSpec { opacity: parent_alpha, ..Default::default() },
            ),
            Instance {
                rect: [8.0, 8.0, 96.0, 96.0],
                fill: [0.2, 0.3, 0.4, 1.0],
                params: [0.0, KIND_RECT, 0.0, 0.0],
                clip: NO_CLIP,
                ..Zeroable::zeroed()
            },
            Instance::begin_layer(
                [16.0, 16.0, 64.0, 64.0],
                NO_CLIP,
                LayerSpec { opacity: 0.8, ..Default::default() },
            )
            .with_layer_mips(true),
            Instance {
                rect: [16.0, 16.0, 64.0, 64.0],
                fill: [0.9, 0.2, 0.1, 1.0],
                params: [0.0, KIND_RECT, 0.0, 0.0],
                clip: NO_CLIP,
                ..Zeroable::zeroed()
            },
            Instance::end_layer(),
            Instance::end_layer(),
        ]
    };

    // Frame 1: drop `mipmap_gen` right before encode so the child layer's mipgen fails.
    let scene_a = build(0.5);
    renderer.prepare(&device, &queue, &mut atlas, &scene_a, size);
    if renderer.layers_fx().targets.get(1).and_then(Option::as_ref).map_or(0, |t| t.texture.mip_level_count()) <= 1 {
        return;
    }
    let saved_gen = renderer.layers_fx_mut().mipmap_gen.take();
    let mut enc = device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target.view, [0.0; 4]);
    renderer.submit(&queue, enc);

    {
        let fx = renderer.layers_fx();
        let parent = fx.targets[0].as_ref().expect("parent target");
        let child = fx.targets[1].as_ref().expect("child target");
        assert!(!target_cache_ready(child));
        assert!(!child.encode_sync.is_confirmed());
        assert!(parent.child_mip_degraded.load(Ordering::Acquire));
        assert!(!target_cache_ready(parent));
        assert!(!parent.encode_sync.is_confirmed());
    }
    renderer.layers_fx_mut().targets[0].as_mut().unwrap().cache = Some((77, 1));
    assert!(renderer.layers_fx().targets[0].as_ref().unwrap().held().cache.is_none());
    renderer.layers_fx_mut().targets[0].as_mut().unwrap().cache = None;

    // Frame 2 (kept-layer fast path and full reuse path): parent must not skip rendering and
    // suppress the child's retry via `ancestor_skip_render`.
    renderer.layers_fx_mut().mipmap_gen = saved_gen;
    renderer.prepare(&device, &queue, &mut atlas, &scene_a, size);
    assert!(!renderer.layers_fx().targets[0].as_ref().unwrap().skip_render);
    assert!(!renderer.layers_fx().targets[1].as_ref().unwrap().skip_render);

    let scene_b = build(0.6);
    renderer.prepare(&device, &queue, &mut atlas, &scene_b, size);
    assert!(!renderer.layers_fx().targets[0].as_ref().unwrap().skip_render);
    assert!(!renderer.layers_fx().targets[1].as_ref().unwrap().skip_render);

    // Reusing an un-valid-mip child (`skip_render = true`, `mips_valid = false`) must also keep
    // the parent unconfirmed and ineligible for caching.
    renderer.layers_fx_mut().targets[1].as_mut().unwrap().skip_render = true;
    let mut enc2 = device.create_command_encoder(&Default::default());
    renderer.encode_layers(&mut enc2);
    renderer.submit(&queue, enc2);
    let parent = renderer.layers_fx().targets[0].as_ref().expect("parent target");
    assert!(parent.child_mip_degraded.load(Ordering::Acquire));
    assert!(!target_cache_ready(parent));
    assert!(!parent.encode_sync.is_confirmed());
}