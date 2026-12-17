//! Unit and headless Lavapipe integration tests for Rune's direct static Vulkan backend
//! (`crates/rune-gpu/src/vulkan/`).
//!
//! Pure allocator, state-machine, descriptor, sync, and barrier tests run unconditionally.
//! Live Vulkan device/draw/compute/readback/concurrency tests execute whenever a Vulkan ICD
//! (such as Mesa Lavapipe) is present on the host, and skip cleanly on ICD-less runners.

#![cfg(all(
    not(feature = "test-gpu-noop"),
    any(target_os = "linux", target_os = "android")
))]

use core::num::NonZeroU64;
use core::time::Duration;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use rune_gpu::vk;
use rune_gpu::vulkan::descriptors::{VulkanBindGroupEntry, VulkanBindResource};
use rune_gpu::vulkan::device::supports_dedicated_allocation;
use rune_gpu::vulkan::pipeline::is_valid_pipeline_cache_blob;
use rune_gpu::vulkan::swapchain::{
    compute_swapchain_extent_for, select_pre_transform, select_present_mode,
};
use rune_gpu::vulkan::types::{
    BindGroupLayoutEntry, BindingType, BufferBindingType, BufferDescriptor, BufferUsages, Color,
    DeviceDescriptor, Extent3d, InstanceFlags, LoadOp, MapMode, Operations, Origin3d, PollType,
    PowerPreference, PresentMode, ShaderStages, StoreOp, TextureDescriptor, TextureDimension,
    TextureFormat, TextureUsages, TextureViewDescriptor,
};
use rune_gpu::vulkan::{
    BufferMapState, COMMAND_SHRINK_FACTOR, COMMAND_SPIKE_MIN, COOLDOWN_RESETS, ColorAttachment,
    ComputePipelineDesc, DEDICATED_THRESHOLD, MAX_DEDICATED_DEVICE_IMAGES,
    MAX_DEDICATED_HOST_BUFFERS, PoolTrimEffect, PoolTrimEvent, PoolTrimState, PresentRects,
    PresentRectsMode, RenderPassDesc, RetainedObject, RetainedResources, TlsfPool,
    VulkanError, VulkanInstance, VulkanPhysicalProperties, VulkanSync, clamp_present_rect,
    compute_non_coherent_range, dedicated_device_image_cap, dedicated_host_buffer_cap,
    with_direct_drivers,
};

fn try_open_device() -> Option<(
    VulkanInstance,
    rune_gpu::vulkan::VulkanAdapter,
    rune_gpu::vulkan::VulkanDevice,
    rune_gpu::vulkan::VulkanQueue,
)> {
    let instance = match VulkanInstance::new(InstanceFlags::empty()) {
        Ok(inst) => inst,
        Err(err) => {
            eprintln!("skipping live Vulkan test (no loader/instance): {err}");
            return None;
        }
    };
    let adapter = match instance.request_adapter(PowerPreference::None, None) {
        Ok(Some(a)) => a,
        Ok(None) => {
            eprintln!("skipping live Vulkan test (no Vulkan adapter available)");
            return None;
        }
        Err(err) => {
            eprintln!("skipping live Vulkan test (adapter probe failed): {err}");
            return None;
        }
    };
    let (device, queue) = adapter
        .open(&DeviceDescriptor::default())
        .expect("opening discovered Vulkan adapter must succeed");
    Some((instance, adapter, device, queue))
}

#[test]
fn tlsf_pool_alloc_align_coalesce_and_empty_reclaim() {
    let mut pool = TlsfPool::new(1024 * 1024);
    assert!(pool.is_empty());
    let a = pool.allocate(512, 256).expect("alloc a");
    let b = pool.allocate(1024, 4096).expect("alloc b aligned 4 KiB");
    let c = pool.allocate(64 * 1024, 65536).expect("alloc c aligned 64 KiB");
    assert_eq!((a.offset % 256, b.offset % 4096, c.offset % 65536), (0, 0, 0));
    assert!(a.offset + a.size <= b.offset && b.offset + b.size <= c.offset);

    pool.free(b);
    pool.free(a);
    pool.free(c);
    assert!(pool.is_empty());
    assert_eq!(pool.used_bytes(), 0);

    let full = pool.allocate(1024 * 1024, 256).expect("full coalesced alloc");
    assert_eq!((full.offset, full.size), (0, 1024 * 1024));
    pool.free(full);
    assert!(pool.is_empty());
}

#[test]
fn non_coherent_alignment_clamping_and_pipeline_cache_header() {
    // Mid-slab unaligned range rounds start down and end up to atom size 64.
    assert_eq!(compute_non_coherent_range(128, 4096, 17, 10, 64), (128, 64));
    assert_eq!(compute_non_coherent_range(128, 4096, 60, 10, 64), (128, 128));
    // Tail near backing_size clamps cleanly to `vk::WHOLE_SIZE` (never exceeding VkDeviceMemory size).
    assert_eq!(compute_non_coherent_range(3968, 4000, 0, 32, 64), (3968, vk::WHOLE_SIZE));
    assert_eq!(compute_non_coherent_range(0, 100, 10, 90, 256), (0, vk::WHOLE_SIZE));

    // Pipeline cache header validation rejects truncated/wrong-vendor/wrong-uuid blobs.
    let props = VulkanPhysicalProperties {
        api_version: vk::API_VERSION_1_2,
        driver_version: 1,
        pipeline_cache_uuid: [7u8; 16],
        vendor_id: 0x10005,
        device_id: 0x0001,
        max_memory_allocation_count: 4096,
        min_uniform_buffer_offset_alignment: 256,
        min_storage_buffer_offset_alignment: 256,
        non_coherent_atom_size: 64,
        timestamp_period: 1.0,
    };
    assert!(!is_valid_pipeline_cache_blob(&[0u8; 16], &props));
    let mut valid = vec![0u8; 32];
    valid[0..4].copy_from_slice(&32u32.to_ne_bytes());
    valid[4..8].copy_from_slice(&1u32.to_ne_bytes());
    valid[8..12].copy_from_slice(&props.vendor_id.to_ne_bytes());
    valid[12..16].copy_from_slice(&props.device_id.to_ne_bytes());
    valid[16..32].copy_from_slice(&props.pipeline_cache_uuid);
    assert!(is_valid_pipeline_cache_blob(&valid, &props));
    valid[16] ^= 0xFF;
    assert!(!is_valid_pipeline_cache_blob(&valid, &props));
}

