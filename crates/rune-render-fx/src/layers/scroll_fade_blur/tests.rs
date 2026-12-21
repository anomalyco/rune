#[allow(unused_imports)]
use crate::RendererFxAccessExt as _;
use super::*;
#[cfg(not(target_arch = "wasm32"))]
use super::encode::LayersScrollFadeBlurEncodeFxExt as _;
#[cfg(not(target_arch = "wasm32"))]
use super::gpu::LayersScrollFadeBlurGpuFxExt as _;

#[test]
fn strip_sync_gate_rejects_unconfirmed_in_flight_lost_error_and_invalidated() {
    crate::install_fx_bootstrap();
    let sync = super::super::encode::TargetEncodeSync::default();
    let ctx = super::super::descriptor::DescriptorCtx {
        lost_gen: 3,
        error_gen: 7,
        device_lost: false,
    };

    assert!(!strip_sync_confirmed(&sync, 3, 7, ctx, false));

    sync.on_record(1);
    assert!(sync.has_unsubmitted());
    assert!(!strip_sync_confirmed(&sync, 3, 7, ctx, false));

    sync.invalidate();
    assert!(!strip_sync_confirmed(&sync, 3, 7, ctx, false));

    let lost_ctx = super::super::descriptor::DescriptorCtx { device_lost: true, ..ctx };
    assert!(!strip_sync_confirmed(&sync, 3, 7, lost_ctx, false));
    assert!(!strip_sync_confirmed(&sync, 3, 7, ctx, true));
    assert!(!strip_sync_confirmed(&sync, 2, 7, ctx, false));
    assert!(!strip_sync_confirmed(&sync, 3, 6, ctx, false));
}

#[test]
fn scissor_clamp_and_saturation_rejects_invalid_and_overflow_bounds() {
    crate::install_fx_bootstrap();
    let origin = [0.0, 0.0];
    let size = [64, 48];

    // Zero target dimensions.
    assert_eq!(scissor_for_rect([0.0, 0.0, 10.0, 10.0], origin, [0, 48], None), None);
    assert_eq!(scissor_for_rect([0.0, 0.0, 10.0, 10.0], origin, [64, 0], None), None);
    assert_eq!(scissor_for_rect([0.0, 0.0, 10.0, 10.0], origin, [0, 0], None), None);

    // Non-finite rect and origin coordinates must never silently expand via IEEE minNum/maxNum.
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(scissor_for_rect([bad, 0.0, 10.0, 10.0], origin, size, None), None);
        assert_eq!(scissor_for_rect([0.0, bad, 10.0, 10.0], origin, size, None), None);
        assert_eq!(scissor_for_rect([0.0, 0.0, bad, 10.0], origin, size, None), None);
        assert_eq!(scissor_for_rect([0.0, 0.0, 10.0, bad], origin, size, None), None);
        assert_eq!(scissor_for_rect([0.0, 0.0, 10.0, 10.0], [bad, 0.0], size, None), None);
        assert_eq!(scissor_for_rect([0.0, 0.0, 10.0, 10.0], [0.0, bad], size, None), None);
    }

    // Inverted, zero-area, and completely offscreen rects.
    assert_eq!(scissor_for_rect([10.0, 0.0, 10.0, 10.0], origin, size, None), None);
    assert_eq!(scissor_for_rect([20.0, 0.0, 10.0, 10.0], origin, size, None), None);
    assert_eq!(scissor_for_rect([0.0, 5.0, 10.0, 5.0], origin, size, None), None);
    assert_eq!(scissor_for_rect([-50.0, -50.0, -1.0, -1.0], origin, size, None), None);
    assert_eq!(scissor_for_rect([-50.0, 0.0, -0.0, 10.0], origin, size, None), None);
    assert_eq!(scissor_for_rect([64.0, 0.0, 100.0, 48.0], origin, size, None), None);
    assert_eq!(scissor_for_rect([0.0, 48.0, 64.0, 80.0], origin, size, None), None);
    assert_eq!(scissor_for_rect([i32::MAX as f32, 0.0, u32::MAX as f32, 10.0], origin, size, None), None);

    // Negative origin/rect clamping and subpixel floor/ceil rounding.
    assert_eq!(
        scissor_for_rect([-10.5, -3.2, 12.1, 8.9], origin, size, None),
        Some([0, 0, 13, 9]),
    );
    assert_eq!(
        scissor_for_rect([25.2, 15.8, 200.0, 200.0], [20.0, 10.0], size, None),
        Some([5, 5, 59, 43]),
    );
    assert_eq!(
        scissor_for_rect([99.9, 0.0, 100.5, 10.0], origin, [100, 100], None),
        Some([99, 0, 1, 10]),
    );
    assert_eq!(
        scissor_for_rect([100.0, 0.0, 100.5, 10.0], origin, [100, 100], None),
        None,
    );

    // Huge finite spans saturate cleanly without float-to-u32 or integer overflow.
    assert_eq!(
        scissor_for_rect([-f32::MAX, -f32::MAX, f32::MAX, f32::MAX], origin, size, None),
        Some([0, 0, 64, 48]),
    );
    assert_eq!(
        scissor_for_rect(
            [-(i32::MAX as f32), -(i32::MAX as f32), u32::MAX as f32, u32::MAX as f32],
            origin,
            [u32::MAX, u32::MAX],
            None,
        ),
        Some([0, 0, u32::MAX, u32::MAX]),
    );
    assert_eq!(
        scissor_for_rect([0.0, 0.0, 128.0, 128.0], origin, size, Some([10, 10, u32::MAX, u32::MAX])),
        Some([10, 10, 54, 38]),
    );
    assert_eq!(
        scissor_for_rect([0.0, 0.0, 128.0, 128.0], origin, size, Some([u32::MAX, u32::MAX, u32::MAX, u32::MAX])),
        None,
    );
    assert_eq!(scissor_for_rect([0.0, 0.0, 64.0, 48.0], origin, size, Some([64, 0, 10, 10])), None);
    assert_eq!(scissor_for_rect([0.0, 0.0, 64.0, 48.0], origin, size, Some([0, 48, 10, 10])), None);
    assert_eq!(scissor_for_rect([0.0, 0.0, 64.0, 48.0], origin, size, Some([10, 10, 0, 10])), None);

    // Combined outer + bound intersection and clamp/intersect helpers.
    assert_eq!(
        scissor_for_rect_bounded(
            [0.0, 0.0, 128.0, 128.0],
            origin,
            size,
            Some([10, 10, u32::MAX, u32::MAX]),
            Some([20, 15, u32::MAX, u32::MAX]),
        ),
        Some([20, 15, 44, 33]),
    );
    assert_eq!(
        scissor_for_rect_bounded(
            [0.0, 0.0, 128.0, 128.0],
            origin,
            size,
            Some([0, 0, 20, 20]),
            Some([20, 0, 20, 20]),
        ),
        None,
    );
    assert_eq!(clamp_scissor_rect([10, 10, u32::MAX, u32::MAX], size), Some([10, 10, 54, 38]));
    assert_eq!(clamp_scissor_rect([64, 0, 1, 1], size), None);
    assert_eq!(clamp_scissor_rect([0, 0, 10, 0], size), None);
    assert_eq!(clamp_scissor_rect([0, 0, 10, 10], [0, 10]), None);
    assert_eq!(
        intersect_scissor_rects([10, 10, u32::MAX, 20], [25, 15, u32::MAX, u32::MAX]),
        Some([25, 15, u32::MAX - 25, 15]),
    );
    assert_eq!(intersect_scissor_rects([0, 0, 10, 10], [10, 10, 5, 5]), None);
    // Strictly disjoint rects must not underflow `x1 - x0` / `y1 - y0` in debug builds.
    assert_eq!(intersect_scissor_rects([0, 0, 10, 10], [20, 0, 10, 10]), None);
    assert_eq!(intersect_scissor_rects([0, 0, 10, 10], [0, 25, 10, 10]), None);
    assert_eq!(intersect_scissor_rects([30, 30, 10, 10], [0, 0, 5, 5]), None);
    assert_eq!(intersect_scissor_rects([0, 0, 10, 10], [u32::MAX, u32::MAX, 1, 1]), None);
    assert_eq!(clamp_scissor_rect([100, 100, 10, 10], [64, 48]), None);
}

