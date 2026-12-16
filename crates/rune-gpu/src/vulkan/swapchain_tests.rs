use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use core::time::Duration;
use std::sync::{Arc, Mutex};

use crate::types::{
    BufferDescriptor, BufferUsages, CommandEncoderDescriptor, DeviceDescriptor, ErrorFilter,
    Extent3d, InstanceDescriptor, Origin3d, PollType, RequestAdapterOptions, TexelCopyBufferInfo,
    TexelCopyBufferLayout, TexelCopyTextureInfo, TextureAspect, TextureDimension, TextureFormat,
    TextureUsages,
};

use super::super::device::VulkanDeviceShared;
use super::super::exports;
use super::super::surface::VulkanSurfaceHandle;
use super::super::sync::SubmitSignal;
use super::super::vk_ffi as vk;
use super::super::{VulkanError, lock_unpoison};
use super::{BinarySemSlot, SwapchainGeneration, VulkanSurfaceTexture, compute_swapchain_extent};

fn try_open_device() -> Option<(exports::Device, exports::Queue)> {
    let instance = exports::Instance::new(InstanceDescriptor::new_without_display_handle());
    let adapter = rune_core::task::block_on(
        instance.request_adapter(&RequestAdapterOptions::default()),
    )
    .ok()?;
    rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default())).ok()
}

fn submit_binary_semaphore_op(
    shared: &VulkanDeviceShared,
    wait_sem: Option<vk::Semaphore>,
    signal_sem: Option<vk::Semaphore>,
) -> u64 {
    let _sub = lock_unpoison(&shared.submit_lock);
    let (serial, signal) = shared.sync.prepare_submit(&shared.raw).expect("prepare submit");
    let mut wait_sems = Vec::new();
    let mut wait_stages = Vec::new();
    let mut wait_vals = Vec::new();
    if let Some(sem) = wait_sem {
        wait_sems.push(sem);
        wait_stages.push(vk::PipelineStageFlags::TOP_OF_PIPE);
        wait_vals.push(0u64);
    }
    let mut sig_sems = Vec::new();
    let mut sig_vals = Vec::new();
    if let Some(sem) = signal_sem {
        sig_sems.push(sem);
        sig_vals.push(0u64);
    }
    let fence = match &signal {
        SubmitSignal::Timeline { semaphore, value } => {
            sig_sems.push(*semaphore);
            sig_vals.push(*value);
            vk::Fence::null()
        }
        SubmitSignal::Fence { slot, .. } => slot.raw,
    };
    let mut tl = vk::TimelineSemaphoreSubmitInfo {
        wait_semaphore_value_count: wait_vals.len() as u32,
        p_wait_semaphore_values: wait_vals.as_ptr(),
        signal_semaphore_value_count: sig_vals.len() as u32,
        p_signal_semaphore_values: sig_vals.as_ptr(),
        ..Default::default()
    };
    let mut info = vk::SubmitInfo {
        wait_semaphore_count: wait_sems.len() as u32,
        p_wait_semaphores: wait_sems.as_ptr(),
        p_wait_dst_stage_mask: wait_stages.as_ptr(),
        signal_semaphore_count: sig_sems.len() as u32,
        p_signal_semaphores: sig_sems.as_ptr(),
        ..Default::default()
    };
    if matches!(signal, SubmitSignal::Timeline { .. }) {
        // SAFETY: `info`, `tl`, and wait/signal slices remain live across `vkQueueSubmit`.
        unsafe { vk::push_next(&mut info, &mut tl) };
    }
    {
        let _q = lock_unpoison(&shared.queue_lock);
        // SAFETY: minimal empty submit waiting/signaling live binary semaphores on `graphics_queue`.
        unsafe { shared.raw.queue_submit(shared.graphics_queue, &[info], fence) }
            .expect("queue_submit binary semaphore op");
    }
    shared.sync.commit_submit(signal, Vec::new());
    serial
}