#[test]
fn dedicated_allocation_caps_and_support_matrix() {
    assert_eq!(dedicated_host_buffer_cap(0), 0);
    assert_eq!(dedicated_host_buffer_cap(64), 8);
    assert_eq!(dedicated_host_buffer_cap(4096), MAX_DEDICATED_HOST_BUFFERS);
    assert_eq!(dedicated_device_image_cap(4096), MAX_DEDICATED_DEVICE_IMAGES);
    assert!(dedicated_host_buffer_cap(4096) + dedicated_device_image_cap(4096) < 4096);

    let with_ext = [vk::KHR_DEDICATED_ALLOCATION_NAME];
    assert!(supports_dedicated_allocation(&with_ext, vk::API_VERSION_1_0, vk::API_VERSION_1_0));
    assert!(supports_dedicated_allocation(&[], vk::API_VERSION_1_1, vk::API_VERSION_1_1));
    assert!(!supports_dedicated_allocation(&[], vk::API_VERSION_1_0, vk::API_VERSION_1_1));
}

#[test]
fn pool_trim_state_machine_32_reset_cooldown_and_recovery() {
    let mut state = PoolTrimState::default();
    assert_eq!(state.step(PoolTrimEvent::Reset { commands: COMMAND_SPIKE_MIN - 1 }), PoolTrimEffect::ResetInPlace);
    assert_eq!(state, PoolTrimState::Calm);

    let peak = COMMAND_SPIKE_MIN * 2;
    assert_eq!(state.step(PoolTrimEvent::Reset { commands: peak }), PoolTrimEffect::ResetInPlace);
    assert_eq!(state, PoolTrimState::Armed { peak });

    let cool = peak / COMMAND_SHRINK_FACTOR;
    for expected in 1..COOLDOWN_RESETS {
        assert_eq!(state.step(PoolTrimEvent::Reset { commands: cool }), PoolTrimEffect::ResetInPlace);
        assert_eq!(state, PoolTrimState::Cooling { peak, cool_resets: expected });
    }
    assert_eq!(state.step(PoolTrimEvent::Reset { commands: cool }), PoolTrimEffect::RecreatePool);
    assert_eq!(state.step(PoolTrimEvent::RecreateFailed), PoolTrimEffect::None);
    assert_eq!(state, PoolTrimState::Armed { peak });
    assert_eq!(state.step(PoolTrimEvent::Recreated), PoolTrimEffect::None);
    assert_eq!(state, PoolTrimState::Calm);
}

#[test]
fn present_rects_clamping_and_whole_present_invariants() {
    let extent = vk::Extent2D { width: 200, height: 100 };
    assert!(clamp_present_rect([10, 10, 10, 20], extent).is_none());
    let clamped = clamp_present_rect([-10, 5, 250, 120], extent).expect("clamped");
    assert_eq!((clamped.offset.x, clamped.offset.y, clamped.extent.width, clamped.extent.height), (0, 5, 200, 95));

    let mut pr = PresentRects::new(true, extent);
    assert_eq!(pr.mode(), PresentRectsMode::AwaitingWholePresent);
    pr.set(&[[10, 10, 30, 30]]);
    assert!(pr.take_for_present().is_empty());
    pr.on_present_result(true);
    pr.set(&[[10, 10, 40, 50]]);
    assert_eq!(pr.take_for_present().len(), 1);
    pr.on_present_result(false);
    pr.set(&[[10, 10, 40, 50]]);
    assert!(pr.take_for_present().is_empty());
    pr.on_present_result(true);
    pr.set(&[[1, 1, 5, 5]]);
    pr.on_acquire();
    assert!(pr.take_for_present().is_empty());
    pr.set(&[[1, 1, 5, 5]]);
    pr.on_discard();
    assert!(pr.take_for_present().is_empty());
}

#[test]
fn buffer_map_state_generation_cancel_and_lease_guards() {
    let mut state = BufferMapState::default();
    let g1 = state.begin_map(MapMode::Read, 0..64, 64, 5).expect("begin");
    assert!(state.is_mapped_or_pending());
    assert!(state.try_complete(g1, 4).unwrap().is_none());
    let g2 = state.unmap().expect("cancel");
    assert_ne!(g1, g2);
    assert!(!state.is_mapped_or_pending());
    assert!(state.try_complete(g1, 100).unwrap().is_none());

    let g3 = state.begin_map(MapMode::Write, 0..64, 64, 1).expect("begin write");
    assert!(state.try_complete(g3, 1).unwrap().is_some());
    state.acquire_write_lease(0..32).expect("write lease");
    assert!(state.acquire_read_lease(0..16).is_err());
    assert!(state.unmap().is_err());
    state.release_write_lease();
    state.acquire_read_lease(0..32).expect("read 1");
    state.acquire_read_lease(32..64).expect("read 2");
    assert!(state.unmap().is_err());
    state.release_read_lease();
    state.release_read_lease();
    state.unmap().expect("unmap ok");
}

#[test]
fn retained_resources_fifo_serial_retirement_and_present_modes() {
    let mut queue = RetainedResources::default();
    let flag1 = Arc::new(AtomicBool::new(false));
    let flag2 = Arc::new(AtomicBool::new(false));
    let f1 = Arc::clone(&flag1);
    let f2 = Arc::clone(&flag2);
    queue.push(2, vec![RetainedObject::Callback(Box::new(move || f1.store(true, Ordering::SeqCst)))]);
    queue.push(5, vec![RetainedObject::Callback(Box::new(move || f2.store(true, Ordering::SeqCst)))]);
    assert!(queue.take_completed(1).is_empty());
    for item in queue.take_completed(3) {
        if let RetainedObject::Callback(cb) = item { cb(); }
    }
    assert!(flag1.load(Ordering::SeqCst) && !flag2.load(Ordering::SeqCst));
    assert_eq!(queue.drain_all().len(), 1);
    assert_eq!(select_present_mode(PresentMode::Mailbox, &[vk::PresentModeKHR::FIFO, vk::PresentModeKHR::MAILBOX]), vk::PresentModeKHR::MAILBOX);
    assert_eq!(select_present_mode(PresentMode::Immediate, &[vk::PresentModeKHR::FIFO]), vk::PresentModeKHR::FIFO);
    with_direct_drivers(vec![PathBuf::from("/nonexistent/icd.so")], || {});
}