#[test]
fn strip_extent_and_bucket_reject_zero_nonfinite_and_overflow() {
    crate::install_fx_bootstrap();
    assert_eq!(validated_strip_extent([0.0, 0.0, 10.0, 10.0], [0, 10]), None);
    assert_eq!(validated_strip_extent([0.0, 0.0, 10.0, 10.0], [10, 0]), None);
    assert_eq!(validated_strip_extent([f32::NAN, 0.0, 10.0, 10.0], [64, 64]), None);
    assert_eq!(validated_strip_extent([0.0, 0.0, f32::INFINITY, 10.0], [64, 64]), None);
    assert_eq!(validated_strip_extent([10.0, 0.0, 5.0, 10.0], [64, 64]), None);
    assert_eq!(validated_strip_extent([0.0, 0.0, 0.5, 10.0], [64, 64]), None);
    assert_eq!(validated_strip_extent([0.0, 0.0, 65.0, 10.0], [64, 64]), None);
    assert_eq!(validated_strip_extent([-f32::MAX, 0.0, f32::MAX, 10.0], [u32::MAX, u32::MAX]), None);
    assert_eq!(validated_strip_extent([4.0, 8.0, 20.0, 40.0], [64, 64]), Some([16, 32]));

    assert_eq!(strip_bucket([0.0, 0.0, 100.0, 24.0], 0), None);
    assert_eq!(strip_bucket([0.0, 0.0, 65.0, 64.0], 100), None);
    assert_eq!(strip_bucket([0.0, 0.0, u32::MAX as f32, 64.0], u32::MAX), None);
    assert_eq!(strip_bucket([0.0, 0.0, 100.0, 24.0], 8192), Some(([128, 64], [100, 24])));

    let edges = [
        ScrollFadeBlurEdge::default(),
        ScrollFadeBlurEdge { strip_width_px: 24.0, sigma_edge_px: 4.0 },
        ScrollFadeBlurEdge::default(),
        ScrollFadeBlurEdge { strip_width_px: 24.0, sigma_edge_px: 4.0 },
    ];
    assert_eq!(compute_strip_layout([f32::NAN, 0.0, 100.0, 100.0], edges).active_count(), 0);
    assert_eq!(compute_strip_layout([-f32::MAX, 0.0, f32::MAX, 100.0], edges).active_count(), 0);
    let huge = compute_strip_layout([1.0e38, 1.0e38, 1.0e38 + 1.0e32, 1.0e38 + 1.0e32], edges);
    assert!(huge.strips.iter().flatten().all(|s| s.vis_rect.iter().all(|v| v.is_finite())));
}

#[test]
fn packed_strip_uniform_stride_and_bytes_align_without_overlap() {
    use crate::layer_blur::{MIN_UNIFORM_ALIGN, packed_uniform_stride, uniform_slot_offset};

    let u_size = std::mem::size_of::<ScrollFadeBlurUniforms>() as u64;
    assert_eq!(STRIP_UNIFORM_SLOTS, 2);
    assert_eq!(u_size, 64);

    for (min_align, want) in [
        (0u32, 256u64),
        (16, 256),
        (256, 256),
        (300, 512),
        (512, 512),
        (1024, 1024),
        (u32::MAX, 1u64 << 32),
    ] {
        let stride = strip_uniform_stride(min_align);
        assert_eq!(stride, want, "min_align={min_align}");
        let Some(total) = stride.checked_mul(STRIP_UNIFORM_SLOTS as u64) else { panic!("uniform stride overflow"); };
        let off0 = uniform_slot_offset(0, stride);
        let off1 = uniform_slot_offset(1, stride);
        assert_eq!(off0, 0);
        assert_eq!(off1, stride);
        assert_eq!(off1 % u64::from(MIN_UNIFORM_ALIGN), 0);
        assert!(off0 + u_size <= off1);
        assert!(off1 + u_size <= total);
    }

    for (size, min_align, want) in [
        (48u64, 256u32, 256u64),
        (80, 256, 256),
        (257, 256, 512),
        (300, 512, 512),
        (513, 512, 1024),
    ] {
        assert_eq!(packed_uniform_stride(size, min_align), want);
    }

    let p1 = ScrollFadeBlurUniforms {
        edge_dir: [1.0, 2.0, 3.0, 4.0],
        curve_origin: [5.0, 6.0, 7.0, 8.0],
        valid_bounds: [9.0, 10.0, 11.0, 12.0],
        pass_axis: [13.0, 14.0, 15.0, 16.0],
    };
    let p2 = ScrollFadeBlurUniforms {
        edge_dir: [21.0, 22.0, 23.0, 24.0],
        curve_origin: [25.0, 26.0, 27.0, 28.0],
        valid_bounds: [29.0, 30.0, 31.0, 32.0],
        pass_axis: [33.0, 34.0, 35.0, 36.0],
    };
    let packed = pack_strip_uniforms(&p1, &p2);
    assert_eq!(packed.len(), PACKED_STRIP_UNIFORM_BYTES);
    assert_eq!(&packed[..64], bytemuck::bytes_of(&p1));
    assert!(packed[64..256].iter().all(|&b| b == 0));
    assert_eq!(&packed[256..320], bytemuck::bytes_of(&p2));
}