fn make_test_surface_texture(
    shared: &Arc<VulkanDeviceShared>,
    image: vk::Image,
) -> VulkanSurfaceTexture {
    // SAFETY: `shared.raw` is a live logical device; both semaphores are owned by the generation.
    let acq_sem = unsafe { shared.raw.create_semaphore(&vk::SemaphoreCreateInfo::default()) }
        .expect("create acquire semaphore");
    // SAFETY: `shared.raw` is a live logical device; both semaphores are owned by the generation.
    let pres_sem = unsafe { shared.raw.create_semaphore(&vk::SemaphoreCreateInfo::default()) }
        .expect("create present semaphore");
    let surface_handle = Arc::new(VulkanSurfaceHandle::new_for_test(
        vk::SurfaceKHR::from_raw(0x5A1E),
        |_| {},
    ));
    let generation = Arc::new(SwapchainGeneration {
        device: Arc::clone(shared),
        raw: vk::SwapchainKHR::null(),
        format: TextureFormat::Bgra8UnormSrgb,
        extent: vk::Extent2D { width: 4, height: 4 },
        images: vec![image],
        views: Vec::new(),
        acquire_semaphores: vec![Mutex::new(BinarySemSlot { raw: acq_sem, previously_used_serial: 0 })],
        present_semaphores: vec![Mutex::new(BinarySemSlot { raw: pres_sem, previously_used_serial: 0 })],
        image_layouts: Mutex::new(vec![vk::ImageLayout::UNDEFINED]),
        last_used_serial: AtomicU64::new(0),
        has_presented: AtomicBool::new(false),
        defer_retire: AtomicBool::new(false),
        surface_handle,
    });
    VulkanSurfaceTexture {
        generation,
        index: 0,
        acquire_sem_idx: 0,
        suboptimal: false,
        acquire_consumed: false,
        present_signaled: false,
        presented: false,
    }
}

#[test]
fn compute_swapchain_extent_rejects_zero_config_and_marks_minimized_surface_occluded() {
    let valid_caps = vk::SurfaceCapabilitiesKHR {
        current_extent: vk::Extent2D { width: 800, height: 600 },
        min_image_extent: vk::Extent2D { width: 1, height: 1 },
        max_image_extent: vk::Extent2D { width: 4096, height: 4096 },
        ..Default::default()
    };
    assert!(matches!(compute_swapchain_extent(0, 600, &valid_caps), Err(VulkanError::InvalidArgument(_))));
    assert!(matches!(compute_swapchain_extent(800, 0, &valid_caps), Err(VulkanError::InvalidArgument(_))));
    assert!(matches!(compute_swapchain_extent(0, 0, &valid_caps), Err(VulkanError::InvalidArgument(_))));

    let zero_max_w = vk::SurfaceCapabilitiesKHR {
        max_image_extent: vk::Extent2D { width: 0, height: 600 },
        ..valid_caps
    };
    let zero_max_h = vk::SurfaceCapabilitiesKHR {
        max_image_extent: vk::Extent2D { width: 800, height: 0 },
        ..valid_caps
    };
    let zero_cur = vk::SurfaceCapabilitiesKHR {
        current_extent: vk::Extent2D { width: 0, height: 0 },
        ..valid_caps
    };
    let zero_cur_h = vk::SurfaceCapabilitiesKHR {
        current_extent: vk::Extent2D { width: 800, height: 0 },
        ..valid_caps
    };
    assert_eq!(compute_swapchain_extent(800, 600, &zero_max_w).unwrap(), None);
    assert_eq!(compute_swapchain_extent(800, 600, &zero_max_h).unwrap(), None);
    assert_eq!(compute_swapchain_extent(800, 600, &zero_cur).unwrap(), None);
    assert_eq!(compute_swapchain_extent(800, 600, &zero_cur_h).unwrap(), None);

    assert_eq!(
        compute_swapchain_extent(1280, 720, &valid_caps).unwrap(),
        Some(vk::Extent2D { width: 800, height: 600 }),
    );

    let wayland_caps = vk::SurfaceCapabilitiesKHR {
        current_extent: vk::Extent2D { width: u32::MAX, height: u32::MAX },
        min_image_extent: vk::Extent2D { width: 64, height: 32 },
        max_image_extent: vk::Extent2D { width: 1920, height: 1080 },
        ..Default::default()
    };
    assert_eq!(
        compute_swapchain_extent(16, 4000, &wayland_caps).unwrap(),
        Some(vk::Extent2D { width: 64, height: 1080 }),
    );
    assert_eq!(
        compute_swapchain_extent(1280, 720, &wayland_caps).unwrap(),
        Some(vk::Extent2D { width: 1280, height: 720 }),
    );

    let inverted_min_caps = vk::SurfaceCapabilitiesKHR {
        current_extent: vk::Extent2D { width: u32::MAX, height: u32::MAX },
        min_image_extent: vk::Extent2D { width: 2048, height: 0 },
        max_image_extent: vk::Extent2D { width: 1024, height: 512 },
        ..Default::default()
    };
    assert_eq!(
        compute_swapchain_extent(500, 1, &inverted_min_caps).unwrap(),
        Some(vk::Extent2D { width: 1024, height: 1 }),
    );
}