#[test]
fn select_pre_transform_prefers_identity_and_preserves_vuid_01279() {
    type T = vk::SurfaceTransformFlagsKHR;

    // Android rotated surface: request IDENTITY so the compositor rotates on present.
    let android_all = T::IDENTITY | T::ROTATE_90 | T::ROTATE_180 | T::ROTATE_270 | T::INHERIT;
    for current in [T::IDENTITY, T::ROTATE_90, T::ROTATE_180, T::ROTATE_270] {
        assert_eq!(select_pre_transform(android_all, current), T::IDENTITY);
    }

    // Surface without IDENTITY support: keep a valid single-bit current transform.
    let rotated_only = T::ROTATE_90 | T::ROTATE_270;
    assert_eq!(select_pre_transform(rotated_only, T::ROTATE_270), T::ROTATE_270);
    assert_eq!(select_pre_transform(rotated_only, T::ROTATE_90), T::ROTATE_90);

    // Malformed multi-bit or empty current without IDENTITY: isolate lowest supported bit.
    let picked_multi = select_pre_transform(rotated_only, T::ROTATE_90 | T::ROTATE_270);
    assert_eq!(picked_multi, T::ROTATE_90);
    assert_eq!(picked_multi.as_raw().count_ones(), 1);
    assert!(rotated_only.contains(picked_multi));

    let picked_empty_cur = select_pre_transform(T::ROTATE_180 | T::HORIZONTAL_MIRROR, T::empty());
    assert_eq!(picked_empty_cur, T::ROTATE_180);
    assert_eq!(picked_empty_cur.as_raw().count_ones(), 1);

    // Unsupported single-bit current without IDENTITY: isolate lowest supported bit.
    let supported_hi = T::ROTATE_180 | T::INHERIT;
    let picked_unsup = select_pre_transform(supported_hi, T::ROTATE_90);
    assert_eq!(picked_unsup, T::ROTATE_180);
    assert_eq!(picked_unsup.as_raw().count_ones(), 1);
    assert!(supported_hi.contains(picked_unsup));

    // Degenerate empty or high-bit-only supported mask: never panic, always single bit.
    let picked_empty = select_pre_transform(T::empty(), T::ROTATE_90);
    assert_eq!(picked_empty, T::IDENTITY);
    assert_eq!(picked_empty.as_raw().count_ones(), 1);
    let high_bit = T::from_raw(0x8000_0000);
    assert_eq!(select_pre_transform(high_bit, T::ROTATE_90), high_bit);
}

#[test]
fn compute_swapchain_extent_for_honors_android_rotation_and_vuid_01274() {
    let ext = |width, height| vk::Extent2D { width, height };
    let portrait_caps = vk::SurfaceCapabilitiesKHR {
        current_extent: ext(1200, 2670),
        min_image_extent: ext(1, 1),
        max_image_extent: ext(4096, 4096),
        ..Default::default()
    };

    // Android in-place portrait -> landscape over stale portrait `current_extent` (Adreno 750).
    assert_eq!(
        compute_swapchain_extent_for(2670, 1200, &portrait_caps, true).unwrap(),
        Some(ext(2670, 1200)),
    );

    // Android in-place landscape -> portrait over stale landscape `current_extent`.
    let landscape_caps = vk::SurfaceCapabilitiesKHR {
        current_extent: ext(2670, 1200),
        ..portrait_caps
    };
    assert_eq!(
        compute_swapchain_extent_for(1200, 2670, &landscape_caps, true).unwrap(),
        Some(ext(1200, 2670)),
    );

    // Desktop (`honor_requested_extent = false`) keeps a fixed non-sentinel `current_extent`.
    assert_eq!(
        compute_swapchain_extent_for(2670, 1200, &portrait_caps, false).unwrap(),
        Some(ext(1200, 2670)),
    );
    let desktop_caps = vk::SurfaceCapabilitiesKHR {
        current_extent: ext(800, 600),
        ..portrait_caps
    };
    assert_eq!(
        compute_swapchain_extent_for(1280, 720, &desktop_caps, false).unwrap(),
        Some(ext(800, 600)),
    );

    // `VUID-VkSwapchainCreateInfoKHR-imageExtent-01274` clamping below min and above max.
    let bounded_caps = vk::SurfaceCapabilitiesKHR {
        current_extent: ext(1200, 2670),
        min_image_extent: ext(64, 32),
        max_image_extent: ext(1920, 1080),
        ..Default::default()
    };
    assert_eq!(
        compute_swapchain_extent_for(16, 4000, &bounded_caps, true).unwrap(),
        Some(ext(64, 1080)),
    );
    let portrait_capped = vk::SurfaceCapabilitiesKHR {
        max_image_extent: ext(1200, 2670),
        ..portrait_caps
    };
    assert_eq!(
        compute_swapchain_extent_for(2670, 1200, &portrait_capped, true).unwrap(),
        Some(ext(1200, 1200)),
    );
    let sentinel_caps = vk::SurfaceCapabilitiesKHR {
        current_extent: ext(u32::MAX, u32::MAX),
        ..bounded_caps
    };
    assert_eq!(
        compute_swapchain_extent_for(16, 4000, &sentinel_caps, false).unwrap(),
        Some(ext(64, 1080)),
    );

    // Inverted `min_image_extent > max_image_extent` and zero `min_image_extent` never panic.
    let inverted_caps = vk::SurfaceCapabilitiesKHR {
        current_extent: ext(1200, 2670),
        min_image_extent: ext(2048, 0),
        max_image_extent: ext(1024, 512),
        ..Default::default()
    };
    assert_eq!(
        compute_swapchain_extent_for(500, 1, &inverted_caps, true).unwrap(),
        Some(ext(1024, 1)),
    );

    // Zero `current_extent` or `max_image_extent` reports an occluded surface (`Ok(None)`).
    for honor in [false, true] {
        for occluded in [
            vk::SurfaceCapabilitiesKHR { current_extent: ext(0, 0), ..portrait_caps },
            vk::SurfaceCapabilitiesKHR { current_extent: ext(0, 2670), ..portrait_caps },
            vk::SurfaceCapabilitiesKHR { current_extent: ext(1200, 0), ..portrait_caps },
            vk::SurfaceCapabilitiesKHR { max_image_extent: ext(0, 2670), ..portrait_caps },
            vk::SurfaceCapabilitiesKHR { max_image_extent: ext(1200, 0), ..portrait_caps },
        ] {
            assert_eq!(compute_swapchain_extent_for(2670, 1200, &occluded, honor).unwrap(), None);
        }

        // Zero requested dimensions are rejected with `InvalidArgument`.
        assert!(matches!(
            compute_swapchain_extent_for(0, 1200, &portrait_caps, honor),
            Err(VulkanError::InvalidArgument(_)),
        ));
        assert!(matches!(
            compute_swapchain_extent_for(2670, 0, &portrait_caps, honor),
            Err(VulkanError::InvalidArgument(_)),
        ));
        assert!(matches!(
            compute_swapchain_extent_for(0, 0, &portrait_caps, honor),
            Err(VulkanError::InvalidArgument(_)),
        ));
    }
}

