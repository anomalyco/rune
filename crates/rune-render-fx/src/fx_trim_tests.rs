//! Mixed core + FX trim signature and retained-layer pool drain regression tests moved from
//! `rune-render-core` so `rune-render-core` carries zero `rune-render-fx` dev-dependency.

#[test]
fn fx_trim_entrypoints_keep_expected_signatures() {
    let _blur_give_back: fn(&mut crate::backdrop_blur::BackdropBlur) =
        crate::backdrop_blur::BackdropBlur::give_back;
    let _blur_drop_shader: fn(&mut crate::backdrop_blur::BackdropBlur) =
        crate::backdrop_blur::BackdropBlur::drop_shader_module;
    let _trim_spare_aged: fn(&mut crate::layers::Layers, u64, u64, usize, u64) =
        crate::layers::Layers::trim_spare_aged;
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn give_back_drains_cached_layer_pools_and_damage_volatile_requires_confirmed_idle_device() {
    use bytemuck::Zeroable;
    use rune_gpu::PurgeableState;

    use crate::RendererFxAccessExt as _;
    use crate::{Instance, KIND_RECT, LayerSpec, NO_CLIP};

    crate::install_fx_bootstrap();

    let instance = rune_gpu::Instance::new(rune_gpu::InstanceDescriptor::new_without_display_handle());
    let adapter = rune_core::task::block_on(instance.request_adapter(&rune_gpu::RequestAdapterOptions::default())).ok();
    let Some((device, queue)) = adapter.and_then(|a| {
        rune_core::task::block_on(a.request_device(&rune_gpu::DeviceDescriptor::default())).ok()
    }) else {
        return;
    };

    let format = rune_gpu::TextureFormat::Rgba8Unorm;
    let mut renderer = crate::Renderer::new(&device, format);
    let mut cached_begin = Instance::begin_layer([0.0, 0.0, 64.0, 64.0], NO_CLIP, LayerSpec::default());
    cached_begin.params[3] = 1.0;
    cached_begin.radii = crate::pack_u64_f32(42);
    cached_begin.uv = crate::pack_u64_f32(1);
    let rect = Instance {
        rect: [0.0, 0.0, 64.0, 64.0],
        fill: [1.0, 1.0, 1.0, 1.0],
        params: [0.0, KIND_RECT, 0.0, 0.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    };
    let cached = [cached_begin, rect, Instance::end_layer()];
    let plain = [rect];
    renderer.prepare_layers(&device, &queue, &cached, (128, 128));
    renderer.prepare_layers(&device, &queue, &plain, (128, 128));
    assert!(!renderer.layers_fx().retained.is_empty());

    let mut resident = rune_core::HashMap::default();
    resident.insert(42u64, 1u64);
    let images = rune_image::pixels::ImageAtlas::default();
    renderer.give_back(false, &mut resident, &images);
    assert!(renderer.layers_fx().retained.is_empty());
    assert!(renderer.layers_fx().spare.is_empty());
    assert!(!resident.contains_key(&42));

    assert!(!renderer.mark_damage_retained_volatile());
    assert!(!renderer.promote_damage_retained_with(|_| Some(PurgeableState::Empty)));
}

#[test]
fn packed_blur_uniform_stride_aligns_and_separates_four_slots() {
    use std::mem::size_of;

    use crate::layer_blur::{
        MIN_UNIFORM_ALIGN, UNIFORM_SLOTS, Uniforms, packed_uniform_stride, uniform_slot_offset,
    };
    use crate::layers::blur_atlas::BlurPassUniform;

    assert_eq!(UNIFORM_SLOTS, 4);
    assert_eq!(MIN_UNIFORM_ALIGN, 256);
    let cases = [
        (size_of::<Uniforms>() as u64, [(0u32, 2304u64), (16, 2304), (256, 2304), (512, 2560)]),
        (size_of::<BlurPassUniform>() as u64, [(0, 256), (16, 256), (256, 256), (512, 512)]),
    ];
    for (size, expected) in cases {
        for (min_align, want_stride) in expected {
            let stride = packed_uniform_stride(size, min_align);
            assert_eq!(stride, want_stride, "size={size} min_align={min_align}");
            assert!(stride >= size && stride >= u64::from(MIN_UNIFORM_ALIGN));
            assert_eq!(stride % u64::from(MIN_UNIFORM_ALIGN), 0);
            if min_align > 0 {
                assert_eq!(stride % u64::from(min_align), 0);
            }
            let total = (UNIFORM_SLOTS as u64) * stride;
            assert_eq!(total, 4 * stride);
            for i in 0..UNIFORM_SLOTS {
                let offset = uniform_slot_offset(i, stride);
                assert_eq!(offset, (i as u64) * stride);
                assert_eq!(offset % u64::from(MIN_UNIFORM_ALIGN), 0);
                assert!(offset + size <= total);
                if i + 1 < UNIFORM_SLOTS {
                    assert!(offset + size <= uniform_slot_offset(i + 1, stride));
                }
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn fx_test_device() -> Option<rune_gpu::Device> {
    let opts = rune_gpu::RequestAdapterOptions::default();
    let desc = rune_gpu::DeviceDescriptor::default();
    let inst = rune_gpu::Instance::new(rune_gpu::InstanceDescriptor::new_without_display_handle());
    if let Ok(a) = rune_core::task::block_on(inst.request_adapter(&opts))
        && let Ok((d, _)) = rune_core::task::block_on(a.request_device(&desc))
    {
        return Some(d);
    }
    #[cfg(feature = "test-gpu-noop")]
    {
        let mut id = rune_gpu::InstanceDescriptor::new_without_display_handle();
        (id.backends, id.backend_options.noop.enable) = (rune_gpu::Backends::NOOP, true);
        let a = rune_core::task::block_on(rune_gpu::Instance::new(id).request_adapter(&opts)).ok()?;
        rune_core::task::block_on(a.request_device(&desc)).ok().map(|(d, _)| d)
    }
    #[cfg(not(feature = "test-gpu-noop"))]
    {
        None
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn layer_blur_scratch_and_atlas_page_pack_uniforms_and_defer_optional_quads() {
    use std::mem::size_of;

    use crate::RendererFxAccessExt as _;
    use crate::breaker::Feature;
    use crate::layer_blur::{ScratchPool, Uniforms, packed_uniform_stride};
    use crate::layers::blur_atlas::BlurPassUniform;
    use crate::layers::blur_atlas::rebind::LayersBlurAtlasRebindSuperFxExt as _;
    use crate::residency::{GpuResourceKind, GpuResourceUsage};

    crate::install_fx_bootstrap();
    let Some(device) = fx_test_device() else {
        return;
    };
    let min_align = device.limits().min_uniform_buffer_offset_alignment;
    let mut renderer = crate::Renderer::new(&device, crate::OFFSCREEN_FORMAT);
    renderer.check_features(&device, |f| matches!(f, Feature::Isolation | Feature::LayerBlur));
    let fmt = renderer.layer_format();
    if let Some(pipe) = renderer.layers_fx().blur.clone() {
        let mut pool = ScratchPool::default();
        let (allocs, _) = pool.prepare(&device, &pipe, [32.0, 32.0], [64, 64], None);
        assert_eq!(allocs, 1);
        let src = device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some("packed blur scratch test"),
            size: rune_gpu::Extent3d { width: 32, height: 32, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: rune_gpu::TextureDimension::D2,
            format: fmt,
            usage: rune_gpu::TextureUsages::TEXTURE_BINDING | rune_gpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let scratch = pipe.scratch(&device, &src, &pool);
        assert_eq!(scratch.uniform_allocations(), 1);
        let stride = packed_uniform_stride(size_of::<Uniforms>() as u64, min_align);
        assert_eq!(scratch.uniform_bytes(), 4 * stride);
    }
    if renderer.breakers.blur_atlas.working() && renderer.layers_fx().blur_atlas.pipelines.is_some() {
        let page = renderer.make_atlas_page(&device, 0, [64, 64], [64, 64], fmt, 1);
        let stride = packed_uniform_stride(size_of::<BlurPassUniform>() as u64, min_align);
        assert_eq!(page.pass_uniforms.size(), 4 * stride);
        assert!(page.nested_quads.is_none() && page.nested_quads_cap == 0);
        assert!(page.reduced_quads.is_none() && page.reduced_quads_cap == 0);
        renderer.layers_fx_mut().blur_atlas.pages.push(page);
        let mut usage = GpuResourceUsage::default();
        renderer.layers_fx().blur_atlas.collect_gpu_resources(&mut usage);
        assert_eq!(usage.count(GpuResourceKind::UniformBuffers), 1);
        assert_eq!(usage.bytes(GpuResourceKind::UniformBuffers), 4 * stride);
        assert_eq!(usage.count(GpuResourceKind::InstanceBuffers), 3);
    }
}

#[test]
fn uniform_slab_hysteresis_shrink_and_pending_latch_boundaries() {
    use crate::backdrop_blur::plan::{
        pending_uniform_slab_capacity, shrink_uniform_slab_capacity, target_capacity,
    };
    use crate::backdrop_blur::{MAX_BACKDROP_BLURS, SLOT, SLOTS};

    // 4× hysteresis threshold, floor at `initial_cap`, zero-needed retention, and overflow safety.
    for init in [4usize, 8, 16, 32] {
        assert_eq!(shrink_uniform_slab_capacity(0, 512, init), 512);
        assert_eq!(shrink_uniform_slab_capacity(129, 512, init), 512);
        assert_eq!(shrink_uniform_slab_capacity(128, 512, init), 256);
        assert_eq!(shrink_uniform_slab_capacity(64, 512, init), 128);
        assert_eq!(shrink_uniform_slab_capacity(1, 512, init), init);
        assert_eq!(shrink_uniform_slab_capacity(1, init, init), init);
        assert_eq!(shrink_uniform_slab_capacity(1, init / 2, init), init / 2);
        assert_eq!(shrink_uniform_slab_capacity(usize::MAX, usize::MAX, init), usize::MAX);
    }
    // Oscillation immunity: 32 -> 8 shrinks to 16; rising back to 9..=16 stays at 16.
    assert_eq!(shrink_uniform_slab_capacity(8, 32, 16), 16);
    assert_eq!(shrink_uniform_slab_capacity(9, 32, 16), 32);
    assert_eq!(shrink_uniform_slab_capacity(1, 16, 16), 16);
    assert_eq!(shrink_uniform_slab_capacity(3, 12, 4), 8);
    assert!(shrink_uniform_slab_capacity(usize::MAX / 4, usize::MAX, 4) < usize::MAX);

    // Deferred idle shrink latch fits the next frame without exceeding current capacity.
    assert_eq!(pending_uniform_slab_capacity(0, 512, 16), 16);
    assert_eq!(pending_uniform_slab_capacity(1, 512, 16), 16);
    assert_eq!(pending_uniform_slab_capacity(17, 512, 16), 32);
    assert_eq!(pending_uniform_slab_capacity(200, 512, 16), 256);
    assert_eq!(pending_uniform_slab_capacity(400, 512, 16), 512);
    assert_eq!(pending_uniform_slab_capacity(4, 8, 16), 8);
    assert_eq!(pending_uniform_slab_capacity(usize::MAX, usize::MAX, 4), usize::MAX);

    // `BackdropBlur` `target_capacity` grows, shrinks past 4×, keeps `count == 0`, and caps `u32::MAX`.
    let stride = SLOTS as u64 * SLOT;
    assert_eq!(target_capacity(MAX_BACKDROP_BLURS, 512, u64::MAX), 512);
    assert_eq!(target_capacity(512, 129, u64::MAX), 512);
    assert_eq!(target_capacity(512, 128, u64::MAX), 256);
    assert_eq!(target_capacity(512, 1, u64::MAX), MAX_BACKDROP_BLURS);
    assert_eq!(target_capacity(512, 0, u64::MAX), 512);
    assert_eq!(target_capacity(MAX_BACKDROP_BLURS, usize::MAX, u64::MAX), (u32::MAX as u64 / stride) as usize);
}