#[test]
fn live_surface_texture_drains_signaled_present_semaphore_on_drop_and_survives_double_submit() {
    let Some((device, queue)) = try_open_device() else { return };
    let shared = &device.0.shared;

    let mut st = make_test_surface_texture(shared, vk::Image::from_raw(0x1010));
    let generation = Arc::clone(&st.generation);
    let pres_sem = st.present_semaphore();
    assert!(!generation.has_presented.load(Ordering::Acquire));

    assert!(submit_binary_semaphore_op(shared, None, Some(st.acquire_semaphore())) > 0);

    let s1 = queue.0.submit_for_surface(Vec::new(), &mut st).expect("first submit_for_surface");
    assert!(s1 > 0);
    assert!(st.acquire_consumed && st.present_signaled && !st.presented);
    assert_eq!(lock_unpoison(&generation.acquire_semaphores[0]).previously_used_serial, s1);
    assert_eq!(lock_unpoison(&generation.present_semaphores[0]).previously_used_serial, 0);

    // Double-submit without present must wait on `pres_sem` before re-signaling (no VUID-00067).
    let s2 = queue.0.submit_for_surface(Vec::new(), &mut st).expect("second submit_for_surface");
    assert!(s2 > s1);
    assert!(st.acquire_consumed && st.present_signaled && !st.presented);
    assert_eq!(lock_unpoison(&generation.acquire_semaphores[0]).previously_used_serial, s1);
    assert!(generation.last_used_serial.load(Ordering::Acquire) >= s2);

    // Dropping without presenting must drain the signaled `pres_sem` and stamp its serial.
    drop(st);
    let drain_serial = lock_unpoison(&generation.present_semaphores[0]).previously_used_serial;
    assert!(drain_serial > s2, "drop must drain signaled present semaphore");
    assert_eq!(lock_unpoison(&generation.acquire_semaphores[0]).previously_used_serial, s1);
    assert!(generation.last_used_serial.load(Ordering::Acquire) >= drain_serial);
    assert!(shared.sync.wait_for_serial(shared, drain_serial, Some(Duration::from_secs(5))).expect("wait drain"));

    // Confirm `pres_sem` is unsignaled and reusable, then consume before generation drops.
    assert!(submit_binary_semaphore_op(shared, None, Some(pres_sem)) > drain_serial);
    let cleanup = submit_binary_semaphore_op(shared, Some(pres_sem), None);
    assert!(shared.sync.wait_for_serial(shared, cleanup, Some(Duration::from_secs(5))).expect("wait cleanup"));

    // Explicit drain of both semaphores in one submit must be idempotent with `Drop`.
    let mut both = make_test_surface_texture(shared, vk::Image::from_raw(0x2020));
    let both_gen = Arc::clone(&both.generation);
    assert!(submit_binary_semaphore_op(shared, None, Some(both.acquire_semaphore())) > 0);
    assert!(submit_binary_semaphore_op(shared, None, Some(both.present_semaphore())) > 0);
    both.present_signaled = true;
    both.consume_pending_semaphores();
    assert!(both.acquire_consumed && !both.present_signaled);
    let both_serial = lock_unpoison(&both_gen.acquire_semaphores[0]).previously_used_serial;
    assert!(both_serial > 0);
    assert_eq!(lock_unpoison(&both_gen.present_semaphores[0]).previously_used_serial, both_serial);
    let serial_before_drop = shared.sync.last_submitted_serial();
    drop(both);
    assert_eq!(shared.sync.last_submitted_serial(), serial_before_drop, "Drop must not drain twice");
    assert!(shared.sync.wait_for_serial(shared, both_serial, Some(Duration::from_secs(5))).expect("wait both"));

    drop(generation);
    drop(both_gen);
    device.poll(PollType::wait_indefinitely()).expect("poll teardown");
}