#[test]
fn live_vulkan_allocator_tiers_upload_ring_and_readback() {
    let Some((_inst, adapter, device, queue)) = try_open_device() else { return };
    assert!(!device.is_lost() && device.error_gen() == 0);
    assert_eq!(device.physical_properties().pipeline_cache_uuid, adapter.physical_properties().pipeline_cache_uuid);

    // Tier 1 (< 256 KiB) frees empty slab immediately.
    {
        let small = device.create_buffer(&BufferDescriptor {
            label: Some("small"), size: 4096,
            usage: BufferUsages::STORAGE | BufferUsages::COPY_DST | BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        }).expect("small");
        assert!(!small.is_dedicated_allocation());
        assert!(device.allocator_stats().live_slabs >= 1);
    }
    assert_eq!(device.allocator_stats().live_slabs, 0);

    // Tier 2 (>= 256 KiB) dedicated allocations free immediately on drop.
    {
        let big_host = device.create_buffer(&BufferDescriptor {
            label: Some("big_host"), size: DEDICATED_THRESHOLD,
            usage: BufferUsages::MAP_READ | BufferUsages::COPY_DST, mapped_at_creation: false,
        }).expect("big_host");
        let big_tex = device.create_texture(&TextureDescriptor {
            label: Some("big_tex"),
            size: Extent3d { width: 512, height: 256, depth_or_array_layers: 1 },
            mip_level_count: 1, sample_count: 1, dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
            view_formats: &[],
        }).expect("big_tex");
        assert!(big_host.is_dedicated_allocation() && big_tex.is_dedicated_allocation());
        assert_eq!((device.allocator_stats().dedicated_host_buffers, device.allocator_stats().dedicated_device_images), (1, 1));
    }
    assert_eq!((device.allocator_stats().dedicated_host_buffers, device.allocator_stats().dedicated_device_images), (0, 0));

    // UploadRing + copy_buffer_to_buffer + sound MappedLease round-trip (64 KiB).
    let payload: Vec<u8> = (0u32..16384).flat_map(|i| i.to_le_bytes()).collect();
    let gpu_buf = device.create_buffer(&BufferDescriptor {
        label: Some("gpu_buf"), size: payload.len() as u64,
        usage: BufferUsages::COPY_DST | BufferUsages::COPY_SRC, mapped_at_creation: false,
    }).expect("gpu_buf");
    let readback = device.create_buffer(&BufferDescriptor {
        label: Some("readback"), size: payload.len() as u64,
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ, mapped_at_creation: false,
    }).expect("readback");

    let _ = queue.write_buffer(&gpu_buf, 0, &payload).expect("write_buffer");
    let mut enc = device.create_command_encoder().expect("enc");
    enc.copy_buffer_to_buffer(&gpu_buf, 0, &readback, 0, payload.len() as u64).expect("copy");
    let cb = enc.finish().expect("finish");
    let done = Arc::new(AtomicBool::new(false));
    let done_c = Arc::clone(&done);
    let s2 = queue.submit(vec![cb]).expect("submit");
    queue.on_submitted_work_done(move || done_c.store(true, Ordering::SeqCst));

    readback.map_sync(MapMode::Read, 0..payload.len() as u64, Some(Duration::from_secs(5))).expect("map_sync");
    {
        let lease = readback.get_mapped_range(0..payload.len() as u64).expect("lease");
        assert_eq!(&*lease, payload.as_slice());
        assert!(readback.unmap().is_err());
    }
    readback.unmap().expect("unmap");
    device.poll(PollType::Wait { submission_index: Some(s2), timeout: Some(Duration::from_secs(5)) }).expect("poll");
    assert!(done.load(Ordering::SeqCst));

    // Verify zero Arc cycle: dropping queue + buffers leaves `device.strong_ref_count() == 1`.
    drop(gpu_buf);
    drop(readback);
    drop(queue);
    device.poll(PollType::Poll).expect("reap");
    assert_eq!(device.strong_ref_count(), 1, "VulkanDeviceShared must have zero Arc cycles");
}

