//! Unit tests for `FillPass` packed projection uniform alignment, cached per-page `TextureView`
//! invalidation, `FillPass::shrink_if_oversized`, and idle residency reporting (`0` used bytes).

use super::*;

#[test]
fn fill_projection_alignment_packs_four_heights_at_exact_stride() {
    assert_eq!(fill_projection_slot_count(), 4);
    assert_eq!(FILL_PROJECTION_BYTES, 16);
    assert_eq!(FILL_INSTANCE_FLOOR, 64);
    assert_eq!(FILL_INSTANCE_MIN_BYTES, 64 * std::mem::size_of::<Instance>() as u64);

    for min_align in [0u32, 4, 16, 32, 64, 128, 256, 512] {
        let stride = fill_projection_stride(min_align);
        assert!(stride.is_power_of_two(), "stride {stride} must be power of two for align {min_align}");
        assert!(stride >= FILL_PROJECTION_BYTES);
        assert!(stride >= u64::from(min_align));
        assert_eq!(stride % wgpu::COPY_BUFFER_ALIGNMENT, 0);

        let total = fill_projection_buffer_size(min_align);
        assert_eq!(total, 4 * stride);
        for slot in 0..fill_projection_slot_count() {
            let offset = fill_projection_offset(slot, stride);
            if min_align > 0 {
                assert_eq!(offset % u64::from(min_align), 0);
            }
            assert_eq!(offset % stride, 0);
            assert!(offset + FILL_PROJECTION_BYTES <= total);
            if slot + 1 < fill_projection_slot_count() {
                assert!(offset + FILL_PROJECTION_BYTES <= fill_projection_offset(slot + 1, stride));
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn test_device_and_queue() -> Option<(wgpu::Device, wgpu::Queue)> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    if let Ok(adapter) =
        rune_core::task::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
        && let Ok(pair) =
            rune_core::task::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
    {
        return Some(pair);
    }
    #[cfg(feature = "test-gpu-noop")]
    {
        let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = wgpu::Backends::NOOP;
        descriptor.backend_options.noop.enable = true;
        let instance = wgpu::Instance::new(descriptor);
        let adapter =
            rune_core::task::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
                .ok()?;
        rune_core::task::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).ok()
    }
    #[cfg(not(feature = "test-gpu-noop"))]
    {
        None
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn fill_pass_packs_projections_caches_views_shrinks_and_reports_zero_used_when_idle() {
    let Some((device, queue)) = test_device_and_queue() else {
        return;
    };
    let mut renderer = Renderer::new(&device, OFFSCREEN_FORMAT);
    let _ = renderer.select(&device, variant::Event::OutlinesWanted);
    if !matches!(renderer.uber, variant::Uber::Windfoil { .. }) {
        return;
    }
    let _staging = renderer.uploads.staging(&device, &queue);
    let min_align = device.limits().min_uniform_buffer_offset_alignment;
    let page0 = renderer.atlas.clone_handle();

    // 0. Newly adopted Windfoil starts with a lazy FillPass: zero GPU buffers until first fill.
    {
        let variant::Uber::Windfoil { fill, .. } = &renderer.uber else {
            panic!("expected Windfoil uber variant after OutlinesWanted");
        };
        assert!(!fill.is_ready(), "FillPass must remain lazy before first pending outline fill");
        assert_eq!(fill.buffer_breakdown(), (0, 0, 0, 0));
        assert_eq!(fill.buffer_residency_usage(), (0, 0, 0));
    }

    // Materialize FillPass lazily (as `fill_atlas` does on first pending outline fill).
    renderer.ensure_fill_pass(&device);

    let (expected_proj_bytes, grown_tex) = {
        let variant::Uber::Windfoil { fill, .. } = &mut renderer.uber else {
            panic!("expected Windfoil uber variant after OutlinesWanted");
        };
        assert!(fill.is_ready(), "ensure_fill_pass must materialize FillPass");

        // 1. Packed single projection uniform buffer (4 -> 1 GPU allocation).
        let (pb, pc, ib, ic) = fill.buffer_breakdown();
        assert_eq!(pc, 1, "all 4 page-height projections must pack into 1 uniform buffer");
        assert_eq!(pb, fill_projection_buffer_size(min_align));
        assert_eq!(ic, 1);
        assert_eq!(ib, FILL_INSTANCE_MIN_BYTES);

        // 2. Idle FillPass reports 0 used bytes instead of 100% allocated bytes.
        let (alloc, used, allocs) = fill.buffer_residency_usage();
        assert_eq!(alloc, pb + ib);
        assert_eq!(used, 0, "idle FillPass must report 0 used bytes");
        assert_eq!(allocs, 2);

        // 3. Per-page R8Unorm fill TextureView cache hits on steady page and invalidates on resize.
        assert!(fill.cache_page_view(0, &page0), "first fill populates page-0 view cache");
        assert!(!fill.cache_page_view(0, &page0), "steady fill reuses cached page-0 view");
        assert!(fill.cached_page_view(0, &page0).is_some());

        let grown = Renderer::atlas_texture(&device, true, ATLAS_SIZE);
        assert!(
            fill.cached_page_view(0, &grown).is_none(),
            "resized page texture must never hit stale TextureView",
        );
        fill.invalidate_stale_page_views(&grown, &[]);
        assert!(fill.cached_page_view(0, &page0).is_none());
        assert!(fill.cache_page_view(0, &grown));
        assert!(!fill.cache_page_view(0, &grown));

        // 4. Growing FillPass::instances for a 512-fill burst reports exact logical payload
        //    bytes (64 B projection payload + 512 x 128 B instances), excluding uniform padding.
        {
            let (instances, last_fill) = fill.instances_mut_for_test();
            assert!(instances.ensure(&device, 512));
            *last_fill = 512;
        }
        assert!(fill.instances_capacity_for_test() >= 512);
        let (alloc_active, used_active, _) = fill.buffer_residency_usage();
        let expected_proj_payload = (fill_projection_slot_count() as u64) * FILL_PROJECTION_BYTES;
        assert_eq!(expected_proj_payload, 64);
        assert_eq!(
            used_active,
            expected_proj_payload + 512 * std::mem::size_of::<Instance>() as u64,
        );
        assert!(used_active <= alloc_active);

        // 5. FillPass::shrink_if_oversized shrinks >= 4x burst back to the 64-instance (8 KiB) floor.
        assert!(fill.shrink_if_oversized(&device));
        assert_eq!(fill.instances_capacity_for_test(), FILL_INSTANCE_FLOOR);
        assert_eq!(fill.buffer_breakdown().2, FILL_INSTANCE_MIN_BYTES);
        assert_eq!(fill.buffer_residency_usage().1, 0);
        assert!(!fill.shrink_if_oversized(&device), "already at 64-instance floor");

        // Grow again so we also verify Renderer::reset_drawn_frame_buffers_for_give_back shrinks it.
        {
            let (instances, last_fill) = fill.instances_mut_for_test();
            assert!(instances.ensure(&device, 512));
            *last_fill = 512;
        }
        assert!(fill.instances_capacity_for_test() >= 512);
        (pb, grown)
    };
    drop(grown_tex);

    let snap_active = renderer.residency();
    assert!(snap_active.check_invariants());
    let ib_active = snap_active.owner(residency::ResourceOwner::InstanceBuffers);

    assert!(renderer.reset_drawn_frame_buffers_for_give_back());
    let snap_idle = renderer.residency();
    assert!(snap_idle.check_invariants());
    let ib_idle = snap_idle.owner(residency::ResourceOwner::InstanceBuffers);
    assert!(ib_idle.used_bytes < ib_active.used_bytes);

    let variant::Uber::Windfoil { fill, .. } = &renderer.uber else {
        panic!("expected Windfoil uber variant");
    };
    assert_eq!(fill.instances_capacity_for_test(), FILL_INSTANCE_FLOOR);
    assert_eq!(fill.buffer_breakdown(), (expected_proj_bytes, 1, FILL_INSTANCE_MIN_BYTES, 1));
    assert_eq!(fill.buffer_residency_usage(), (expected_proj_bytes + FILL_INSTANCE_MIN_BYTES, 0, 2));
}

#[test]
fn lazy_fill_pass_reports_zero_resources_until_initialized() {
    let mut fill = FillPass::lazy();
    assert!(!fill.is_ready());
    assert_eq!(fill.buffer_breakdown(), (0, 0, 0, 0));
    assert_eq!(fill.buffer_residency(), (0, 0));
    assert_eq!(fill.buffer_residency_usage(), (0, 0, 0));
    assert_eq!(fill.instances_capacity_for_test(), 0);
    fill.clear_last_fill_instances();
    assert!(!fill.is_ready());
}