#[test]
fn exports_failed_mapped_submit_preserves_active_surface_slot_for_retry_and_multi_submit() {
    let Some((device, queue)) = try_open_device() else { return };
    let shared = &device.0.shared;

    let tex = device.create_texture(&exports::TextureDescriptor {
        label: Some("synthetic_swapchain_target"),
        size: Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let raw_tex = tex.raw.as_ref().expect("valid texture").clone();
    let img = raw_tex.raw();

    let st = make_test_surface_texture(shared, img);
    assert!(submit_binary_semaphore_op(shared, None, Some(st.acquire_semaphore())) > 0);
    let slot = Arc::new(Mutex::new(Some(st)));
    lock_unpoison(&shared.active_surfaces).insert(img, Arc::clone(&slot));

    let mapped_buf = device.create_buffer(&BufferDescriptor {
        label: Some("mapped_staging"),
        size: 256,
        usage: BufferUsages::COPY_SRC,
        mapped_at_creation: true,
    });
    let copy_once = || {
        let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
        enc.copy_buffer_to_texture(
            TexelCopyBufferInfo {
                buffer: &mapped_buf,
                layout: TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(256),
                    rows_per_image: Some(1),
                },
            },
            TexelCopyTextureInfo {
                texture: &tex,
                mip_level: 0,
                origin: Origin3d::ZERO,
                aspect: TextureAspect::All,
            },
            Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
        );
        enc.finish()
    };

    // Mapped-buffer submit must fail without evicting `active_surfaces` or consuming semaphores.
    let scope = device.push_error_scope(ErrorFilter::Validation);
    assert_eq!(queue.submit([copy_once()]).index, 0);
    assert!(rune_core::task::block_on(scope.pop()).is_some(), "expected validation error");
    assert!(lock_unpoison(&shared.active_surfaces).get(&img).is_some_and(|s| Arc::ptr_eq(s, &slot)));
    {
        let guard = lock_unpoison(&slot);
        let live = guard.as_ref().expect("live surface slot");
        assert!(!live.acquire_consumed && !live.present_signaled);
        assert_eq!(live.generation.image_layout(0), vk::ImageLayout::UNDEFINED);
    }

    // Retry after unmap consumes `acquire_semaphore` only and keeps the slot + layout intact.
    mapped_buf.unmap();
    let s1 = queue.submit([copy_once()]).index;
    assert!(s1 > 0, "retry submit after unmap must succeed");
    assert!(lock_unpoison(&shared.active_surfaces).contains_key(&img));
    assert_eq!(raw_tex.committed_layout(0, 0), vk::ImageLayout::TRANSFER_DST_OPTIMAL);
    {
        let guard = lock_unpoison(&slot);
        let live = guard.as_ref().expect("live surface slot");
        assert!(live.acquire_consumed && !live.present_signaled);
        assert_eq!(live.generation.image_layout(0), vk::ImageLayout::UNDEFINED);
        assert_eq!(lock_unpoison(&live.generation.acquire_semaphores[0]).previously_used_serial, s1);
    }

    // Second submit in the same frame keeps the slot alive without re-consuming acquire or signaling present.
    let s2 = queue.submit([copy_once()]).index;
    assert!(s2 > s1, "second submit in same frame must succeed");
    assert!(lock_unpoison(&shared.active_surfaces).contains_key(&img));
    assert_eq!(raw_tex.committed_layout(0, 0), vk::ImageLayout::TRANSFER_DST_OPTIMAL);
    {
        let guard = lock_unpoison(&slot);
        let live = guard.as_ref().expect("live surface slot");
        assert!(live.acquire_consumed && !live.present_signaled);
        assert_eq!(live.generation.image_layout(0), vk::ImageLayout::UNDEFINED);
        assert_eq!(lock_unpoison(&live.generation.acquire_semaphores[0]).previously_used_serial, s1);
        assert!(live.generation.last_used_serial.load(Ordering::Acquire) >= s2);
    }

    lock_unpoison(&shared.active_surfaces).remove(&img);
    let serial_before_drop = shared.sync.last_submitted_serial();
    let taken = lock_unpoison(&slot).take();
    drop(taken);
    assert_eq!(shared.sync.last_submitted_serial(), serial_before_drop, "no pending semaphores to drain");
    device.poll(PollType::wait_indefinitely()).expect("poll cleanup");
}