#[test]
fn live_vulkan_dependent_compute_barriers_mapped_rejection_and_cross_device() {
    let Some((_inst, adapter, device, queue)) = try_open_device() else { return };

    // Real SPIR-V 1.0 compute shader: `layout(set=0, binding=0) buffer B { uint x; }; void main() { x += 7u; }`
    let add7_spv: &[u32] = &[
        0x0723_0203, 0x0001_0000, 0x0000_0000, 20, 0,
        0x0002_0011, 1, // OpCapability Shader
        0x0003_000E, 0, 1, // OpMemoryModel Logical GLSL450
        0x0005_000F, 5, 4, 0x6E69_616D, 0, // OpEntryPoint GLCompute %4 "main"
        0x0006_0010, 4, 17, 1, 1, 1, // OpExecutionMode %4 LocalSize 1 1 1
        0x0005_0048, 7, 0, 35, 0, // OpMemberDecorate %7 0 Offset 0
        0x0003_0047, 7, 3, // OpDecorate %7 BufferBlock
        0x0004_0047, 9, 34, 0, // OpDecorate %9 DescriptorSet 0
        0x0004_0047, 9, 33, 0, // OpDecorate %9 Binding 0
        0x0002_0013, 2, // %2 = OpTypeVoid
        0x0003_0021, 3, 2, // %3 = OpTypeFunction %2
        0x0004_0015, 6, 32, 0, // %6 = OpTypeInt 32 0 (uint)
        0x0003_001E, 7, 6, // %7 = OpTypeStruct %6
        0x0004_0020, 8, 2, 7, // %8 = OpTypePointer Uniform %7
        0x0004_003B, 8, 9, 2, // %9 = OpVariable %8 Uniform
        0x0004_0015, 10, 32, 1, // %10 = OpTypeInt 32 1 (int)
        0x0004_002B, 10, 11, 0, // %11 = OpConstant %10 0
        0x0004_0020, 12, 2, 6, // %12 = OpTypePointer Uniform %6
        0x0004_002B, 6, 13, 7, // %13 = OpConstant %6 7
        0x0005_0036, 2, 4, 0, 3, // %4 = OpFunction %2 None %3
        0x0002_00F8, 5, // %5 = OpLabel
        0x0005_0041, 12, 14, 9, 11, // %14 = OpAccessChain %12 %9 %11
        0x0004_003D, 6, 15, 14, // %15 = OpLoad %6 %14
        0x0005_0080, 6, 16, 15, 13, // %16 = OpIAdd %6 %15 %13
        0x0003_003E, 14, 16, // OpStore %14 %16
        0x0001_00FD, // OpReturn
        0x0001_0038, // OpFunctionEnd
    ];

    let bgl = device.create_bind_group_layout(&[BindGroupLayoutEntry {
        binding: 0,
        visibility: ShaderStages::COMPUTE,
        ty: BindingType::Buffer {
            ty: BufferBindingType::Storage { read_only: false },
            has_dynamic_offset: false,
            min_binding_size: NonZeroU64::new(4),
        },
        count: None,
    }]).expect("bgl");
    let pl = device.create_pipeline_layout(&[&bgl], &[]).expect("pl");
    let cache = device.create_pipeline_cache(None).expect("cache");
    let cp = device.create_compute_pipeline_from_spv(
        &ComputePipelineDesc { layout: &pl, entry_point: "main", cache: Some(&cache) },
        add7_spv,
    ).expect("compute pipeline");

    let storage = device.create_buffer(&BufferDescriptor {
        label: Some("storage"), size: 16,
        usage: BufferUsages::STORAGE | BufferUsages::COPY_DST | BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    }).expect("storage");
    let readback = device.create_buffer(&BufferDescriptor {
        label: Some("rb"), size: 16,
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ, mapped_at_creation: false,
    }).expect("rb");
    let bg = device.create_bind_group(&bgl, &[VulkanBindGroupEntry {
        binding: 0,
        resource: VulkanBindResource::Buffer { buffer: &storage, offset: 0, size: Some(16) },
    }]).expect("bg");

    // Seed storage = 100, then run TWO dependent dispatches (+7, +7) in one encoder!
    queue.write_buffer(&storage, 0, &100u32.to_le_bytes()).expect("seed");
    let mut enc = device.create_command_encoder().expect("enc");
    {
        let mut pass = enc.begin_compute_pass();
        pass.set_pipeline(&cp).expect("set_pipeline");
        pass.set_bind_group(0, &bg, &[]).expect("set_bg");
        pass.dispatch_workgroups(1, 1, 1);
        pass.dispatch_workgroups(1, 1, 1);
    }
    enc.copy_buffer_to_buffer(&storage, 0, &readback, 0, 4).expect("copy");
    queue.submit(vec![enc.finish().expect("finish")]).expect("submit");
    readback.map_sync(MapMode::Read, 0..4, Some(Duration::from_secs(5))).expect("map_sync");
    {
        let bytes = readback.get_mapped_range(0..4).expect("lease");
        assert_eq!(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]), 114);
    }

    // P0-2: submitting a command buffer referencing a currently mapped buffer MUST fail with BufferMapped!
    let mut mapped_enc = device.create_command_encoder().expect("mapped_enc");
    mapped_enc.copy_buffer_to_buffer(&storage, 0, &readback, 0, 4).expect("record copy");
    let err = queue.submit(vec![mapped_enc.finish().expect("finish")]).expect_err("must reject mapped buffer");
    assert!(matches!(err, VulkanError::BufferMapped));
    readback.unmap().expect("unmap");

    // P0-2: also reject mapped buffer referenced indirectly through a VulkanBindGroup!
    let mapped_storage = device.create_buffer(&BufferDescriptor {
        label: Some("mapped_storage"), size: 16,
        usage: BufferUsages::STORAGE | BufferUsages::MAP_WRITE, mapped_at_creation: true,
    }).expect("mapped_storage");
    let mapped_bg = device.create_bind_group(&bgl, &[VulkanBindGroupEntry {
        binding: 0,
        resource: VulkanBindResource::Buffer { buffer: &mapped_storage, offset: 0, size: Some(16) },
    }]).expect("mapped_bg");
    let mut bg_enc = device.create_command_encoder().expect("bg_enc");
    {
        let mut pass = bg_enc.begin_compute_pass();
        pass.set_pipeline(&cp).expect("set_pipeline");
        pass.set_bind_group(0, &mapped_bg, &[]).expect("set_bg");
        pass.dispatch_workgroups(1, 1, 1);
    }
    let bg_err = queue.submit(vec![bg_enc.finish().expect("finish")]).expect_err("must reject mapped bind-group buffer");
    assert!(matches!(bg_err, VulkanError::BufferMapped));

    // P0-5 & P1-8: cross-device rejection + pipeline cache self-merge rejection!
    let (device2, queue2) = adapter.open(&DeviceDescriptor::default()).expect("device2");
    assert_ne!(device.key(), device2.key());
    let buf2 = device2.create_buffer(&BufferDescriptor {
        label: Some("b2"), size: 16, usage: BufferUsages::COPY_DST, mapped_at_creation: false,
    }).expect("b2");
    let mut enc1 = device.create_command_encoder().expect("enc1");
    assert!(enc1.copy_buffer_to_buffer(&storage, 0, &buf2, 0, 4).is_err());
    assert!(queue2.submit(vec![enc1.finish().expect("fin")]).is_err());
    assert!(cache.merge(&[&cache]).is_err(), "self-merge must be rejected");
    let cache2 = device2.create_pipeline_cache(None).expect("cache2");
    assert!(cache.merge(&[&cache2]).is_err(), "cross-device merge must be rejected");
}

