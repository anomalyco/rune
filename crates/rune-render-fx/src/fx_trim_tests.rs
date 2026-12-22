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
fn fx_test_device_and_queue() -> Option<(rune_gpu::Device, rune_gpu::Queue)> {
    let opts = rune_gpu::RequestAdapterOptions::default();
    let desc = rune_gpu::DeviceDescriptor::default();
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
        let a = rune_core::task::block_on(rune_gpu::Instance::new(id).request_adapter(&opts)).ok()?;
        rune_core::task::block_on(a.request_device(&desc)).ok()
    }
    #[cfg(not(feature = "test-gpu-noop"))]
    {
        None
    }
}

/// Attached host hooks so `DescriptorCtx::from_renderer` reports a live device instead of failing
/// closed with `device_lost = true` (which forces `PageCaptureMode::Full`).
#[cfg(not(target_arch = "wasm32"))]
struct LiveHostHooks;

#[cfg(not(target_arch = "wasm32"))]
impl crate::HostDeviceHooks for LiveHostHooks {
    fn is_lost(&self) -> bool { false }
    fn error_gen(&self) -> u64 { 0 }
    fn is_lost_or_terminal_failed(&self) -> bool { false }
    fn with_live_device_for_trim(&self, _f: &mut dyn FnMut(&rune_gpu::Device)) {}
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
    let Some((device, _)) = fx_test_device_and_queue() else {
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
        let expected_vbytes = page.vertices.size();
        assert_eq!(expected_vbytes, 64 * 128 + 64 * 80 + 64 * 128);
        assert_eq!(page.vertices.layout.nested.cap, 0);
        assert_eq!(page.vertices.layout.reduced.cap, 0);
        renderer.layers_fx_mut().blur_atlas.pages.push(page);
        let mut usage = GpuResourceUsage::default();
        renderer.layers_fx().blur_atlas.collect_gpu_resources(&mut usage);
        assert_eq!(usage.count(GpuResourceKind::UniformBuffers), 1);
        assert_eq!(usage.bytes(GpuResourceKind::UniformBuffers), 4 * stride);
        assert_eq!(usage.count(GpuResourceKind::InstanceBuffers), 1);
        assert_eq!(usage.bytes(GpuResourceKind::InstanceBuffers), expected_vbytes);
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

#[test]
fn page_vertex_slab_layout_aligns_packs_grows_and_shrinks() {
    use std::mem::size_of;

    use crate::Instance;
    use crate::layers::blur_atlas::BlurAtlasQuad;
    use crate::layers::blur_atlas::rebind::{
        INITIAL_QUAD_CAP, INITIAL_REDUCED_QUAD_CAP, PageVertexNeeds, SlabPlan, VERTEX_SLAB_ALIGN,
        VertexSlabLayout,
    };

    let inst = size_of::<Instance>() as u64;
    let quad = size_of::<BlurAtlasQuad>() as u64;
    let check_layout = |l: VertexSlabLayout| {
        assert_eq!(l.total_bytes % VERTEX_SLAB_ALIGN, 0);
        let regions = [
            (l.capture, inst),
            (l.nested, inst),
            (l.direct, quad),
            (l.reduced, quad),
            (l.composite, inst),
        ];
        let mut prev_end = 0u64;
        for (r, stride) in regions {
            assert_eq!(r.offset % VERTEX_SLAB_ALIGN, 0);
            assert_eq!(r.offset % rune_gpu::COPY_BUFFER_ALIGNMENT, 0);
            assert_eq!(r.offset % rune_gpu::VERTEX_ALIGNMENT, 0);
            assert_eq!(r.cap_bytes, (r.cap as u64) * stride);
            assert!(r.offset >= prev_end);
            prev_end = r.offset + r.cap_bytes;
            assert!(prev_end <= l.total_bytes);
        }
    };

    // Initial layout keeps optional streams at 0; both idle and all-5-active fit in one 64 KiB slot.
    let mut layout = VertexSlabLayout::initial(1, u64::from(u32::MAX));
    check_layout(layout);
    assert_eq!(layout.caps(), [INITIAL_QUAD_CAP, 0, INITIAL_QUAD_CAP, 0, INITIAL_QUAD_CAP]);
    assert_eq!(layout.total_bytes, 21_504);
    assert!(layout.total_bytes <= 64 * 1024);

    let full_floor = VertexSlabLayout::from_caps([64, 64, 64, 256, 64]).expect("full floor layout");
    check_layout(full_floor);
    assert_eq!(full_floor.total_bytes, 50_176);
    assert!(full_floor.total_bytes <= 64 * 1024);
    assert_eq!(INITIAL_REDUCED_QUAD_CAP, 192);

    // Untouched streams and zero-need lazy optional streams never trigger reallocation.
    assert_eq!(layout.plan_next(PageVertexNeeds::default(), u64::MAX), SlabPlan::Unchanged);
    assert_eq!(
        layout.plan_next(PageVertexNeeds { nested: Some(0), reduced: Some(0), ..Default::default() }, u64::MAX),
        SlabPlan::Unchanged,
    );

    // Coordinated grow across capture + both lazy optional streams.
    let SlabPlan::Resize(grown) = layout.plan_next(
        PageVertexNeeds { capture: Some(257), nested: Some(1), reduced: Some(3), ..Default::default() },
        u64::MAX,
    ) else {
        panic!("expected slab growth");
    };
    check_layout(grown);
    assert_eq!(grown.caps(), [512, 64, 64, 256, 64]);
    layout = grown;

    // `None` on capture/nested (`Skip` frame) preserves `capture = 512` while direct grows.
    let SlabPlan::Resize(skip_grow) = layout.plan_next(
        PageVertexNeeds { direct: Some(65), ..Default::default() },
        u64::MAX,
    ) else {
        panic!("expected direct growth");
    };
    check_layout(skip_grow);
    assert_eq!(skip_grow.caps(), [512, 64, 128, 256, 64]);
    layout = skip_grow;

    // 4× shrink hysteresis holds above cap/4 (512 -> 129 stays 512) and shrinks at cap/4 (512 -> 128).
    assert_eq!(
        layout.plan_next(PageVertexNeeds { capture: Some(129), ..Default::default() }, u64::MAX),
        SlabPlan::Unchanged,
    );
    let SlabPlan::Resize(shrunk) = layout.plan_next(
        PageVertexNeeds { capture: Some(128), ..Default::default() },
        u64::MAX,
    ) else {
        panic!("expected 4x shrink");
    };
    check_layout(shrunk);
    assert_eq!(shrunk.caps(), [128, 64, 128, 256, 64]);
    // 128 is below 4× the 64-element floor, so dropping to 0 stays put.
    assert_eq!(
        shrunk.plan_next(PageVertexNeeds { capture: Some(0), reduced: Some(0), ..Default::default() }, u64::MAX),
        SlabPlan::Unchanged,
    );

    // Tight byte budget falls back to unrounded exact capacities and fails closed on overflow.
    let base = VertexSlabLayout::initial(1, u64::MAX);
    let exact_bytes = 64 * inst + 65 * quad + 64 * inst;
    let SlabPlan::Resize(exact) = base.plan_next(
        PageVertexNeeds { direct: Some(65), ..Default::default() },
        exact_bytes,
    ) else {
        panic!("expected exact-fit resize");
    };
    check_layout(exact);
    assert_eq!(exact.caps(), [64, 0, 65, 0, 64]);
    assert_eq!(exact.plan_next(PageVertexNeeds { direct: Some(66), ..Default::default() }, exact_bytes), SlabPlan::Overflow);
    assert_eq!(base.plan_next(PageVertexNeeds { capture: Some(usize::MAX), ..Default::default() }, u64::MAX), SlabPlan::Overflow);
    assert_eq!(VertexSlabLayout::initial(usize::MAX, u64::from(u32::MAX)).total_bytes, 21_504);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn page_vertex_slab_slices_and_skip_capture_reallocation() {
    use bytemuck::Zeroable;

    use crate::RendererFxAccessExt as _;
    use crate::layers::blur_atlas::rebind::{PageVertexNeeds, PageVertexSlab, SlabEnsure};
    use crate::layers::blur_atlas::{BlurCohortSlot, PageCaptureMode};
    use crate::residency::{GpuResourceKind, GpuResourceUsage};
    use crate::{Instance, KIND_RECT, LayerSpec, NO_CLIP, OFFSCREEN_FORMAT, Renderer};

    crate::install_fx_bootstrap();
    let Some((device, queue)) = fx_test_device_and_queue() else {
        return;
    };

    // 1. Direct slice bounds: zero-element, inverted, unallocated-optional, and OOB return `None`.
    let mut slab = PageVertexSlab::new(&device, 1);
    assert_eq!(slab.size(), 21_504);
    assert!(slab.capture_slice(0..0).is_none());
    assert!(slab.capture_slice(4..4).is_none());
    #[allow(clippy::reversed_empty_ranges)]
    let inverted = 5..4;
    assert!(slab.capture_slice(inverted).is_none());
    assert!(slab.capture_slice(0..65).is_none());
    assert!(slab.capture_slice(0..=u32::MAX).is_none());
    assert!(slab.nested_slice(0).is_none());
    assert!(slab.direct_slice(0).is_none());
    assert!(slab.direct_slice(65).is_none());
    assert!(slab.reduced_slice(0..0).is_none());
    assert!(slab.reduced_slice(0..1).is_none());
    assert!(slab.composite_slice(0..0).is_none());
    assert!(slab.composite_slice(0..65).is_none());

    let cap = slab.capture_slice(..).expect("capture slice");
    assert_eq!((cap.offset(), cap.size()), (0, 64 * 128));
    let dir = slab.direct_slice(3).expect("direct slice");
    assert_eq!((dir.offset(), dir.size()), (slab.layout.direct.offset, 3 * 80));
    let comp = slab.composite_slice(1..4).expect("composite slice");
    assert_eq!((comp.offset(), comp.size()), (slab.layout.composite.offset + 128, 3 * 128));

    let buf0 = slab.buffer().clone();
    assert_eq!(slab.ensure(&device, PageVertexNeeds::default()), SlabEnsure::Unchanged);
    assert!(*slab.buffer() == buf0);
    assert_eq!(
        slab.ensure(
            &device,
            PageVertexNeeds { capture: Some(256), nested: Some(2), reduced: Some(3), ..Default::default() },
        ),
        SlabEnsure::Reallocated,
    );
    let buf1 = slab.buffer().clone();
    assert!(buf1 != buf0);
    let nest = slab.nested_slice(1).expect("nested slice");
    assert_eq!((nest.offset(), nest.size()), (slab.layout.nested.offset + 128, 128));
    let red = slab.reduced_slice(1..3).expect("reduced slice");
    assert_eq!((red.offset(), red.size()), (slab.layout.reduced.offset + 80, 2 * 80));
    assert_eq!(slab.ensure(&device, PageVertexNeeds { capture: Some(64), ..Default::default() }), SlabEnsure::Reallocated);
    assert!(*slab.buffer() != buf1);
    assert_eq!(slab.layout.capture.cap, 64);
    let cur_size = slab.size();
    assert_eq!(slab.ensure_with_limit(&device, PageVertexNeeds { capture: Some(512), ..Default::default() }, cur_size), SlabEnsure::Overflow);
    assert_eq!(slab.layout.capture.cap, 64);

    // 2. End-to-end `PageCaptureMode::Skip` + blur-radius growth reallocates once without thrashing
    // `capture` capacity and keeps every active slice and residency count valid.
    if rune_gpu::present_policy::is_dx12_warp(&device.adapter_info()) {
        return;
    }
    let vp = (256u32, 128u32);
    let target = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("blur atlas slab test target"),
        size: rune_gpu::Extent3d { width: vp.0, height: vp.1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    let view = target.create_view(&Default::default());
    let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
    renderer.set_host_hooks(Some(std::sync::Arc::new(LiveHostHooks)));
    let mut atlas = rune_text::Atlas::new();
    renderer.set_presence_blur_cohort(&[
        BlurCohortSlot { node_id: 1, rect: [0, 0, 128, 128], needs_direct_scratch: true },
        BlurCohortSlot { node_id: 2, rect: [128, 0, 128, 128], needs_direct_scratch: true },
    ]);
    let make_rect = |rect: [f32; 4]| Instance {
        rect,
        fill: [1.0, 0.5, 0.25, 1.0],
        params: [0.0, KIND_RECT, 0.0, 0.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    };
    let build_scene = |sigma_b: f32, opacity_a: f32| {
        let mut out = Vec::with_capacity(206);
        let a = [32.0, 32.0, 48.0, 48.0];
        out.push(Instance::begin_layer(a, NO_CLIP, LayerSpec { opacity: opacity_a, blur: 2.0, ..Default::default() }));
        for _ in 0..200 {
            out.push(make_rect(a));
        }
        out.push(Instance::end_layer());
        let b = [160.0, 32.0, 48.0, 48.0];
        out.push(Instance::begin_layer(b, NO_CLIP, LayerSpec { blur: sigma_b, ..Default::default() }));
        out.push(make_rect(b));
        out.push(Instance::end_layer());
        out
    };
    let run_frame = |r: &mut Renderer, a: &mut rune_text::Atlas, insts: &[Instance]| {
        r.prepare(&device, &queue, a, insts, vp);
        let mut enc = device.create_command_encoder(&Default::default());
        r.draw(&mut enc, &view, [0.0, 0.0, 0.0, 1.0]);
        let _ = r.submit(&queue, enc);
        rune_gpu::health::poll(&device, rune_gpu::PollType::wait_indefinitely()).expect("poll");
    };

    run_frame(&mut renderer, &mut atlas, &build_scene(2.0, 1.0));
    if !renderer.layers_fx().blur_atlas.has_active() || renderer.layers_fx().blur_atlas.active_pages().len() != 1 {
        return;
    }
    let page_buf_1 = {
        let page = &renderer.layers_fx().blur_atlas.active_pages()[0];
        assert_eq!(page.vertices.layout.capture.cap, 256);
        assert_eq!(page.vertices.layout.reduced.cap, 0);
        page.vertices.buffer().clone()
    };

    // Grow tile B from Direct (2.0) to Reduced (6.0) inside its fixed cohort slot: Pass 0 skips,
    // slab reallocates to reserve `reduced` (256), and `capture` retains its 256 capacity.
    run_frame(&mut renderer, &mut atlas, &build_scene(6.0, 1.0));
    let page_buf_2 = {
        let ba = &renderer.layers_fx().blur_atlas;
        assert_eq!(ba.active_pages().len(), 1);
        let page = &ba.active_pages()[0];
        assert_eq!(page.capture_mode, PageCaptureMode::Skip);
        assert_eq!(page.vertices.layout.capture.cap, 256);
        assert_eq!(page.vertices.layout.reduced.cap, 256);
        assert_eq!(page.direct_count, 1);
        assert_eq!(page.reduced_count, 1);
        let buf = page.vertices.buffer().clone();
        assert!(buf != page_buf_1);
        assert!(page.vertices.capture_slice(..).is_some());
        assert!(page.vertices.direct_slice(1).is_some());
        assert!(page.vertices.reduced_slice(0..3).is_some());
        assert!(page.vertices.composite_slice(0..2).is_some());
        let mut usage = GpuResourceUsage::default();
        ba.collect_gpu_resources(&mut usage);
        assert_eq!(usage.count(GpuResourceKind::InstanceBuffers), 1);
        assert_eq!(usage.bytes(GpuResourceKind::InstanceBuffers), page.vertices.size());
        buf
    };

    // Animating opacity alone skips capture and reuses the exact same slab buffer handle.
    run_frame(&mut renderer, &mut atlas, &build_scene(6.0, 0.5));
    let page = &renderer.layers_fx().blur_atlas.active_pages()[0];
    assert_eq!(page.capture_mode, PageCaptureMode::Skip);
    assert!(*page.vertices.buffer() == page_buf_2);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn page_vertex_slab_overflow_on_skip_fails_closed_and_retries() {
    use bytemuck::Zeroable;

    use crate::RendererFxAccessExt as _;
    use crate::layers::blur_atlas::{BlurCohortSlot, PageCaptureMode};
    use crate::residency::{GpuResourceKind, GpuResourceUsage};
    use crate::{Instance, KIND_RECT, LayerSpec, NO_CLIP, OFFSCREEN_FORMAT, Renderer};

    crate::install_fx_bootstrap();
    let Some((device, queue)) = fx_test_device_and_queue() else { return };
    if rune_gpu::present_policy::is_dx12_warp(&device.adapter_info()) { return; }

    let vp = (256u32, 128u32);
    let target = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("blur atlas overflow test target"),
        size: rune_gpu::Extent3d { width: vp.0, height: vp.1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    let view = target.create_view(&Default::default());
    let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
    renderer.set_host_hooks(Some(std::sync::Arc::new(LiveHostHooks)));
    let mut atlas = rune_text::Atlas::new();
    renderer.set_presence_blur_cohort(&[
        BlurCohortSlot { node_id: 1, rect: [0, 0, 128, 128], needs_direct_scratch: true },
        BlurCohortSlot { node_id: 2, rect: [128, 0, 128, 128], needs_direct_scratch: true },
    ]);
    let rect = |r: [f32; 4]| Instance { rect: r, fill: [1.0; 4], params: [0.0, KIND_RECT, 0.0, 0.0], clip: NO_CLIP, ..Instance::zeroed() };
    let scene = |sigma_b: f32| {
        let mut out = Vec::with_capacity(206);
        let (a, b) = ([32.0, 32.0, 48.0, 48.0], [160.0, 32.0, 48.0, 48.0]);
        out.push(Instance::begin_layer(a, NO_CLIP, LayerSpec { blur: 2.0, ..Default::default() }));
        out.extend(std::iter::repeat_n(rect(a), 200));
        out.push(Instance::end_layer());
        out.push(Instance::begin_layer(b, NO_CLIP, LayerSpec { blur: sigma_b, ..Default::default() }));
        out.push(rect(b));
        out.push(Instance::end_layer());
        out
    };
    let run = |r: &mut Renderer, a: &mut rune_text::Atlas, insts: &[Instance]| {
        r.prepare(&device, &queue, a, insts, vp);
        let mut enc = device.create_command_encoder(&Default::default());
        r.draw(&mut enc, &view, [0.0, 0.0, 0.0, 1.0]);
        let _ = r.submit(&queue, enc);
        rune_gpu::health::poll(&device, rune_gpu::PollType::wait_indefinitely()).expect("poll");
    };

    run(&mut renderer, &mut atlas, &scene(2.0));
    if !renderer.layers_fx().blur_atlas.has_active() || renderer.layers_fx().blur_atlas.active_pages().len() != 1 { return; }
    run(&mut renderer, &mut atlas, &scene(2.0));
    assert_eq!(renderer.layers_fx().blur_atlas.active_pages()[0].capture_mode, PageCaptureMode::Skip);
    let (slab_bytes, buf1, uw1) = {
        let ba = &renderer.layers_fx().blur_atlas;
        let p = &ba.active_pages()[0];
        assert_eq!((p.vertices.layout.capture.cap, p.vertices.layout.reduced.cap), (256, 0));
        assert!(p.capture_valid && p.last_direct_quads.len() == 2 && p.last_composite_quads.len() == 2);
        (p.vertices.size(), p.vertices.buffer().clone(), ba.uniform_writes)
    };

    // Cap the slab at its current size while growing tile B to Reduced on a `Skip` frame:
    // `SlabEnsure::Overflow` must fail closed and clear all draws, lookups, and CPU quad caches.
    let reduced_scene = scene(6.0);
    renderer.layers_fx_mut().blur_atlas.max_vertex_slab_bytes_override = Some(slab_bytes);
    run(&mut renderer, &mut atlas, &reduced_scene);
    {
        let ba = &renderer.layers_fx().blur_atlas;
        let p = &ba.active_pages()[0];
        assert!(p.tiles.is_empty() && p.capture_cmds.is_empty() && p.occupied_tiles.is_empty());
        assert!(!p.capture_valid && p.capture_mode == PageCaptureMode::Skip && p.skip_blur);
        assert_eq!((p.direct_count, p.reduced_count), (0, 0));
        assert!(p.last_direct_quads.is_empty() && p.last_reduced_quads.is_empty() && p.last_composite_quads.is_empty());
        assert_eq!(p.last_tier_mask, 0);
        assert!(*p.vertices.buffer() == buf1 && p.vertices.layout.reduced.cap == 0);
        assert!(ba.layer_map.iter().all(Option::is_none));
        assert_eq!(ba.uniform_writes, uw1);
        let mut usage = GpuResourceUsage::default();
        ba.collect_gpu_resources(&mut usage);
        assert_eq!((usage.count(GpuResourceKind::InstanceBuffers), usage.bytes(GpuResourceKind::InstanceBuffers)), (1, slab_bytes));
    }

    // Lifting the cap and replaying the exact same frame must retry rather than suppress via cache.
    renderer.layers_fx_mut().blur_atlas.max_vertex_slab_bytes_override = None;
    run(&mut renderer, &mut atlas, &reduced_scene);
    let ba = &renderer.layers_fx().blur_atlas;
    let p = &ba.active_pages()[0];
    assert!(p.capture_valid && p.tiles.len() == 2);
    assert_eq!((p.direct_count, p.reduced_count, p.vertices.layout.reduced.cap), (1, 1, 256));
    assert_eq!((p.last_direct_quads.len(), p.last_reduced_quads.len(), p.last_composite_quads.len()), (1, 3, 2));
    assert!(*p.vertices.buffer() != buf1);
    assert!(ba.uniform_writes > uw1);
}