#[test]
fn quad_slot_pool_grows_defers_busy_slots_invalidates_and_resets() {
    use std::sync::Arc;
    use super::super::descriptor::{DescriptorCommit, DescriptorCtx, DescriptorSlot, QUAD_BYTES};
    use super::super::encode::TargetEncodeSync;

    let counts = |p: &QuadSlotPool| (p.capacity(), p.free.len(), p.pending.len());
    let mut pool = QuadSlotPool::default();
    assert_eq!(counts(&pool), (0, 0, 0));

    for i in 0..INITIAL_QUAD_SLAB_CAP {
        assert_eq!(pool.alloc(), Some(i));
        assert_eq!(quad_slot_offset(i), (i as u64) * (QUAD_BYTES as u64));
    }
    assert_eq!(counts(&pool), (INITIAL_QUAD_SLAB_CAP, 0, 0));

    let idle = Arc::new(TargetEncodeSync::default());
    pool.release(5, &idle, false);
    assert_eq!(counts(&pool), (INITIAL_QUAD_SLAB_CAP, 1, 0));
    assert_eq!(pool.alloc(), Some(5));
    assert_eq!(counts(&pool), (INITIAL_QUAD_SLAB_CAP, 0, 0));

    let busy_reader = Arc::new(TargetEncodeSync::default());
    busy_reader.on_read();
    pool.release(3, &busy_reader, false);
    pool.reclaim();
    assert_eq!(counts(&pool), (INITIAL_QUAD_SLAB_CAP, 0, 1));
    // Must not reuse the reader-busy slot; grows power-of-two instead.
    assert_eq!(pool.alloc(), Some(INITIAL_QUAD_SLAB_CAP));
    assert_eq!(counts(&pool), (INITIAL_QUAD_SLAB_CAP * 2, 0, 1));

    let busy_writer = Arc::new(TargetEncodeSync::default());
    busy_writer.on_record(1);
    pool.release(4, &busy_writer, false);
    assert_eq!(counts(&pool), (INITIAL_QUAD_SLAB_CAP * 2, 0, 2));
    pool.on_buffer_replaced();
    assert_eq!(counts(&pool), (INITIAL_QUAD_SLAB_CAP * 2, 2, 0));
    assert_eq!(pool.alloc(), Some(4));
    assert_eq!(pool.alloc(), Some(3));

    pool.release(7, &busy_reader, true);
    assert_eq!(counts(&pool), (INITIAL_QUAD_SLAB_CAP * 2, 1, 0));

    pool.reset();
    assert_eq!(counts(&pool), (0, 0, 0));
    assert_eq!(pool.alloc(), Some(0));
    assert_eq!(counts(&pool), (INITIAL_QUAD_SLAB_CAP, 0, 0));

    // Confirming a quad slot then replacing the descriptor on slab reallocation forces re-upload.
    let ctx = DescriptorCtx { lost_gen: 0, error_gen: 0, device_lost: false };
    let mut commit = DescriptorCommit::default();
    let bytes = [0xABu8; QUAD_BYTES];
    let mut slot = DescriptorSlot::<QUAD_BYTES>::new();
    assert!(slot.needs_upload(&bytes, ctx, &mut commit));
    assert!(commit.confirm_pending());
    assert!(slot.is_confirmed_for(ctx));
    assert!(!slot.needs_upload(&bytes, ctx, &mut commit));
    slot = DescriptorSlot::new();
    assert!(!slot.is_confirmed_for(ctx));
    assert!(slot.needs_upload(&bytes, ctx, &mut commit));
}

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
fn test_device_and_queue() -> Option<(rune_gpu::Device, rune_gpu::Queue)> {
    let instance = rune_gpu::Instance::new(rune_gpu::InstanceDescriptor::new_without_display_handle());
    if let Ok(adapter) =
        rune_core::task::block_on(instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()))
        && let Ok(pair) =
            rune_core::task::block_on(adapter.request_device(&rune_gpu::DeviceDescriptor::default()))
    {
        return Some(pair);
    }
    #[cfg(feature = "test-gpu-noop")]
    {
        let mut descriptor = rune_gpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = rune_gpu::Backends::NOOP;
        descriptor.backend_options.noop.enable = true;
        let instance = rune_gpu::Instance::new(descriptor);
        let adapter = rune_core::task::block_on(
            instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()),
        )
        .ok()?;
        rune_core::task::block_on(adapter.request_device(&rune_gpu::DeviceDescriptor::default())).ok()
    }
    #[cfg(not(feature = "test-gpu-noop"))]
    {
        None
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn make_rect(rect: [f32; 4], fill: [f32; 4]) -> crate::Instance {
    crate::Instance {
        rect,
        fill,
        params: [0.0, crate::KIND_RECT, 0.0, 1.0],
        clip: crate::NO_CLIP,
        ..bytemuck::Zeroable::zeroed()
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn make_top_sfb(clip: [f32; 4], strip_width_px: f32) -> (LayerScrollFadeBlurDraw, crate::Instance) {
    let draw = LayerScrollFadeBlurDraw::new(
        0,
        clip,
        [
            ScrollFadeBlurEdge::default(),
            ScrollFadeBlurEdge { strip_width_px, sigma_edge_px: 4.0 },
            ScrollFadeBlurEdge::default(),
            ScrollFadeBlurEdge::default(),
        ],
    )
    .expect("active top strip");
    let mut begin = crate::Instance::begin_layer(
        [clip[0], clip[1], clip[2] - clip[0], clip[3] - clip[1]],
        clip,
        crate::LayerSpec::default(),
    );
    begin.params[3] = LAYER_SCROLL_FADE_BLUR_PARAM;
    begin.uv = crate::pack_u64_f32(draw.state_hash);
    (draw, begin)
}

#[cfg(not(target_arch = "wasm32"))]
fn top_strip(r: &crate::Renderer) -> &gpu::StripTarget {
    r.layers_fx().scroll_fade_blur.get(0).expect("active sfb").strips[1].as_ref().expect("top strip")
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn strip_reuse_requires_confirmed_target_encode_sync() {
    crate::install_fx_bootstrap();
    let Some((device, queue)) = test_device_and_queue() else { return };
    crate::layers::register_layer_effects();
    let mut renderer = crate::Renderer::new(&device, crate::OFFSCREEN_FORMAT);
    renderer.set_host_hooks(Some(std::sync::Arc::new(LiveHostHooks)));
    let mut atlas = rune_text::Atlas::new();
    let vp = (128u32, 128u32);
    let (draw, begin) = make_top_sfb([0.0, 0.0, 128.0, 128.0], 24.0);
    let mut instances = vec![
        begin,
        make_rect([4.0, 4.0, 120.0, 120.0], [1.0, 0.0, 0.0, 1.0]),
        crate::Instance::end_layer(),
    ];
    renderer.set_layer_scroll_fade_blurs(std::slice::from_ref(&draw));
    renderer.next_instances(1, None, &instances);
    renderer.prepare_ui(&device, &queue, &mut atlas, &instances, vp);
    let staging = renderer.uploads.staging.as_ref().expect("staging").clone();
    assert!(!top_strip(&renderer).skip_render);
    assert!(!top_strip(&renderer).src.encode_sync.is_confirmed());

    // Frame 1: confirmed submit + poll marks `TargetEncodeSync` and descriptors confirmed.
    let mut enc1 = device.create_command_encoder(&Default::default());
    renderer.encode_layers(&mut enc1);
    renderer.submit(&queue, enc1);
    device.poll(rune_gpu::PollType::wait_indefinitely()).expect("poll");
    assert!(top_strip(&renderer).src.encode_sync.is_confirmed());

    // Frame 2: promotes `skip_render = true` and `can_keep_unchanged_layers` returns `true`.
    renderer.next_instances(2, None, &instances);
    renderer.prepare_ui(&device, &queue, &mut atlas, &instances, vp);
    assert!(top_strip(&renderer).skip_render);
    assert!(renderer.can_keep_unchanged_layers(instances.len(), vp, &staging));

    // Frame 3: change rect fill (keeping projection and pass1 uniforms unchanged & confirmed),
    // encode only the strip without flushing staging, and drop the encoder without submitting.
    instances[1].fill = [0.0, 0.0, 1.0, 1.0];
    renderer.next_instances(3, None, &instances);
    renderer.prepare_ui(&device, &queue, &mut atlas, &instances, vp);
    assert!(!top_strip(&renderer).skip_render);
    let lost_before = staging.lost();
    {
        let mut enc3 = device.create_command_encoder(&Default::default());
        let mut first = true;
        renderer.encode_scroll_fade_blur_layer(&mut enc3, 0, &mut first, None);
        assert!(top_strip(&renderer).src.encode_sync.has_unsubmitted());
        assert!(!top_strip(&renderer).src.encode_sync.is_confirmed());
    }
    assert_eq!(staging.lost(), lost_before);
    assert!(!top_strip(&renderer).src.encode_sync.is_confirmed());
    assert!(!top_strip(&renderer).src.encode_sync.has_unsubmitted());
    assert!(!renderer.can_keep_unchanged_layers(instances.len(), vp, &staging));

    // Frame 4: identical scene MUST miss strip reuse because `enc3` was dropped unsubmitted.
    renderer.next_instances(4, None, &instances);
    renderer.prepare_ui(&device, &queue, &mut atlas, &instances, vp);
    assert!(!top_strip(&renderer).skip_render);
    assert!(!renderer.can_keep_unchanged_layers(instances.len(), vp, &staging));

    // Frame 4: held unsubmitted encoder prevents recycling the in-flight strip on Frame 5.
    let mut enc4 = device.create_command_encoder(&Default::default());
    let mut first = true;
    renderer.encode_scroll_fade_blur_layer(&mut enc4, 0, &mut first, None);
    let in_flight_id = top_strip(&renderer).src.identity;
    renderer.next_instances(5, None, &instances);
    renderer.prepare_ui(&device, &queue, &mut atlas, &instances, vp);
    assert!(!top_strip(&renderer).skip_render);
    assert_ne!(top_strip(&renderer).src.identity, in_flight_id);
    drop(enc4);

    // `before_submit` followed by drop without `queue.submit` clears confirmation.
    {
        let mut enc5 = device.create_command_encoder(&Default::default());
        renderer.encode_layers(&mut enc5);
        renderer.before_submit(&mut enc5);
    }
    assert!(!top_strip(&renderer).src.encode_sync.is_confirmed());

    // Direct `queue.submit` bypassing `before_submit` leaves sync unconfirmed after completion.
    renderer.next_instances(6, None, &instances);
    renderer.prepare_ui(&device, &queue, &mut atlas, &instances, vp);
    let mut enc6 = device.create_command_encoder(&Default::default());
    renderer.encode_layers(&mut enc6);
    renderer.submit_uploads();
    queue.submit([enc6.finish()]);
    device.poll(rune_gpu::PollType::wait_indefinitely()).expect("poll");
    assert!(!top_strip(&renderer).src.encode_sync.is_confirmed());

    // Confirmed submit restores reuse, and explicit invalidation rejects `can_keep_unchanged_layers`.
    renderer.next_instances(7, None, &instances);
    renderer.prepare_ui(&device, &queue, &mut atlas, &instances, vp);
    let mut enc7 = device.create_command_encoder(&Default::default());
    renderer.encode_layers(&mut enc7);
    renderer.submit(&queue, enc7);
    device.poll(rune_gpu::PollType::wait_indefinitely()).expect("poll");
    renderer.next_instances(8, None, &instances);
    renderer.prepare_ui(&device, &queue, &mut atlas, &instances, vp);
    assert!(top_strip(&renderer).skip_render);
    assert!(renderer.can_keep_unchanged_layers(instances.len(), vp, &staging));
    top_strip(&renderer).src.encode_sync.invalidate();
    assert!(!renderer.can_keep_unchanged_layers(instances.len(), vp, &staging));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn child_bind_group_cache_hits_and_invalidates_on_resource_change() {
    crate::install_fx_bootstrap();
    let Some((device, queue)) = test_device_and_queue() else { return };
    crate::layers::register_layer_effects();
    let mut renderer = crate::Renderer::new(&device, crate::OFFSCREEN_FORMAT);
    renderer.set_host_hooks(Some(std::sync::Arc::new(LiveHostHooks)));
    let vp = (128u32, 128u32);
    let (draw, begin) = make_top_sfb([0.0, 0.0, 128.0, 128.0], 32.0);
    let build = |child_y: f32, fill: [f32; 4]| {
        vec![
            begin,
            crate::Instance::begin_layer(
                [8.0, child_y, 100.0, 36.0],
                [8.0, child_y, 108.0, child_y + 36.0],
                crate::LayerSpec { opacity: 0.5, ..Default::default() },
            ),
            make_rect([8.0, child_y, 100.0, 36.0], fill),
            crate::Instance::end_layer(),
            crate::Instance::end_layer(),
        ]
    };
    let make_globals_buf = || {
        rune_staging::OwnedBuffer::from(device.create_buffer(&rune_gpu::BufferDescriptor {
            label: Some("test child globals"),
            size: std::mem::size_of::<rune_paint::Globals>() as u64,
            usage: rune_gpu::BufferUsages::UNIFORM | rune_gpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        }))
    };
    let make_layer_tex = |fmt: rune_gpu::TextureFormat| {
        rune_staging::OwnedTexture::from(device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some("test child tex"),
            size: rune_gpu::Extent3d { width: 64, height: 64, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: rune_gpu::TextureDimension::D2,
            format: fmt,
            usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT
                | rune_gpu::TextureUsages::TEXTURE_BINDING
                | rune_gpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        }))
    };

    renderer.set_layer_scroll_fade_blurs(std::slice::from_ref(&draw));
    let instances1 = build(4.0, [1.0, 0.0, 0.0, 1.0]);
    renderer.prepare_layers(&device, &queue, &instances1, vp);
    assert_eq!(renderer.layers_fx().scroll_fade_blur.child_bind_creates, 1);
    assert_eq!(top_strip(&renderer).child_composites.len(), 1);
    let bg1 = top_strip(&renderer).child_composites[0].bind_group.clone();
    let child_idx = top_strip(&renderer).child_composites[0].child_idx;

    // Re-preparing with changed child fill (same target/bindings/globals) hits the cache.
    let instances2 = build(4.0, [0.0, 1.0, 0.0, 1.0]);
    renderer.prepare_layers(&device, &queue, &instances2, vp);
    assert_eq!(renderer.layers_fx().scroll_fade_blur.child_bind_creates, 1);
    assert_eq!(top_strip(&renderer).child_composites.len(), 1);
    assert_eq!(top_strip(&renderer).child_composites[0].bind_group, bg1);

    // Redundant `rebind_scroll_fade_blur_composites` also hits the cache.
    renderer.rebind_scroll_fade_blur_composites(&device);
    assert_eq!(renderer.layers_fx().scroll_fade_blur.child_bind_creates, 1);
    assert_eq!(top_strip(&renderer).child_composites[0].bind_group, bg1);

    // Switching to a custom per-layer globals buffer invalidates and rebuilds.
    renderer.layers_fx_mut().plan[child_idx].fade_stops = Some([0.0, 0.0]);
    renderer.layers_fx_mut().targets[child_idx].as_mut().expect("child").composite_globals =
        Some((make_globals_buf(), [0; 8]));
    renderer.rebind_scroll_fade_blur_composites(&device);
    assert_eq!(renderer.layers_fx().scroll_fade_blur.child_bind_creates, 2);
    let bg2 = top_strip(&renderer).child_composites[0].bind_group.clone();
    assert_ne!(bg2, bg1);

    // Replacing the custom globals buffer with a distinct allocation (same `identity`) invalidates.
    renderer.layers_fx_mut().targets[child_idx].as_mut().expect("child").composite_globals =
        Some((make_globals_buf(), [0; 8]));
    renderer.rebind_scroll_fade_blur_composites(&device);
    assert_eq!(renderer.layers_fx().scroll_fade_blur.child_bind_creates, 3);
    let bg3 = top_strip(&renderer).child_composites[0].bind_group.clone();
    assert_ne!(bg3, bg2);

    // Replacing the underlying texture handle (same `identity`) invalidates immediately.
    let fmt = renderer.layer_format();
    renderer.layers_fx_mut().targets[child_idx].as_mut().expect("child").texture = make_layer_tex(fmt);
    renderer.rebind_scroll_fade_blur_composites(&device);
    assert_eq!(renderer.layers_fx().scroll_fade_blur.child_bind_creates, 4);
    let bg4 = top_strip(&renderer).child_composites[0].bind_group.clone();
    assert_ne!(bg4, bg3);

    // Bumping `layers.bindings` invalidates both the child composite and strip composite.
    let comp_before = top_strip(&renderer).composite.clone();
    renderer.layers.bindings += 1;
    renderer.rebind_scroll_fade_blur_composites(&device);
    assert_eq!(renderer.layers_fx().scroll_fade_blur.child_bind_creates, 5);
    assert_ne!(top_strip(&renderer).child_composites[0].bind_group, bg4);
    assert_ne!(top_strip(&renderer).composite, comp_before);

    // Direct `ChildCompositeKey::matches` coverage for layout, sampler, and projection slab fields.
    let key = top_strip(&renderer).child_composites[0].key.clone();
    let other_tex = make_layer_tex(fmt);
    let other_buf = make_globals_buf();
    let other_sampler = device.create_sampler(&rune_gpu::SamplerDescriptor::default());
    let other_layout = device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
        label: Some("test other layout"),
        entries: &pass2_bind_entries(),
    });
    let base = ChildCompositeSpec {
        target_identity: key.target_identity,
        bindings: key.bindings,
        slab_gen: key.slab_gen,
        src_slab_slot: key.src_slab_slot,
        proj_offset: key.proj_offset,
        used_custom_globals: key.used_custom_globals,
        texture: &key.texture,
        globals: &key.globals,
        proj_buffer: key.proj_buffer.as_ref(),
        sampler: &key.sampler,
        mip_sampler: key.mip_sampler.as_ref(),
        layout: &key.layout,
    };
    assert!(key.matches(&base));
    assert!(!key.matches(&ChildCompositeSpec { target_identity: base.target_identity + 1, ..base }));
    assert!(!key.matches(&ChildCompositeSpec { slab_gen: base.slab_gen + 1, ..base }));
    assert!(!key.matches(&ChildCompositeSpec { src_slab_slot: base.src_slab_slot + 1, ..base }));
    assert!(!key.matches(&ChildCompositeSpec { proj_offset: Some(999), ..base }));
    assert!(!key.matches(&ChildCompositeSpec { texture: &*other_tex, ..base }));
    assert!(!key.matches(&ChildCompositeSpec { globals: &*other_buf, ..base }));
    assert!(!key.matches(&ChildCompositeSpec { proj_buffer: Some(&*other_buf), ..base }));
    assert!(!key.matches(&ChildCompositeSpec { sampler: &other_sampler, ..base }));
    assert!(!key.matches(&ChildCompositeSpec { mip_sampler: Some(&other_sampler), ..base }));
    assert!(!key.matches(&ChildCompositeSpec { layout: &other_layout, ..base }));

    // Scrolling the child out of the strip evicts its cached entry immediately.
    let instances_far = build(88.0, [0.0, 1.0, 0.0, 1.0]);
    renderer.prepare_layers(&device, &queue, &instances_far, vp);
    assert!(top_strip(&renderer).child_composites.is_empty());

    // Zero-size viewport downgrades active strips cleanly without allocating.
    renderer.prepare_layers(&device, &queue, &instances1, (0, 0));
    assert!(!renderer.layers_fx().scroll_fade_blur.has_targets());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn child_bind_group_selects_full_mips_when_valid_and_rebuilds_on_mip_sampler_change() {
    use std::sync::atomic::Ordering;

    crate::install_fx_bootstrap();
    let Some((device, queue)) = test_device_and_queue() else { return };
    crate::layers::register_layer_effects();
    let mut renderer = crate::Renderer::new(&device, crate::OFFSCREEN_FORMAT);
    renderer.set_host_hooks(Some(std::sync::Arc::new(LiveHostHooks)));
    let vp = (128u32, 128u32);
    let (draw, begin) = make_top_sfb([0.0, 0.0, 128.0, 128.0], 32.0);
    let instances = vec![
        begin,
        crate::Instance::begin_layer(
            [8.0, 4.0, 100.0, 36.0],
            [8.0, 4.0, 108.0, 40.0],
            crate::LayerSpec { opacity: 0.5, ..Default::default() },
        ),
        make_rect([8.0, 4.0, 100.0, 36.0], [1.0, 0.0, 0.0, 1.0]),
        crate::Instance::end_layer(),
        crate::Instance::end_layer(),
    ];
    renderer.set_layer_scroll_fade_blurs(std::slice::from_ref(&draw));
    renderer.prepare_layers(&device, &queue, &instances, vp);
    let child_idx = top_strip(&renderer).child_composites[0].child_idx;
    {
        let entry = &top_strip(&renderer).child_composites[0];
        let tc = renderer.layers_fx().targets[child_idx].as_ref().expect("child");
        assert!(entry.bind_group_mip0.is_none());
        assert!(entry.key.mip_sampler.is_none());
        assert_eq!(entry.bind_group_for(tc), &entry.bind_group);
    }

    let fmt = renderer.layer_format();
    let mip_tex = rune_staging::OwnedTexture::from(device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("test multi-mip child tex"),
        size: rune_gpu::Extent3d { width: 64, height: 64, depth_or_array_layers: 1 },
        mip_level_count: 4,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: fmt,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT
            | rune_gpu::TextureUsages::TEXTURE_BINDING
            | rune_gpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    }));
    let mip_sampler_a = device.create_sampler(&rune_gpu::SamplerDescriptor::default());
    let mip_sampler_b = device.create_sampler(&rune_gpu::SamplerDescriptor::default());
    {
        let fx = renderer.layers_fx_mut();
        fx.mip_sampler = Some(mip_sampler_a.clone());
        let tc = fx.targets[child_idx].as_mut().expect("child");
        tc.texture = mip_tex;
        *tc.mips_valid.get_mut() = false;
    }
    renderer.rebind_scroll_fade_blur_composites(&device);
    assert_eq!(renderer.layers_fx().scroll_fade_blur.child_bind_creates, 2);
    let (full_a, mip0_a) = {
        let entry = &top_strip(&renderer).child_composites[0];
        let tc = renderer.layers_fx().targets[child_idx].as_ref().expect("child");
        let mip0 = entry.bind_group_mip0.as_ref().expect("multi-mip fallback").clone();
        assert_ne!(entry.bind_group, mip0);
        assert_eq!(entry.key.mip_sampler.as_ref(), Some(&mip_sampler_a));
        assert_eq!(entry.bind_group_for(tc), &mip0);
        tc.mips_valid.store(true, Ordering::Release);
        assert_eq!(entry.bind_group_for(tc), &entry.bind_group);
        (entry.bind_group.clone(), mip0)
    };

    // Steady-state rebind stays cached while continuing to serve the full-mip bind group;
    // dropping `mips_valid` back to `false` switches immediately to mip 0.
    renderer.rebind_scroll_fade_blur_composites(&device);
    assert_eq!(renderer.layers_fx().scroll_fade_blur.child_bind_creates, 2);
    {
        let entry = &top_strip(&renderer).child_composites[0];
        let tc = renderer.layers_fx().targets[child_idx].as_ref().expect("child");
        assert_eq!(entry.bind_group_for(tc), &full_a);
        tc.mips_valid.store(false, Ordering::Release);
        assert_eq!(entry.bind_group_for(tc), &mip0_a);
    }

    // Replacing `fx.mip_sampler` invalidates the key and rebuilds the bind-group pair.
    renderer.layers_fx_mut().mip_sampler = Some(mip_sampler_b.clone());
    renderer.rebind_scroll_fade_blur_composites(&device);
    assert_eq!(renderer.layers_fx().scroll_fade_blur.child_bind_creates, 3);
    let entry = &top_strip(&renderer).child_composites[0];
    let tc = renderer.layers_fx().targets[child_idx].as_ref().expect("child");
    assert_ne!(entry.bind_group, full_a);
    assert_eq!(entry.key.mip_sampler.as_ref(), Some(&mip_sampler_b));
    tc.mips_valid.store(true, Ordering::Release);
    assert_eq!(entry.bind_group_for(tc), &entry.bind_group);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn draw_scroll_fade_blur_clamps_overflowing_outer_scissor_to_owned_attachment() {
    crate::install_fx_bootstrap();
    let Some((device, queue)) = test_device_and_queue() else { return };
    crate::layers::register_layer_effects();
    let mut renderer = crate::Renderer::new(&device, crate::OFFSCREEN_FORMAT);
    let mut atlas = rune_text::Atlas::new();
    let vp = (128u32, 128u32);
    let (draw, begin) = make_top_sfb([0.0, 0.0, 128.0, 128.0], 24.0);
    let instances = [
        begin,
        make_rect([0.0, 0.0, 128.0, 128.0], [1.0, 0.0, 0.0, 1.0]),
        crate::Instance::end_layer(),
    ];
    renderer.set_layer_scroll_fade_blurs(std::slice::from_ref(&draw));
    renderer.prepare(&device, &queue, &mut atlas, &instances, vp);
    let small = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("small sfb attachment"),
        size: rune_gpu::Extent3d { width: 48, height: 32, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: crate::OFFSCREEN_FORMAT,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT
            | rune_gpu::TextureUsages::COPY_SRC
            | rune_gpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    let view = small.create_view(&Default::default());
    let mut enc = device.create_command_encoder(&Default::default());
    renderer.encode_layers(&mut enc);
    let pass = enc
        .begin_render_pass(&rune_gpu::RenderPassDescriptor {
            label: Some("small sfb pass"),
            color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Load, store: rune_gpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        })
        .forget_lifetime();
    let mut active = crate::pass::ActivePass::owned_timed(pass, &mut enc, &view, None);
    if let crate::pass::ActivePass::Owned(owned) = &mut active {
        owned.scissor = Some([10, 10, u32::MAX, u32::MAX]);
    }
    renderer.draw_scroll_fade_blur_layer(&mut active, crate::OFFSCREEN_FORMAT, 0, None, &mut |_, _| {});
    assert_eq!(active.scissor(), Some([10, 10, 38, 22]));
    drop(active);
    drop(enc);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn cached_strip_read_tracks_reader_and_blocks_reuse_until_submit() {
    crate::install_fx_bootstrap();
    let Some((device, queue)) = test_device_and_queue() else { return };
    crate::layers::register_layer_effects();
    let mut renderer = crate::Renderer::new(&device, crate::OFFSCREEN_FORMAT);
    renderer.set_host_hooks(Some(std::sync::Arc::new(LiveHostHooks)));
    let mut atlas = rune_text::Atlas::new();
    let vp = (128u32, 128u32);
    let (draw, begin) = make_top_sfb([0.0, 0.0, 128.0, 128.0], 24.0);
    let mut instances = vec![
        begin,
        make_rect([4.0, 4.0, 120.0, 120.0], [1.0, 0.0, 0.0, 1.0]),
        crate::Instance::end_layer(),
    ];

    // Seed and confirm the strip on Frame 1, then promote `skip_render = true` on Frame 2.
    renderer.set_layer_scroll_fade_blurs(std::slice::from_ref(&draw));
    renderer.next_instances(1, None, &instances);
    renderer.prepare_ui(&device, &queue, &mut atlas, &instances, vp);
    let mut enc1 = device.create_command_encoder(&Default::default());
    renderer.encode_layers(&mut enc1);
    renderer.submit(&queue, enc1);
    device.poll(rune_gpu::PollType::wait_indefinitely()).expect("poll");

    renderer.next_instances(2, None, &instances);
    renderer.prepare_ui(&device, &queue, &mut atlas, &instances, vp);
    assert!(top_strip(&renderer).skip_render);
    let cached_id = top_strip(&renderer).src.identity;
    let cached_sync = std::sync::Arc::clone(&top_strip(&renderer).src.encode_sync);
    let cached_tmp = top_strip(&renderer).tmp.clone_handle();
    let cached_quad_slot = top_strip(&renderer).quad_slot;
    assert!(renderer.layers_fx().scroll_fade_blur.quad_slice(cached_quad_slot).is_some());
    assert!(!cached_sync.has_unsubmitted_readers());

    // Frame 2 hits the cached strip and records a reader on the unsubmitted encoder.
    let mut reader_enc = device.create_command_encoder(&Default::default());
    let mut first = true;
    renderer.encode_scroll_fade_blur_layer(&mut reader_enc, 0, &mut first, None);
    assert!(cached_sync.has_unsubmitted_readers());

    // While `reader_enc` is held, a re-prepare allocates a fresh strip instead of overwriting
    // the in-flight strip's textures, uniforms, or quad buffer.
    instances[1].fill = [0.0, 1.0, 0.0, 1.0];
    renderer.next_instances(3, None, &instances);
    renderer.prepare_ui(&device, &queue, &mut atlas, &instances, vp);
    assert!(!top_strip(&renderer).skip_render);
    assert_ne!(top_strip(&renderer).src.identity, cached_id);
    assert_ne!(top_strip(&renderer).tmp.as_ref(), &cached_tmp);
    assert_ne!(top_strip(&renderer).quad_slot, cached_quad_slot);

    // Dropping `reader_enc` unsubmitted clears `has_unsubmitted_readers()` cleanly.
    drop(reader_enc);
    assert!(!cached_sync.has_unsubmitted_readers());

    // Once a reader submits via `Renderer::submit`, an unchanged cached strip is reused in place.
    let mut enc3 = device.create_command_encoder(&Default::default());
    renderer.encode_layers(&mut enc3);
    renderer.submit(&queue, enc3);
    device.poll(rune_gpu::PollType::wait_indefinitely()).expect("poll");
    renderer.next_instances(4, None, &instances);
    renderer.prepare_ui(&device, &queue, &mut atlas, &instances, vp);
    assert!(top_strip(&renderer).skip_render);
    let steady_id = top_strip(&renderer).src.identity;
    let mut reader_enc2 = device.create_command_encoder(&Default::default());
    let mut first = true;
    renderer.encode_scroll_fade_blur_layer(&mut reader_enc2, 0, &mut first, None);
    assert!(top_strip(&renderer).src.encode_sync.has_unsubmitted_readers());
    renderer.submit(&queue, reader_enc2);
    assert!(!top_strip(&renderer).src.encode_sync.has_unsubmitted_readers());
    renderer.prepare_layers(&device, &queue, &instances, vp);
    assert_eq!(top_strip(&renderer).src.identity, steady_id);
    assert!(top_strip(&renderer).skip_render);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn fractional_clip_edge_shift_changes_valid_bounds_and_misses_strip_cache() {
    crate::install_fx_bootstrap();
    let Some((device, queue)) = test_device_and_queue() else { return };
    crate::layers::register_layer_effects();
    let mut renderer = crate::Renderer::new(&device, crate::OFFSCREEN_FORMAT);
    renderer.set_host_hooks(Some(std::sync::Arc::new(LiveHostHooks)));
    let mut atlas = rune_text::Atlas::new();
    let vp = (128u32, 128u32);

    // Both clip widths ceil to 128 and share the same `cap_rect`, `tmp_rect`, and top `edge_dir`,
    // while differing in Pass 1 `valid_bounds[2]` (`hi_x`).
    let (draw_a, begin_a) = make_top_sfb([0.0, 0.0, 127.8, 128.0], 24.0);
    let (draw_b, begin_b) = make_top_sfb([0.0, 0.0, 127.2, 128.0], 24.0);
    let geom_a = StripLayout::from_draw(&draw_a).strips[1].expect("strip a");
    let geom_b = StripLayout::from_draw(&draw_b).strips[1].expect("strip b");
    assert_eq!(geom_a.cap_rect, geom_b.cap_rect);
    assert_eq!(geom_a.tmp_rect, geom_b.tmp_rect);
    assert_eq!(geom_a.edge_dir, geom_b.edge_dir);
    assert_ne!(
        geom_a.pass1_uniforms(draw_a.clip_rect).valid_bounds,
        geom_b.pass1_uniforms(draw_b.clip_rect).valid_bounds,
    );

    let rect = make_rect([4.0, 4.0, 120.0, 120.0], [1.0, 0.0, 0.0, 1.0]);
    let instances_a = [begin_a, rect, crate::Instance::end_layer()];
    let instances_b = [begin_b, rect, crate::Instance::end_layer()];

    renderer.set_layer_scroll_fade_blurs(std::slice::from_ref(&draw_a));
    renderer.next_instances(1, None, &instances_a);
    renderer.prepare_ui(&device, &queue, &mut atlas, &instances_a, vp);
    let mut enc1 = device.create_command_encoder(&Default::default());
    renderer.encode_layers(&mut enc1);
    renderer.submit(&queue, enc1);
    device.poll(rune_gpu::PollType::wait_indefinitely()).expect("poll");

    renderer.next_instances(2, None, &instances_a);
    renderer.prepare_ui(&device, &queue, &mut atlas, &instances_a, vp);
    assert!(top_strip(&renderer).skip_render);

    // Shifting only the fractional right clip edge must invalidate the cached strip.
    let staging = renderer.uploads.staging.as_ref().expect("staging").clone();
    renderer.set_layer_scroll_fade_blurs(std::slice::from_ref(&draw_b));
    assert!(!renderer.can_keep_unchanged_layers(instances_b.len(), vp, &staging));
    renderer.next_instances(3, None, &instances_b);
    renderer.prepare_ui(&device, &queue, &mut atlas, &instances_b, vp);
    assert!(!top_strip(&renderer).skip_render);
}
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn borrowed_draw_range_blocks_strip_reuse_and_rotates_quad_slab() {
    use std::sync::atomic::Ordering;

    crate::install_fx_bootstrap();
    let Some((device, queue)) = test_device_and_queue() else { return };
    crate::layers::register_layer_effects();
    let mut renderer = crate::Renderer::new(&device, crate::OFFSCREEN_FORMAT);
    renderer.set_host_hooks(Some(std::sync::Arc::new(LiveHostHooks)));
    let mut atlas = rune_text::Atlas::new();
    let vp = (128u32, 128u32);
    let (draw, begin) = make_top_sfb([0.0, 0.0, 128.0, 128.0], 24.0);
    let mut instances = vec![begin, make_rect([4.0, 4.0, 120.0, 120.0], [1.0, 0.0, 0.0, 1.0]), crate::Instance::end_layer()];
    let target = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("borrowed sfb target"),
        size: rune_gpu::Extent3d { width: vp.0, height: vp.1, depth_or_array_layers: 1 },
        mip_level_count: 1, sample_count: 1, dimension: rune_gpu::TextureDimension::D2,
        format: crate::OFFSCREEN_FORMAT, view_formats: &[],
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC | rune_gpu::TextureUsages::TEXTURE_BINDING,
    });
    let view = target.create_view(&Default::default());
    let poll = || { if device.poll(rune_gpu::PollType::wait_indefinitely()).is_err() { panic!("poll failed"); } };
    let slab_handle = |r: &crate::Renderer| {
        let Some(s) = r.layers_fx().scroll_fade_blur.quad_slab.as_ref() else { panic!("quad_slab allocated"); };
        s.clone_handle()
    };

    renderer.set_layer_scroll_fade_blurs(std::slice::from_ref(&draw));
    renderer.next_instances(1, None, &instances);
    renderer.prepare_ui(&device, &queue, &mut atlas, &instances, vp);
    let mut enc_a = device.create_command_encoder(&Default::default());
    renderer.encode_layers(&mut enc_a);
    renderer.submit(&queue, enc_a); poll();
    renderer.next_instances(2, None, &instances);
    renderer.prepare_ui(&device, &queue, &mut atlas, &instances, vp);
    assert!(top_strip(&renderer).skip_render);
    let (cached_id, cached_slot, cached_slab) = (top_strip(&renderer).src.identity, top_strip(&renderer).quad_slot, slab_handle(&renderer));

    // Tracked encode_layers + draw leaves `borrowed_read` clear and keeps `quad_slab` intact.
    let mut enc_t = device.create_command_encoder(&Default::default());
    renderer.encode_layers(&mut enc_t);
    renderer.draw(&mut enc_t, &view, [0.0; 4]);
    assert!(!top_strip(&renderer).borrowed_read.load(Ordering::Acquire) && !renderer.layers_fx().scroll_fade_blur.borrowed_read_pending.load(Ordering::Acquire));
    renderer.submit(&queue, enc_t); poll();
    renderer.prepare_layers(&device, &queue, &instances, vp);
    assert_eq!((slab_handle(&renderer), top_strip(&renderer).quad_slot), (cached_slab.clone(), cached_slot));

    // Caller-owned `draw_range` on held encoder B (no `encode_layers`) latches `borrowed_read`.
    let mut enc_b = device.create_command_encoder(&Default::default());
    {
        let mut rpass = enc_b.begin_render_pass(&rune_gpu::RenderPassDescriptor {
            label: Some("borrowed sfb composite"),
            color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                view: &view, depth_slice: None, resolve_target: None,
                ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT), store: rune_gpu::StoreOp::Store },
            })],
            ..Default::default()
        });
        renderer.draw_range(&mut rpass, crate::OFFSCREEN_FORMAT, 0..instances.len() as u32);
    }
    assert!(top_strip(&renderer).borrowed_read.load(Ordering::Acquire) && renderer.layers_fx().scroll_fade_blur.borrowed_read_pending.load(Ordering::Acquire));
    instances[1].fill = [0.0, 1.0, 0.0, 1.0];
    renderer.next_instances(3, None, &instances); renderer.prepare_ui(&device, &queue, &mut atlas, &instances, vp);
    assert_ne!(top_strip(&renderer).src.identity, cached_id);
    assert_ne!(top_strip(&renderer).quad_slot, cached_slot);
    assert_ne!(slab_handle(&renderer), cached_slab);
    assert!(!renderer.layers_fx().scroll_fade_blur.borrowed_read_pending.load(Ordering::Acquire));
    instances[1].fill = [0.0, 0.0, 1.0, 1.0];
    renderer.next_instances(4, None, &instances); renderer.prepare_ui(&device, &queue, &mut atlas, &instances, vp);
    assert_ne!(slab_handle(&renderer), cached_slab);
    renderer.submit(&queue, enc_b); poll();

    // Two tracked encoders: A encodes, B composites via `draw_target_range_with`, A submits;
    // next prepare rotates away from B's strip, slot, and `quad_slab` while B stays unsubmitted.
    renderer.next_instances(5, None, &instances); renderer.prepare_ui(&device, &queue, &mut atlas, &instances, vp);
    let (id_t, slot_t, slab_t) = (top_strip(&renderer).src.identity, top_strip(&renderer).quad_slot, slab_handle(&renderer));
    let (mut enc_ta, mut enc_tb) = (device.create_command_encoder(&Default::default()), device.create_command_encoder(&Default::default()));
    renderer.encode_layers(&mut enc_ta);
    renderer.draw_target_range_with(&mut enc_tb, &view, crate::OFFSCREEN_FORMAT, rune_gpu::LoadOp::Load, 0..instances.len() as u32, &mut |_, _| {});
    renderer.submit(&queue, enc_ta); poll();
    assert!(renderer.uploads.outstanding_encoders.load(Ordering::Acquire) > 0);
    instances[1].fill = [1.0, 1.0, 0.0, 1.0];
    renderer.next_instances(6, None, &instances); renderer.prepare_ui(&device, &queue, &mut atlas, &instances, vp);
    assert_ne!(top_strip(&renderer).src.identity, id_t);
    assert_ne!(top_strip(&renderer).quad_slot, slot_t);
    assert_ne!(slab_handle(&renderer), slab_t);
    renderer.submit(&queue, enc_tb); poll();
}