#[test]
fn live_vulkan_render_pass_concurrent_submits_abandoned_encoder_and_fence_fallback() {
    let Some((inst, _adapter, device, queue)) = try_open_device() else { return };

    // P1-1: abandoned encoder must NOT mutate global texture layout state.
    let tex = device.create_texture(&TextureDescriptor {
        label: Some("rt"),
        size: Extent3d { width: 32, height: 32, depth_or_array_layers: 1 },
        mip_level_count: 1, sample_count: 1, dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
        view_formats: &[],
    }).expect("rt");
    assert_eq!(tex.committed_layout(0, 0), vk::ImageLayout::TRANSFER_DST_OPTIMAL);
    {
        let mut abandoned = device.create_command_encoder().expect("abandoned");
        abandoned.transition_texture(&tex, vk::ImageLayout::TRANSFER_SRC_OPTIMAL).expect("trans");
        drop(abandoned);
    }
    assert_eq!(tex.committed_layout(0, 0), vk::ImageLayout::TRANSFER_DST_OPTIMAL);

    // P2-2: mismatched render-pass attachment extents must be rejected.
    let small_tex = device.create_texture(&TextureDescriptor {
        label: Some("small_rt"),
        size: Extent3d { width: 16, height: 16, depth_or_array_layers: 1 },
        mip_level_count: 1, sample_count: 1, dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::RENDER_ATTACHMENT, view_formats: &[],
    }).expect("small_rt");
    let view = tex.create_view(&TextureViewDescriptor::default()).expect("view");
    let small_view = small_tex.create_view(&TextureViewDescriptor::default()).expect("small_view");
    {
        let mut bad_rp = device.create_command_encoder().expect("bad_rp");
        let res = bad_rp.begin_render_pass(&RenderPassDesc {
            color_attachments: &[
                Some(ColorAttachment { view: &view, resolve_target: None, ops: Operations { load: LoadOp::Clear(Color::RED), store: StoreOp::Store } }),
                Some(ColorAttachment { view: &small_view, resolve_target: None, ops: Operations { load: LoadOp::Clear(Color::RED), store: StoreOp::Store } }),
            ],
            depth_stencil_attachment: None,
        });
        assert!(res.is_err(), "mismatched attachment extents must error");
    }

    // Render pass clear (32x32 red) + readback verification.
    let readback = device.create_buffer(&BufferDescriptor {
        label: Some("rt_rb"), size: 32 * 32 * 4,
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ, mapped_at_creation: false,
    }).expect("rt_rb");
    let mut enc = device.create_command_encoder().expect("enc");
    {
        let _rp = enc.begin_render_pass(&RenderPassDesc {
            color_attachments: &[Some(ColorAttachment {
                view: &view, resolve_target: None,
                ops: Operations { load: LoadOp::Clear(Color::RED), store: StoreOp::Store },
            })],
            depth_stencil_attachment: None,
        }).expect("begin_render_pass");
    }
    enc.copy_texture_to_buffer(&tex, 0, Origin3d::ZERO, &readback, 0, 32 * 4, 32, Extent3d { width: 32, height: 32, depth_or_array_layers: 1 }).expect("copy_tex");
    queue.submit(vec![enc.finish().expect("finish")]).expect("submit");
    readback.map_sync(MapMode::Read, 0..(32 * 32 * 4), Some(Duration::from_secs(5))).expect("map");
    {
        let px = readback.get_mapped_range(0..(32 * 32 * 4)).expect("lease");
        assert!(px.chunks_exact(4).all(|c| c == [255, 0, 0, 255]));
    }
    readback.unmap().expect("unmap");

    // Concurrent multi-threaded submissions on the same device & queue.
    let mut handles = Vec::new();
    for t in 0..4u32 {
        let d = device.clone();
        let q = queue.clone();
        handles.push(std::thread::spawn(move || {
            let b = d.create_buffer(&BufferDescriptor {
                label: Some("mt"), size: 256,
                usage: BufferUsages::COPY_DST | BufferUsages::COPY_SRC, mapped_at_creation: false,
            }).expect("buf");
            let data = [t as u8; 256];
            let s = q.write_buffer(&b, 0, &data).expect("write");
            d.poll(PollType::Wait { submission_index: Some(s), timeout: Some(Duration::from_secs(5)) }).expect("wait");
        }));
    }
    for h in handles { h.join().expect("thread ok"); }

    // P0-8: FenceRing fallback initializes cleanly without timeline semaphores.
    let fence_sync = VulkanSync::new_fence_ring();
    assert!(!fence_sync.uses_timeline_semaphore());

    // Shader header validation + typed CreateSurfaceError + raw swizzle drop callback.
    assert!(device.create_shader_spv(&[]).is_err());
    assert!(device.create_shader_spv(&[0x0723_0203, 0x0001_0000]).is_err());
    assert!(device.create_shader_spv(&[0xDEAD_BEEF, 0, 0, 1, 0]).is_err());
    assert!(device.create_shader_spv_bytes(&[1, 2, 3]).is_err());

    let bad_win = raw_window_handle::RawWindowHandle::Web(raw_window_handle::WebWindowHandle::new(1));
    // SAFETY: `Web` handle is rejected by pattern match before dereferencing any pointer.
    #[allow(unsafe_code)]
    let surf_err = unsafe { inst.create_surface(None, bad_win) };
    assert!(surf_err.is_err());

    let cb_ran = Arc::new(AtomicBool::new(false));
    let cb_c = Arc::clone(&cb_ran);
    let swizzle = vk::ComponentMapping {
        r: vk::ComponentSwizzle::IDENTITY, g: vk::ComponentSwizzle::IDENTITY,
        b: vk::ComponentSwizzle::IDENTITY, a: vk::ComponentSwizzle::ONE,
    };
    {
        // SAFETY: `tex.raw()` stays alive for this block and callback does not destroy `tex`.
        #[allow(unsafe_code)]
        let wrapped = unsafe {
            device.texture_from_raw_with_components(
                tex.raw(),
                &TextureDescriptor {
                    label: Some("ext"), size: tex.extent(), mip_level_count: 1, sample_count: 1,
                    dimension: TextureDimension::D2, format: TextureFormat::Rgba8Unorm,
                    usage: TextureUsages::TEXTURE_BINDING, view_formats: &[],
                },
                Some(Box::new(move || cb_c.store(true, Ordering::SeqCst))),
                swizzle,
            )
        };
        assert_eq!(wrapped.view_components().a, vk::ComponentSwizzle::ONE);
        let _v = wrapped.create_view(&TextureViewDescriptor::default()).expect("view");
    }
    assert!(cb_ran.load(Ordering::SeqCst));
}

#[test]
fn live_vulkan_reordered_submit_assumed_undefined_fixup_no_vuid_01198() {
    let Some((_inst, _adapter, device, queue)) = try_open_device() else { return };
    let extent = Extent3d { width: 16, height: 16, depth_or_array_layers: 1 };
    let desc: TextureDescriptor<_, &[TextureFormat]> = TextureDescriptor {
        label: Some("reordered_undef"),
        size: extent,
        mip_level_count: 1, sample_count: 1, dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_DST | TextureUsages::COPY_SRC,
        view_formats: &[],
    };
    let backing = device.create_texture(&desc).expect("backing");
    queue.submit(vec![]).expect("flush init");
    device.poll(PollType::Wait { submission_index: None, timeout: Some(Duration::from_secs(5)) }).expect("poll init");
    // SAFETY: `backing` stays alive for this test and is idle after the poll above.
    #[allow(unsafe_code)]
    let tex = unsafe {
        device.texture_from_raw_with_layout(
            backing.raw(), &desc, None, vk::ComponentMapping::default(), vk::ImageLayout::UNDEFINED,
        )
    };
    let view = tex.create_view(&TextureViewDescriptor::default()).expect("view");
    let readback = device.create_buffer(&BufferDescriptor {
        label: Some("reordered_rb"), size: 16 * 16 * 4,
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ, mapped_at_creation: false,
    }).expect("readback");

    // Record `cb_later` first while `tex` is globally `UNDEFINED` (assumed_initial = UNDEFINED).
    assert_eq!(tex.committed_layout(0, 0), vk::ImageLayout::UNDEFINED);
    let mut enc_later = device.create_command_encoder().expect("enc_later");
    {
        let _rp = enc_later.begin_render_pass(&RenderPassDesc {
            color_attachments: &[Some(ColorAttachment {
                view: &view, resolve_target: None,
                ops: Operations { load: LoadOp::Clear(Color::GREEN), store: StoreOp::Store },
            })],
            depth_stencil_attachment: None,
        }).expect("rp_later");
    }
    enc_later
        .copy_texture_to_buffer(&tex, 0, Origin3d::ZERO, &readback, 0, 16 * 4, 16, extent)
        .expect("copy_later");
    let cb_later = enc_later.finish().expect("finish_later");

    // Submit `cb_earlier` first so `tex` moves to `COLOR_ATTACHMENT_OPTIMAL` with write access.
    let mut enc_earlier = device.create_command_encoder().expect("enc_earlier");
    {
        let _rp = enc_earlier.begin_render_pass(&RenderPassDesc {
            color_attachments: &[Some(ColorAttachment {
                view: &view, resolve_target: None,
                ops: Operations { load: LoadOp::Clear(Color::RED), store: StoreOp::Store },
            })],
            depth_stencil_attachment: None,
        }).expect("rp_earlier");
    }
    queue.submit(vec![enc_earlier.finish().expect("finish_earlier")]).expect("submit_earlier");
    assert_eq!(tex.committed_layout(0, 0), vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL);

    // Submitting `cb_later` must synchronize via `VkMemoryBarrier` (never `newLayout = UNDEFINED`).
    queue.submit(vec![cb_later]).expect("submit_later");
    assert_eq!(tex.committed_layout(0, 0), vk::ImageLayout::TRANSFER_SRC_OPTIMAL);

    readback.map_sync(MapMode::Read, 0..(16 * 16 * 4), Some(Duration::from_secs(5))).expect("map");
    {
        let px = readback.get_mapped_range(0..(16 * 16 * 4)).expect("lease");
        assert!(px.chunks_exact(4).all(|c| c == [0, 255, 0, 255]));
    }
    readback.unmap().expect("unmap");
}

#[test]
fn live_vulkan_interleaved_multi_cb_batch_layout_fixups() {
    let Some((_inst, _adapter, device, queue)) = try_open_device() else { return };
    let extent = Extent3d { width: 16, height: 16, depth_or_array_layers: 1 };
    let tex = device.create_texture(&TextureDescriptor {
        label: Some("interleaved_batch"),
        size: extent,
        mip_level_count: 1, sample_count: 1, dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_DST | TextureUsages::COPY_SRC,
        view_formats: &[],
    }).expect("tex");
    let view = tex.create_view(&TextureViewDescriptor::default()).expect("view");
    let readback = device.create_buffer(&BufferDescriptor {
        label: Some("interleaved_rb"), size: 16 * 16 * 4,
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ, mapped_at_creation: false,
    }).expect("readback");

    // Seed `tex` into `TRANSFER_DST_OPTIMAL` (blue) so both CBs snapshot `TRANSFER_DST_OPTIMAL`.
    let blue: Vec<u8> = [0u8, 0, 255, 255].repeat(16 * 16);
    queue.write_texture(&tex, 0, Origin3d::ZERO, &blue, 16 * 4, 16, extent).expect("seed_blue");
    assert_eq!(tex.committed_layout(0, 0), vk::ImageLayout::TRANSFER_DST_OPTIMAL);

    // `cb0` renders red (`TRANSFER_DST_OPTIMAL -> COLOR_ATTACHMENT_OPTIMAL`).
    let mut enc0 = device.create_command_encoder().expect("enc0");
    {
        let _rp = enc0.begin_render_pass(&RenderPassDesc {
            color_attachments: &[Some(ColorAttachment {
                view: &view, resolve_target: None,
                ops: Operations { load: LoadOp::Clear(Color::RED), store: StoreOp::Store },
            })],
            depth_stencil_attachment: None,
        }).expect("rp0");
    }
    let cb0 = enc0.finish().expect("finish0");

    // `cb1` is recorded before `cb0` submits, so it assumes `TRANSFER_DST_OPTIMAL` and copies out.
    let mut enc1 = device.create_command_encoder().expect("enc1");
    enc1.copy_texture_to_buffer(&tex, 0, Origin3d::ZERO, &readback, 0, 16 * 4, 16, extent)
        .expect("copy1");
    let cb1 = enc1.finish().expect("finish1");

    // Interleaved batch fixup must transition `cb0`'s `COLOR_ATTACHMENT_OPTIMAL` output for `cb1`.
    queue.submit(vec![cb0, cb1]).expect("submit_batch");
    assert_eq!(tex.committed_layout(0, 0), vk::ImageLayout::TRANSFER_SRC_OPTIMAL);

    readback.map_sync(MapMode::Read, 0..(16 * 16 * 4), Some(Duration::from_secs(5))).expect("map");
    {
        let px = readback.get_mapped_range(0..(16 * 16 * 4)).expect("lease");
        assert!(px.chunks_exact(4).all(|c| c == [255, 0, 0, 255]));
    }
    readback.unmap().expect("unmap");
}

#[test]
fn live_vulkan_staging_batch_coalesced_uploads_and_hazard_controls() {
    let instance =
        rune_gpu::Instance::new(rune_gpu::InstanceDescriptor::new_without_display_handle());
    let Ok(adapter) = rune_core::task::block_on(
        instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()),
    ) else {
        return;
    };
    let Ok((device, queue)) =
        rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default()))
    else {
        return;
    };
    let mk = |size, usage| {
        device.create_buffer(&BufferDescriptor {
            label: None,
            size,
            usage,
            mapped_at_creation: false,
        })
    };
    let arm_readback = |enc: &mut rune_gpu::CommandEncoder, rb: &rune_gpu::Buffer| {
        let done = Arc::new(AtomicBool::new(false));
        let done2 = Arc::clone(&done);
        enc.map_buffer_on_submit(rb, MapMode::Read, .., move |res| {
            assert!(res.is_ok(), "readback map failed");
            done2.store(true, Ordering::Release);
        });
        done
    };
    let finish_readback =
        |rb: &rune_gpu::Buffer, idx: rune_gpu::SubmissionIndex, done: &AtomicBool| {
            device
                .poll(PollType::Wait {
                    submission_index: Some(idx),
                    timeout: Some(Duration::from_secs(5)),
                })
                .expect("poll wait");
            device.poll(PollType::Poll).expect("poll callbacks");
            assert!(done.load(Ordering::Acquire), "map callback must fire");
            let bytes = rb.slice(..).get_mapped_range().expect("mapped view").to_vec();
            rb.unmap();
            bytes
        };

    assert!(rune_gpu::direct::try_direct().is_none(), "expected staged Vulkan path");
    let staging = rune_staging::Staging::new(&device, &queue);
    let uniform = BufferUsages::COPY_DST | BufferUsages::COPY_SRC | BufferUsages::UNIFORM;
    let rw = BufferUsages::COPY_DST | BufferUsages::COPY_SRC;

    // Three independent 64-byte staged writes to distinct COPY_DST | UNIFORM buffers.
    let (u0, u1, u2) = (mk(64, uniform), mk(64, uniform), mk(64, uniform));
    let (p0, p1, p2) = ([0x11u8; 64], [0x22u8; 64], [0x33u8; 64]);
    let mut batch = staging.write_batch();
    batch.write_buffer(&u0, 0, &p0);
    batch.write_buffer(&u1, 0, &p1);
    batch.write_buffer(&u2, 0, &p2);
    drop(batch);

    let rb = mk(192, BufferUsages::COPY_DST | BufferUsages::MAP_READ);
    let mut enc = device.create_command_encoder(&rune_gpu::CommandEncoderDescriptor {
        label: Some("staged_coalesced"),
    });
    staging.flush(&mut enc);
    enc.copy_buffer_to_buffer(&u0, 0, &rb, 0, Some(64));
    enc.copy_buffer_to_buffer(&u1, 0, &rb, 64, Some(64));
    enc.copy_buffer_to_buffer(&u2, 0, &rb, 128, Some(64));
    let done = arm_readback(&mut enc, &rb);
    let out = finish_readback(&rb, queue.submit([enc.finish()]), &done);
    assert_eq!(&out[0..64], &p0);
    assert_eq!(&out[64..128], &p1);
    assert_eq!(&out[128..192], &p2);

    // Overlapping-write (WAW) and dependent-copy (RAW) ordering controls.
    let ov = mk(64, uniform);
    let (a, b, c) = (mk(64, rw), mk(64, rw), mk(64, rw));
    let (wa, wb, wd) = (mk(64, rw), mk(64, rw), mk(64, rw));
    let mut seed = staging.write_batch();
    seed.write_buffer(&ov, 0, &[0xAAu8; 64]);
    seed.write_buffer(&ov, 16, &[0x55u8; 32]);
    seed.write_buffer(&a, 0, &[0x12u8; 64]);
    seed.write_buffer(&b, 0, &[0x34u8; 64]);
    seed.write_buffer(&c, 0, &[0x56u8; 64]);
    seed.write_buffer(&wa, 0, &[0x9Au8; 64]);
    seed.write_buffer(&wb, 0, &[0xBCu8; 64]);
    seed.write_buffer(&wd, 0, &[0xDEu8; 64]);
    drop(seed);

    let mut enc2 = device.create_command_encoder(&rune_gpu::CommandEncoderDescriptor {
        label: Some("waw_raw_controls"),
    });
    staging.flush(&mut enc2);
    enc2.copy_buffer_to_buffer(&a, 0, &b, 0, Some(64));
    enc2.copy_buffer_to_buffer(&b, 0, &c, 0, Some(64));
    enc2.copy_buffer_to_buffer(&ov, 0, &rb, 0, Some(64));
    enc2.copy_buffer_to_buffer(&b, 0, &rb, 64, Some(64));
    enc2.copy_buffer_to_buffer(&c, 0, &rb, 128, Some(64));
    let done2 = arm_readback(&mut enc2, &rb);
    let out2 = finish_readback(&rb, queue.submit([enc2.finish()]), &done2);
    assert_eq!(&out2[0..16], &[0xAAu8; 16]);
    assert_eq!(&out2[16..48], &[0x55u8; 32]);
    assert_eq!(&out2[48..64], &[0xAAu8; 16]);
    assert_eq!(&out2[64..128], &[0x12u8; 64]);
    assert_eq!(&out2[128..192], &[0x12u8; 64]);

    // Isolated WAR control on a fresh encoder (no intervening RAW/WAW flush before wd -> wa);
    // the exact 2-barrier count is asserted via pub(crate) transfer_write_barriers in copy_check.
    let mut enc3 = device.create_command_encoder(&rune_gpu::CommandEncoderDescriptor {
        label: Some("war_control"),
    });
    enc3.copy_buffer_to_buffer(&wa, 0, &wb, 0, Some(64));
    enc3.copy_buffer_to_buffer(&wd, 0, &wa, 0, Some(64));
    enc3.copy_buffer_to_buffer(&wa, 0, &rb, 0, Some(64));
    enc3.copy_buffer_to_buffer(&wb, 0, &rb, 64, Some(64));
    let done3 = arm_readback(&mut enc3, &rb);
    let out3 = finish_readback(&rb, queue.submit([enc3.finish()]), &done3);
    assert_eq!(&out3[0..64], &[0xDEu8; 64]);
    assert_eq!(&out3[64..128], &[0x9Au8; 64]);
}