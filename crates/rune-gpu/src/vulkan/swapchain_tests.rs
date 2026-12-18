use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use core::time::Duration;
use std::sync::{Arc, Mutex, mpsc};

use crate::types::{
    BufferDescriptor, BufferUsages, CommandEncoderDescriptor, CompositeAlphaMode, DeviceDescriptor,
    ErrorFilter, Extent3d, InstanceDescriptor, Origin3d, PollType, PresentMode,
    RequestAdapterOptions, SurfaceConfiguration, SurfaceStatus,
    TexelCopyBufferInfo, TexelCopyBufferLayout, TexelCopyTextureInfo, TextureAspect,
    TextureDimension, TextureFormat, TextureUsages, TextureViewDescriptor,
};

use super::super::device::VulkanDeviceShared;
use super::super::exports;
use super::super::surface::{VulkanSurface, VulkanSurfaceHandle};
use super::super::sync::{RetainedObject, SubmitSignal};
use super::super::vk_ffi as vk;
use super::super::{VulkanError, lock_unpoison};
use super::policy::{
    plan_swapchain_create, resolve_swapchain_image_usage, resolve_swapchain_surface_format,
    select_composite_alpha,
};
use super::{
    AcquireOutcome, BinarySemSlot, PresentRects, SwapchainGeneration, SwapchainState,
    VulkanSurfaceTexture, VulkanSwapchain, compute_swapchain_extent,
};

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

fn make_test_generation(shared: &Arc<VulkanDeviceShared>, image: vk::Image) -> Arc<SwapchainGeneration> {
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
    Arc::new(SwapchainGeneration {
        device: Arc::clone(shared),
        raw: vk::SwapchainKHR::null(),
        format: TextureFormat::Bgra8UnormSrgb,
        extent: vk::Extent2D { width: 4, height: 4 },
        images: vec![image],
        views: Vec::new(),
        acquire_semaphores: vec![Mutex::new(BinarySemSlot::new(acq_sem))],
        present_semaphores: vec![Mutex::new(BinarySemSlot::new(pres_sem))],
        image_layouts: Mutex::new(vec![vk::ImageLayout::UNDEFINED]),
        last_used_serial: AtomicU64::new(0),
        has_presented: AtomicBool::new(false),
        presented_images_mask: AtomicU32::new(0),
        allows_preserving: true,
        needs_recreate: AtomicBool::new(false),
        defer_retire: AtomicBool::new(false),
        surface_handle,
    })
}

fn make_test_surface_texture(
    shared: &Arc<VulkanDeviceShared>,
    image: vk::Image,
) -> VulkanSurfaceTexture {
    VulkanSurfaceTexture {
        generation: make_test_generation(shared, image),
        index: 0,
        acquire_sem_idx: 0,
        suboptimal: false,
        image_preserved: false,
        submit_failed: false,
        acquire_consumed: false,
        present_signaled: false,
        presented: false,
    }
}

fn make_test_swapchain(generation: Arc<SwapchainGeneration>) -> VulkanSwapchain {
    let extent = generation.extent;
    VulkanSwapchain {
        generation,
        presents_rects_supported: false,
        retired: AtomicBool::new(false),
        op_lock: Mutex::new(()),
        state: Mutex::new(SwapchainState {
            next_acquire_index: 0,
            next_acquire_timeout: None,
            present_rects: PresentRects::new(false, extent),
            present_timing: super::PresentTimingState::new(false),
        }),
    }
}

fn make_test_surface_config() -> SurfaceConfiguration {
    SurfaceConfiguration {
        usage: TextureUsages::RENDER_ATTACHMENT,
        format: TextureFormat::Bgra8UnormSrgb,
        color_space: Default::default(),
        width: 4,
        height: 4,
        present_mode: PresentMode::Fifo,
        desired_maximum_frame_latency: 2,
        alpha_mode: CompositeAlphaMode::Opaque,
        view_formats: Vec::new(),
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

    let (width, height) = if cfg!(target_os = "android") { (1280, 720) } else { (800, 600) };
    assert_eq!(
        compute_swapchain_extent(1280, 720, &valid_caps).unwrap(),
        Some(vk::Extent2D { width, height }),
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

#[test]
fn failed_drain_preserves_pending_flags_poisons_slots_and_marks_needs_recreate() {
    let Some((device, _queue)) = try_open_device() else { return };
    let shared = &device.0.shared;

    let mut st = make_test_surface_texture(shared, vk::Image::from_raw(0x3030));
    st.present_signaled = true;
    let generation = Arc::clone(&st.generation);
    st.consume_pending_semaphores_with(|_, _| Err(VulkanError::OutOfMemory));
    assert!(!st.acquire_consumed && st.present_signaled);
    {
        let acq = lock_unpoison(&generation.acquire_semaphores[0]);
        assert!(acq.poisoned && acq.previously_used_serial == 0);
        let pres = lock_unpoison(&generation.present_semaphores[0]);
        assert!(pres.poisoned && pres.previously_used_serial == 0);
    }
    assert!(generation.needs_recreate.load(Ordering::Acquire));
    assert!(generation.defer_retire.load(Ordering::Acquire));

    let serial_before = shared.sync.last_submitted_serial();
    st.consume_pending_semaphores_with(|_, _| panic!("poisoned slots must not be resubmitted"));
    assert_eq!(shared.sync.last_submitted_serial(), serial_before);
    assert!(!st.acquire_consumed && st.present_signaled);

    generation.needs_recreate.store(false, Ordering::Release);
    let sc = make_test_swapchain(Arc::clone(&generation));
    assert!(matches!(sc.acquire(Some(Duration::ZERO)), Ok(AcquireOutcome::Status(SurfaceStatus::Outdated))));
    assert!(generation.needs_recreate.load(Ordering::Acquire));

    let mut lost_st = make_test_surface_texture(shared, vk::Image::from_raw(0x3031));
    let lost_gen = Arc::clone(&lost_st.generation);
    lost_st.consume_pending_semaphores_with(|_, _| Err(VulkanError::DeviceLost));
    assert!(!lost_st.acquire_consumed);
    assert!(lock_unpoison(&lost_gen.acquire_semaphores[0]).poisoned);
    assert!(lost_gen.needs_recreate.load(Ordering::Acquire));
    assert!(!lost_gen.defer_retire.load(Ordering::Acquire));

    drop(st);
    drop(sc);
    drop(generation);
    drop(lost_st);
    drop(lost_gen);
    device.poll(PollType::wait_indefinitely()).expect("poll cleanup");
}

#[test]
fn unpresented_discard_drop_and_present_wait_timeout_mark_needs_recreate() {
    let Some((device, queue)) = try_open_device() else { return };
    let shared = &device.0.shared;

    // Explicit discard drains first, marks `needs_recreate`, and forces `Outdated` on next acquire.
    let st_discard = make_test_surface_texture(shared, vk::Image::from_raw(0x4040));
    let gen_discard = Arc::clone(&st_discard.generation);
    assert!(submit_binary_semaphore_op(shared, None, Some(st_discard.acquire_semaphore())) > 0);
    let sc_discard = make_test_swapchain(Arc::clone(&gen_discard));
    sc_discard.discard(st_discard);
    assert!(lock_unpoison(&gen_discard.acquire_semaphores[0]).previously_used_serial > 0);
    assert!(gen_discard.needs_recreate.load(Ordering::Acquire));
    assert!(matches!(sc_discard.acquire(Some(Duration::ZERO)), Ok(AcquireOutcome::Status(SurfaceStatus::Outdated))));

    // Dropping without presenting also marks `needs_recreate` and returns `Outdated` on next acquire.
    let st_drop = make_test_surface_texture(shared, vk::Image::from_raw(0x4041));
    let gen_drop = Arc::clone(&st_drop.generation);
    assert!(submit_binary_semaphore_op(shared, None, Some(st_drop.acquire_semaphore())) > 0);
    let sc_drop = make_test_swapchain(Arc::clone(&gen_drop));
    drop(st_drop);
    assert!(lock_unpoison(&gen_drop.acquire_semaphores[0]).previously_used_serial > 0);
    assert!(gen_drop.needs_recreate.load(Ordering::Acquire));
    assert!(matches!(sc_drop.acquire(Some(Duration::ZERO)), Ok(AcquireOutcome::Status(SurfaceStatus::Outdated))));

    // Dropping an already-presented texture leaves `needs_recreate` clear.
    let mut st_presented = make_test_surface_texture(shared, vk::Image::from_raw(0x4042));
    st_presented.acquire_consumed = true;
    st_presented.present_signaled = true;
    st_presented.presented = true;
    let gen_presented = Arc::clone(&st_presented.generation);
    drop(st_presented);
    assert!(!gen_presented.needs_recreate.load(Ordering::Acquire));

    // Discarding a stale-generation texture must not mark the new swapchain as needing recreation.
    let mut st_stale = make_test_surface_texture(shared, vk::Image::from_raw(0x4043));
    st_stale.acquire_consumed = true;
    let gen_stale = Arc::clone(&st_stale.generation);
    let gen_fresh = make_test_generation(shared, vk::Image::from_raw(0x4044));
    let sc_fresh = make_test_swapchain(Arc::clone(&gen_fresh));
    sc_fresh.discard(st_stale);
    assert!(gen_stale.needs_recreate.load(Ordering::Acquire));
    assert!(!gen_fresh.needs_recreate.load(Ordering::Acquire));

    // Timing out while waiting on `present_semaphores[index]` drains acquire and forces `Outdated`.
    let st_timeout = make_test_surface_texture(shared, vk::Image::from_raw(0x4045));
    let gen_timeout = Arc::clone(&st_timeout.generation);
    assert!(submit_binary_semaphore_op(shared, None, Some(st_timeout.acquire_semaphore())) > 0);
    lock_unpoison(&gen_timeout.present_semaphores[0]).previously_used_serial = 1;
    let sc_timeout = make_test_swapchain(Arc::clone(&gen_timeout));
    assert!(matches!(
        sc_timeout.finalize_acquired(st_timeout, |_| Ok(false)),
        Ok(AcquireOutcome::Status(SurfaceStatus::Timeout)),
    ));
    assert!(lock_unpoison(&gen_timeout.acquire_semaphores[0]).previously_used_serial > 0);
    assert!(gen_timeout.needs_recreate.load(Ordering::Acquire));
    assert!(matches!(sc_timeout.acquire(Some(Duration::ZERO)), Ok(AcquireOutcome::Status(SurfaceStatus::Outdated))));

    // Poisoned `present_semaphores[index]` returns `Outdated` immediately without waiting.
    let st_poison = make_test_surface_texture(shared, vk::Image::from_raw(0x4046));
    let gen_poison = Arc::clone(&st_poison.generation);
    assert!(submit_binary_semaphore_op(shared, None, Some(st_poison.acquire_semaphore())) > 0);
    lock_unpoison(&gen_poison.present_semaphores[0]).poisoned = true;
    let sc_poison = make_test_swapchain(Arc::clone(&gen_poison));
    assert!(matches!(
        sc_poison.finalize_acquired(st_poison, |_| panic!("must not wait on poisoned present slot")),
        Ok(AcquireOutcome::Status(SurfaceStatus::Outdated)),
    ));
    assert!(lock_unpoison(&gen_poison.acquire_semaphores[0]).previously_used_serial > 0);
    assert!(gen_poison.needs_recreate.load(Ordering::Acquire));

    // Presenting against a concurrently retired swapchain drains present and returns `Outdated`.
    let mut st_ret = make_test_surface_texture(shared, vk::Image::from_raw(0x4047));
    st_ret.acquire_consumed = true;
    st_ret.present_signaled = true;
    let gen_ret = Arc::clone(&st_ret.generation);
    assert!(submit_binary_semaphore_op(shared, None, Some(st_ret.present_semaphore())) > 0);
    let sc_ret = make_test_swapchain(Arc::clone(&gen_ret));
    sc_ret.retire_now();
    assert!(matches!(sc_ret.present(&queue.0, st_ret), Ok(SurfaceStatus::Outdated)));
    assert!(lock_unpoison(&gen_ret.present_semaphores[0]).previously_used_serial > 0);
    assert!(!gen_ret.has_presented.load(Ordering::Acquire));

    device.poll(PollType::wait_indefinitely()).expect("poll cleanup");
}

#[test]
fn surface_serializes_concurrent_creation_and_avoids_reentrant_acquire_deadlock() {
    let Some((device, _queue)) = try_open_device() else { return };
    let shared = &device.0.shared;
    let cfg = make_test_surface_config();
    let surface_handle = Arc::new(VulkanSurfaceHandle::new_for_test(
        vk::SurfaceKHR::from_raw(0x5A1F),
        |_| {},
    ));
    let surf = Arc::new(VulkanSurface::new_for_test(Arc::clone(&shared.instance), surface_handle));
    surf.configure_with(shared, &cfg, |_, _, _| Ok(None)).expect("enter occluded state");

    // Two concurrent `Occluded -> Active` promotions serialize on `config_lock` and create once.
    let in_flight = Arc::new(AtomicUsize::new(0));
    let calls = Arc::new(AtomicUsize::new(0));
    let (entered_tx, entered_rx) = mpsc::channel();
    let g1 = make_test_generation(shared, vk::Image::from_raw(0x6060));
    let g2 = make_test_generation(shared, vk::Image::from_raw(0x6061));
    let surf_t1 = Arc::clone(&surf);
    let inf_t1 = Arc::clone(&in_flight);
    let calls_t1 = Arc::clone(&calls);
    let g1_t1 = Arc::clone(&g1);
    let t1 = std::thread::spawn(move || {
        surf_t1.promote_occluded_with(|_, _| {
            assert_eq!(inf_t1.fetch_add(1, Ordering::AcqRel), 0, "concurrent swapchain creation");
            calls_t1.fetch_add(1, Ordering::AcqRel);
            entered_tx.send(()).expect("signal promote entered");
            std::thread::sleep(Duration::from_millis(25));
            assert_eq!(inf_t1.fetch_sub(1, Ordering::AcqRel), 1);
            Ok(Some(make_test_swapchain(g1_t1)))
        })
    });
    entered_rx.recv().expect("wait promote entered");
    let sc2 = surf
        .promote_occluded_with(|_, _| {
            assert_eq!(in_flight.fetch_add(1, Ordering::AcqRel), 0, "concurrent swapchain creation");
            calls.fetch_add(1, Ordering::AcqRel);
            in_flight.fetch_sub(1, Ordering::AcqRel);
            Ok(Some(make_test_swapchain(Arc::clone(&g2))))
        })
        .expect("promote 2 ok")
        .expect("promote 2 active");
    let sc1 = t1.join().expect("join t1").expect("promote 1 ok").expect("promote 1 active");
    assert_eq!(calls.load(Ordering::Acquire), 1);
    assert!(Arc::ptr_eq(&sc1, &sc2));

    // Concurrent `configure_with` calls serialize and hand the first's swapchain as `old`.
    let (cfg_tx, cfg_rx) = mpsc::channel();
    let ga = make_test_generation(shared, vk::Image::from_raw(0x6062));
    let gb = make_test_generation(shared, vk::Image::from_raw(0x6063));
    let surf_ta = Arc::clone(&surf);
    let shared_ta = Arc::clone(shared);
    let cfg_ta = cfg.clone();
    let inf_ta = Arc::clone(&in_flight);
    let ga_ta = Arc::clone(&ga);
    let g1_ta = Arc::clone(&g1);
    let ta = std::thread::spawn(move || {
        surf_ta.configure_with(&shared_ta, &cfg_ta, |_, _, old| {
            assert!(old.is_some_and(|o| Arc::ptr_eq(&o.generation, &g1_ta)));
            assert_eq!(inf_ta.fetch_add(1, Ordering::AcqRel), 0, "concurrent configure creation");
            cfg_tx.send(()).expect("signal configure entered");
            std::thread::sleep(Duration::from_millis(25));
            assert_eq!(inf_ta.fetch_sub(1, Ordering::AcqRel), 1);
            Ok(Some(make_test_swapchain(ga_ta)))
        })
    });
    cfg_rx.recv().expect("wait configure entered");
    surf.configure_with(shared, &cfg, |_, _, old| {
        assert!(old.is_some_and(|o| Arc::ptr_eq(&o.generation, &ga)));
        assert_eq!(in_flight.fetch_add(1, Ordering::AcqRel), 0, "concurrent configure creation");
        assert_eq!(in_flight.fetch_sub(1, Ordering::AcqRel), 1);
        Ok(Some(make_test_swapchain(Arc::clone(&gb))))
    })
    .expect("configure 2 ok");
    ta.join().expect("join ta").expect("configure 1 ok");
    assert!(sc1.retired.load(Ordering::Acquire));

    // A completion callback firing inside `acquire_next_texture` must re-enter without deadlocking.
    let g_re = make_test_generation(shared, vk::Image::from_raw(0x6064));
    let sc_re = make_test_swapchain(Arc::clone(&g_re));
    surf.configure_with(shared, &cfg, |_, _, _| Ok(Some(sc_re))).expect("active configure");
    let s1 = submit_binary_semaphore_op(shared, None, None);
    assert!(s1 > 0);
    lock_unpoison(&g_re.acquire_semaphores[0]).previously_used_serial = s1;
    let fired = Arc::new(AtomicBool::new(false));
    let fired_cb = Arc::clone(&fired);
    let surf_cb = Arc::clone(&surf);
    shared.sync.retire_at(
        shared,
        s1,
        RetainedObject::Callback(Box::new(move || {
            assert!(!surf_cb.presents_rects());
            surf_cb.set_present_rects(&[]);
            assert!(surf_cb.set_next_acquire_timeout(None));
            surf_cb.unconfigure();
            fired_cb.store(true, Ordering::Release);
        })),
    );
    let outcome = surf.acquire_next_texture(Some(Duration::from_secs(5)));
    assert!(fired.load(Ordering::Acquire), "completion callback must run during acquire wait");
    assert!(matches!(outcome, Ok(AcquireOutcome::Status(SurfaceStatus::Outdated))));

    drop(sc1);
    drop(sc2);
    drop(surf);
    device.poll(PollType::wait_indefinitely()).expect("poll cleanup");
}

#[test]
fn exports_surface_releases_raw_lock_during_acquire_and_rejects_stale_finish() {
    let Some((device, _queue)) = try_open_device() else { return };
    let shared = &device.0.shared;
    let cfg = make_test_surface_config();
    let surface_handle = Arc::new(VulkanSurfaceHandle::new_for_test(
        vk::SurfaceKHR::from_raw(0x5A20),
        |_| {},
    ));
    let raw = VulkanSurface::new_for_test(Arc::clone(&shared.instance), surface_handle);
    let g_re = make_test_generation(shared, vk::Image::from_raw(0x7070));
    raw.configure_with(shared, &cfg, |_, _, _| Ok(Some(make_test_swapchain(Arc::clone(&g_re)))))
        .expect("active configure");
    let exp_surf: Arc<exports::Surface<'static>> = Arc::new(exports::Surface::new(raw, None));
    *lock_unpoison(&exp_surf.inner.bound_device) =
        Some((device.0.clone(), cfg.usage, Arc::from(cfg.view_formats.as_slice())));

    // Callback fired while polling `acquire_semaphores[0]` must re-enter `exports::Surface`
    // (`presents_rects` and `unconfigure`) without deadlocking on `inner.raw`.
    let s1 = submit_binary_semaphore_op(shared, None, None);
    assert!(s1 > 0);
    lock_unpoison(&g_re.acquire_semaphores[0]).previously_used_serial = s1;
    let fired = Arc::new(AtomicBool::new(false));
    let fired_cb = Arc::clone(&fired);
    let surf_cb = Arc::clone(&exp_surf);
    shared.sync.retire_at(
        shared,
        s1,
        RetainedObject::Callback(Box::new(move || {
            assert!(!surf_cb.presents_rects() && surf_cb.inner.acquiring.load(Ordering::Acquire));
            surf_cb.set_present_rects(&[]);
            surf_cb.unconfigure();
            fired_cb.store(true, Ordering::Release);
        })),
    );
    let outcome = exp_surf.get_current_texture();
    assert!(fired.load(Ordering::Acquire), "callback must run during get_current_texture");
    assert!(matches!(outcome, exports::CurrentSurfaceTexture::Outdated) && !exp_surf.inner.acquiring.load(Ordering::Acquire));

    // If `unconfigure` ran after acquire returned a texture, `finish_acquired_texture` drains it,
    // skips registration, and reports `Outdated`.
    *lock_unpoison(&exp_surf.inner.bound_device) =
        Some((device.0.clone(), cfg.usage, Arc::from(cfg.view_formats.as_slice())));
    let stale_gen = exp_surf.inner.swapchain_gen.load(Ordering::Acquire);
    exp_surf.unconfigure();
    let stale_img = vk::Image::from_raw(0x7071);
    let stale_st = make_test_surface_texture(shared, stale_img);
    let stale_sc_gen = Arc::clone(&stale_st.generation);
    assert!(submit_binary_semaphore_op(shared, None, Some(stale_st.acquire_semaphore())) > 0);
    let finished = exp_surf.finish_acquired_texture(
        stale_gen,
        device.0.clone(),
        cfg.usage,
        Arc::from(cfg.view_formats.as_slice()),
        stale_st,
    );
    assert!(matches!(finished, exports::CurrentSurfaceTexture::Outdated));
    assert!(lock_unpoison(&stale_sc_gen.acquire_semaphores[0]).previously_used_serial > 0);
    assert!(stale_sc_gen.needs_recreate.load(Ordering::Acquire));
    assert!(lock_unpoison(&exp_surf.inner.live_frame).is_none());
    assert!(!lock_unpoison(&shared.active_surfaces).contains_key(&stale_img));

    // While `configuring > 0`, both `get_current_texture` and `finish_acquired_texture` return `Outdated`.
    *lock_unpoison(&exp_surf.inner.bound_device) =
        Some((device.0.clone(), cfg.usage, Arc::from(cfg.view_formats.as_slice())));
    let cfg_gen = exp_surf.inner.swapchain_gen.load(Ordering::Acquire);
    lock_unpoison(&exp_surf.inner.raw).configuring = 1;
    assert!(matches!(exp_surf.get_current_texture(), exports::CurrentSurfaceTexture::Outdated));
    let cfg_img = vk::Image::from_raw(0x7073);
    let cfg_st = make_test_surface_texture(shared, cfg_img);
    let cfg_sc_gen = Arc::clone(&cfg_st.generation);
    assert!(submit_binary_semaphore_op(shared, None, Some(cfg_st.acquire_semaphore())) > 0);
    assert!(matches!(
        exp_surf.finish_acquired_texture(
            cfg_gen,
            device.0.clone(),
            cfg.usage,
            Arc::from(cfg.view_formats.as_slice()),
            cfg_st,
        ),
        exports::CurrentSurfaceTexture::Outdated,
    ));
    assert!(lock_unpoison(&cfg_sc_gen.acquire_semaphores[0]).previously_used_serial > 0);
    assert!(!lock_unpoison(&shared.active_surfaces).contains_key(&cfg_img));
    lock_unpoison(&exp_surf.inner.raw).configuring = 0;

    // A texture whose `generation.device` does not match `bound_device` is drained and rejected.
    if let Some((other_dev, _other_queue)) = try_open_device() {
        let other_shared = &other_dev.0.shared;
        let mismatch_img = vk::Image::from_raw(0x7074);
        let mismatch_st = make_test_surface_texture(other_shared, mismatch_img);
        let mismatch_gen = Arc::clone(&mismatch_st.generation);
        assert!(submit_binary_semaphore_op(other_shared, None, Some(mismatch_st.acquire_semaphore())) > 0);
        assert!(matches!(
            exp_surf.finish_acquired_texture(
                cfg_gen,
                device.0.clone(),
                cfg.usage,
                Arc::from(cfg.view_formats.as_slice()),
                mismatch_st,
            ),
            exports::CurrentSurfaceTexture::Outdated,
        ));
        assert!(lock_unpoison(&mismatch_gen.acquire_semaphores[0]).previously_used_serial > 0);
        assert!(mismatch_gen.needs_recreate.load(Ordering::Acquire));
        assert!(!lock_unpoison(&shared.active_surfaces).contains_key(&mismatch_img));
        other_dev.poll(PollType::wait_indefinitely()).expect("poll other cleanup");
    }

    // If `inner.raw` was already taken (surface dropped), `finish_acquired_texture` reports `Lost`.
    let drop_gen = exp_surf.inner.swapchain_gen.load(Ordering::Acquire);
    let taken_raw = lock_unpoison(&exp_surf.inner.raw).surface.take();
    let lost_img = vk::Image::from_raw(0x7072);
    let lost_st = make_test_surface_texture(shared, lost_img);
    let lost_sc_gen = Arc::clone(&lost_st.generation);
    assert!(submit_binary_semaphore_op(shared, None, Some(lost_st.acquire_semaphore())) > 0);
    let finished_lost = exp_surf.finish_acquired_texture(
        drop_gen,
        device.0.clone(),
        cfg.usage,
        Arc::from(cfg.view_formats.as_slice()),
        lost_st,
    );
    assert!(matches!(finished_lost, exports::CurrentSurfaceTexture::Lost));
    assert!(lock_unpoison(&lost_sc_gen.acquire_semaphores[0]).previously_used_serial > 0);
    assert!(!lock_unpoison(&shared.active_surfaces).contains_key(&lost_img));

    drop(taken_raw);
    drop(exp_surf);
    device.poll(PollType::wait_indefinitely()).expect("poll cleanup");
}

#[test]
fn failed_present_respects_vk_queue_present_semaphore_semantics() {
    let Some((device, queue)) = try_open_device() else { return };
    let shared = &device.0.shared;

    let make_ready = |shared: &Arc<VulkanDeviceShared>, tag: u64, signal_pres: bool| {
        let mut st = make_test_surface_texture(shared, vk::Image::from_raw(tag));
        st.acquire_consumed = true;
        st.present_signaled = true;
        if signal_pres {
            assert!(submit_binary_semaphore_op(shared, None, Some(st.present_semaphore())) > 0);
        }
        let generation = Arc::clone(&st.generation);
        let sc = make_test_swapchain(Arc::clone(&generation));
        (st, generation, sc)
    };

    // `Ok(false)` (`VK_SUCCESS`) sets `has_presented` and keeps `needs_recreate` / `poisoned` clear.
    let (st_ok, gen_ok, sc_ok) = make_ready(shared, 0x8080, false);
    assert!(matches!(sc_ok.present_with(&queue.0, st_ok, |_| Ok(false)), Ok(SurfaceStatus::Good)));
    assert!(gen_ok.has_presented.load(Ordering::Acquire) && gen_ok.presented_images_mask.load(Ordering::Acquire) == 1);
    let (mut st_sf, gen_sf, sc_sf) = make_ready(shared, 0x8089, false); st_sf.submit_failed = true;
    assert!(matches!(sc_sf.present_with(&queue.0, st_sf, |_| Ok(false)), Ok(SurfaceStatus::Good)) && gen_sf.presented_images_mask.load(Ordering::Acquire) == 0);
    assert!(!gen_ok.needs_recreate.load(Ordering::Acquire));
    {
        let slot = lock_unpoison(&gen_ok.present_semaphores[0]);
        assert!(!slot.poisoned && slot.previously_used_serial == 0);
    }

    // `OUT_OF_HOST_MEMORY` and `OUT_OF_DEVICE_MEMORY`: present not enqueued, semaphore NOT consumed
    // -> `has_presented` stays false, semaphore is drained cleanly, and `needs_recreate` is set.
    for (idx, code) in [vk::Result::ERROR_OUT_OF_HOST_MEMORY, vk::Result::ERROR_OUT_OF_DEVICE_MEMORY]
        .into_iter()
        .enumerate()
    {
        let (st_oom, gen_oom, sc_oom) = make_ready(shared, 0x8081 + idx as u64, true);
        let res = sc_oom.present_with(&queue.0, st_oom, |_| Err(code));
        assert!(matches!(res, Err(VulkanError::OutOfMemory)));
        assert!(!gen_oom.has_presented.load(Ordering::Acquire) && gen_oom.presented_images_mask.load(Ordering::Acquire) == 0);
        assert!(gen_oom.needs_recreate.load(Ordering::Acquire));
        assert!(!gen_oom.defer_retire.load(Ordering::Acquire));
        {
            let slot = lock_unpoison(&gen_oom.present_semaphores[0]);
            assert!(!slot.poisoned && slot.previously_used_serial > 0);
        }
        assert!(matches!(sc_oom.acquire(Some(Duration::ZERO)), Ok(AcquireOutcome::Status(SurfaceStatus::Outdated))));
    }

    // `OUT_OF_DATE_KHR` and `SURFACE_LOST_KHR`: indeterminate semaphore consumption -> poison slot,
    // do NOT double-wait drain, set `needs_recreate` and `has_presented` (so retirement waits for
    // queue idle and destroys immediately) without pre-setting `defer_retire`.
    for (idx, (code, want)) in [
        (vk::Result::ERROR_OUT_OF_DATE_KHR, SurfaceStatus::Outdated),
        (vk::Result::ERROR_SURFACE_LOST_KHR, SurfaceStatus::Lost),
    ]
    .into_iter()
    .enumerate()
    {
        let (st_err, gen_err, sc_err) = make_ready(shared, 0x8084 + idx as u64, false);
        let serial_before = shared.sync.last_submitted_serial();
        assert_eq!(sc_err.present_with(&queue.0, st_err, |_| Err(code)).expect("mapped status"), want);
        assert_eq!(shared.sync.last_submitted_serial(), serial_before, "must not double-wait indeterminate sem");
        assert!(gen_err.has_presented.load(Ordering::Acquire) && gen_err.presented_images_mask.load(Ordering::Acquire) == 0);
        assert!(gen_err.needs_recreate.load(Ordering::Acquire));
        assert!(!gen_err.defer_retire.load(Ordering::Acquire));
        assert!(lock_unpoison(&gen_err.present_semaphores[0]).poisoned);
    }

    // `ERROR_DEVICE_LOST`: use an isolated device; poisons slot and marks `has_presented` without
    // draining or pre-setting `defer_retire`.
    if let Some((lost_dev, lost_queue)) = try_open_device() {
        let lost_shared = &lost_dev.0.shared;
        let (st_lost, gen_lost, sc_lost) = make_ready(lost_shared, 0x8086, false);
        let serial_before = lost_shared.sync.last_submitted_serial();
        let res = sc_lost.present_with(&lost_queue.0, st_lost, |_| Err(vk::Result::ERROR_DEVICE_LOST));
        assert_eq!(res.expect("device lost status"), SurfaceStatus::Lost);
        assert!(lost_shared.is_hardware_lost());
        assert_eq!(lost_shared.sync.last_submitted_serial(), serial_before);
        assert!(gen_lost.has_presented.load(Ordering::Acquire) && gen_lost.presented_images_mask.load(Ordering::Acquire) == 0);
        assert!(gen_lost.needs_recreate.load(Ordering::Acquire));
        assert!(!gen_lost.defer_retire.load(Ordering::Acquire));
        assert!(lock_unpoison(&gen_lost.present_semaphores[0]).poisoned);
    }

    device.poll(PollType::wait_indefinitely()).expect("poll cleanup");
}

#[test]
fn select_composite_alpha_and_surface_format_and_usage_policy_matrix() {
    use crate::types::{CompositeAlphaMode as A, SurfaceColorSpace as SCS, TextureFormat as TF, TextureUsages as TU};
    use crate::vulkan::vk_ffi::{ColorSpaceKHR as CS, CompositeAlphaFlagsKHR as CA, Format as F, ImageUsageFlags as U};

    // Composite alpha: `POST_MULTIPLIED` fallback, lowest set bit for unknown bits, `OPAQUE` on empty.
    assert_eq!(select_composite_alpha(A::Auto, CA::OPAQUE | CA::INHERIT | CA::POST_MULTIPLIED), CA::OPAQUE);
    assert_eq!(select_composite_alpha(A::Auto, CA::INHERIT | CA::POST_MULTIPLIED), CA::INHERIT);
    assert_eq!(select_composite_alpha(A::Auto, CA::PRE_MULTIPLIED | CA::POST_MULTIPLIED), CA::PRE_MULTIPLIED);
    for req in [A::Auto, A::Opaque, A::PreMultiplied, A::PostMultiplied, A::Inherit] {
        assert_eq!(select_composite_alpha(req, CA::POST_MULTIPLIED), CA::POST_MULTIPLIED);
    }
    assert_eq!(select_composite_alpha(A::Auto, CA::from_raw(0b11_0000)), CA::from_raw(0b01_0000));
    assert_eq!(select_composite_alpha(A::Opaque, CA::from_raw(1 << 31)), CA::from_raw(1 << 31));
    assert_eq!(select_composite_alpha(A::Auto, CA::empty()), CA::OPAQUE);

    // Surface format: `UNDEFINED` wildcard honors `color_space`, `Auto` prefers sRGB then first match, exact match.
    let sf = |format, color_space| vk::SurfaceFormatKHR { format, color_space };
    let wc = [sf(F::UNDEFINED, CS::SRGB_NONLINEAR)];
    assert_eq!(resolve_swapchain_surface_format(TF::Bgra8UnormSrgb, SCS::Auto, &wc).unwrap(), sf(F::B8G8R8A8_SRGB, CS::SRGB_NONLINEAR));
    assert_eq!(resolve_swapchain_surface_format(TF::Bgra8UnormSrgb, SCS::Srgb, &wc).unwrap(), sf(F::B8G8R8A8_SRGB, CS::SRGB_NONLINEAR));
    assert!(matches!(resolve_swapchain_surface_format(TF::Rgba16Float, SCS::ExtendedSrgbLinear, &wc), Err(VulkanError::Unsupported(_))));
    let wc_hdr = [sf(F::UNDEFINED, CS::EXTENDED_SRGB_LINEAR_EXT)];
    assert_eq!(resolve_swapchain_surface_format(TF::Rgba16Float, SCS::Auto, &wc_hdr).unwrap(), sf(F::R16G16B16A16_SFLOAT, CS::EXTENDED_SRGB_LINEAR_EXT));
    assert_eq!(resolve_swapchain_surface_format(TF::Rgba16Float, SCS::ExtendedSrgbLinear, &wc_hdr).unwrap(), sf(F::R16G16B16A16_SFLOAT, CS::EXTENDED_SRGB_LINEAR_EXT));
    assert!(matches!(resolve_swapchain_surface_format(TF::Bgra8UnormSrgb, SCS::Srgb, &wc_hdr), Err(VulkanError::Unsupported(_))));
    let sup = [sf(F::B8G8R8A8_SRGB, CS::DISPLAY_P3_NONLINEAR_EXT), sf(F::B8G8R8A8_SRGB, CS::SRGB_NONLINEAR), sf(F::R16G16B16A16_SFLOAT, CS::EXTENDED_SRGB_LINEAR_EXT)];
    assert_eq!(resolve_swapchain_surface_format(TF::Bgra8UnormSrgb, SCS::Auto, &sup).unwrap(), sf(F::B8G8R8A8_SRGB, CS::SRGB_NONLINEAR));
    assert_eq!(resolve_swapchain_surface_format(TF::Rgba16Float, SCS::Auto, &sup).unwrap(), sf(F::R16G16B16A16_SFLOAT, CS::EXTENDED_SRGB_LINEAR_EXT));
    assert_eq!(resolve_swapchain_surface_format(TF::Rgba16Float, SCS::ExtendedSrgbLinear, &sup).unwrap(), sf(F::R16G16B16A16_SFLOAT, CS::EXTENDED_SRGB_LINEAR_EXT));
    assert!(matches!(resolve_swapchain_surface_format(TF::Rgba16Float, SCS::Srgb, &sup), Err(VulkanError::Unsupported(_))));
    assert!(matches!(resolve_swapchain_surface_format(TF::Rgb10a2Unorm, SCS::Auto, &sup), Err(VulkanError::Unsupported(_))));
    assert!(matches!(resolve_swapchain_surface_format(TF::Bgra8UnormSrgb, SCS::Auto, &[]), Err(VulkanError::Unsupported(_))));

    // Image usage: reject empty, unknown, unmapped, unsupported, and transfer-only surface usage bits.
    assert!(matches!(resolve_swapchain_image_usage(TU::empty(), TF::Bgra8UnormSrgb, U::COLOR_ATTACHMENT), Err(VulkanError::InvalidArgument(_))));
    assert!(matches!(resolve_swapchain_image_usage(TU::from_bits_retain(1 << 31), TF::Bgra8UnormSrgb, U::COLOR_ATTACHMENT), Err(VulkanError::InvalidArgument(_))));
    for bad in [TU::TRANSIENT_ATTACHMENT, TU::STORAGE_ATOMIC, TU::RENDER_ATTACHMENT | TU::STORAGE_ATOMIC] {
        assert!(matches!(resolve_swapchain_image_usage(bad, TF::Bgra8UnormSrgb, U::COLOR_ATTACHMENT | U::STORAGE), Err(VulkanError::Unsupported(_))));
    }
    assert!(matches!(resolve_swapchain_image_usage(TU::RENDER_ATTACHMENT | TU::COPY_SRC, TF::Bgra8UnormSrgb, U::COLOR_ATTACHMENT), Err(VulkanError::Unsupported(_))));
    for xfer in [TU::COPY_SRC, TU::COPY_DST, TU::COPY_SRC | TU::COPY_DST] {
        assert!(matches!(resolve_swapchain_image_usage(xfer, TF::Bgra8UnormSrgb, U::TRANSFER_SRC | U::TRANSFER_DST), Err(VulkanError::Unsupported(_))));
    }
    assert_eq!(resolve_swapchain_image_usage(TU::RENDER_ATTACHMENT | TU::COPY_DST, TF::Bgra8UnormSrgb, U::COLOR_ATTACHMENT | U::TRANSFER_DST).unwrap(), U::COLOR_ATTACHMENT | U::TRANSFER_DST);
    assert_eq!(resolve_swapchain_image_usage(TU::TEXTURE_BINDING | TU::COPY_DST, TF::Bgra8UnormSrgb, U::SAMPLED | U::TRANSFER_DST).unwrap(), U::SAMPLED | U::TRANSFER_DST);
    assert_eq!(resolve_swapchain_image_usage(TU::STORAGE_BINDING, TF::Bgra8UnormSrgb, U::STORAGE).unwrap(), U::STORAGE);

    // End-to-end plan builder.
    let mut cfg = make_test_surface_config();
    (cfg.format, cfg.color_space, cfg.alpha_mode, cfg.usage) = (TF::Rgba16Float, SCS::Auto, A::Auto, TU::RENDER_ATTACHMENT | TU::COPY_DST);
    let caps = vk::SurfaceCapabilitiesKHR {
        min_image_count: 2, max_image_count: 3,
        current_extent: vk::Extent2D { width: 640, height: 480 },
        min_image_extent: vk::Extent2D { width: 1, height: 1 },
        max_image_extent: vk::Extent2D { width: 4096, height: 4096 },
        supported_transforms: vk::SurfaceTransformFlagsKHR::IDENTITY,
        current_transform: vk::SurfaceTransformFlagsKHR::IDENTITY,
        supported_composite_alpha: CA::POST_MULTIPLIED,
        supported_usage_flags: U::COLOR_ATTACHMENT | U::TRANSFER_DST,
        ..Default::default()
    };
    let s_raw = vk::SurfaceKHR::from_raw(0x88);
    let plan = plan_swapchain_create(s_raw, &cfg, &caps, &sup, &[vk::PresentModeKHR::FIFO], false, false, vk::SwapchainKHR::from_raw(0x99)).unwrap().expect("plan");
    assert_eq!((plan.create_info.image_format, plan.create_info.image_color_space, plan.create_info.composite_alpha, plan.create_info.image_usage, plan.create_info.min_image_count),
        (F::R16G16B16A16_SFLOAT, CS::EXTENDED_SRGB_LINEAR_EXT, CA::POST_MULTIPLIED, U::COLOR_ATTACHMENT | U::TRANSFER_DST, 3));
    assert_eq!((plan.create_info.old_swapchain, plan.view_formats.is_none(), plan.create_info.clipped, plan.allows_preserving), (vk::SwapchainKHR::from_raw(0x99), true, vk::TRUE, false));
    let min_caps = vk::SurfaceCapabilitiesKHR { current_extent: vk::Extent2D { width: 0, height: 0 }, ..caps };
    assert!(plan_swapchain_create(s_raw, &cfg, &min_caps, &sup, &[vk::PresentModeKHR::FIFO], false, false, vk::SwapchainKHR::null()).unwrap().is_none());
}

#[test]
fn cloned_swapchain_texture_and_view_pin_generation_and_reject_post_present_views() {
    let Some((device, _queue)) = try_open_device() else { return };
    let shared = &device.0.shared;
    let mut cfg = make_test_surface_config();
    cfg.usage = TextureUsages::RENDER_ATTACHMENT | TextureUsages::TEXTURE_BINDING;
    let backing = device.create_texture(&exports::TextureDescriptor {
        label: Some("swapchain_lifetime_backing"),
        size: Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
        mip_level_count: 1, sample_count: 1, dimension: TextureDimension::D2,
        format: cfg.format, usage: cfg.usage, view_formats: &[],
    });
    let img = backing.raw.as_ref().expect("backing texture").raw();
    let handle = Arc::new(VulkanSurfaceHandle::new_for_test(vk::SurfaceKHR::from_raw(0x5A21), |_| {}));
    let exp_surf = exports::Surface::new(VulkanSurface::new_for_test(Arc::clone(&shared.instance), handle), None);
    let vf: Arc<[TextureFormat]> = Arc::from(cfg.view_formats.as_slice());
    *lock_unpoison(&exp_surf.inner.bound_device) = Some((device.0.clone(), cfg.usage, Arc::clone(&vf)));
    let surf_gen = exp_surf.inner.swapchain_gen.load(Ordering::Acquire);

    // In-flight acquire reservation rejects concurrent callers without clearing the owner's flag.
    exp_surf.inner.acquiring.store(true, Ordering::Release);
    let acq_scope = device.push_error_scope(ErrorFilter::Validation);
    assert!(matches!(exp_surf.get_current_texture(), exports::CurrentSurfaceTexture::Validation) && rune_core::task::block_on(acq_scope.pop()).is_some() && exp_surf.inner.acquiring.load(Ordering::Acquire));
    exp_surf.inner.acquiring.store(false, Ordering::Release);
    assert!(matches!(exp_surf.get_current_texture(), exports::CurrentSurfaceTexture::Lost) && !exp_surf.inner.acquiring.load(Ordering::Acquire));

    let mut st = make_test_surface_texture(shared, img);
    (st.acquire_consumed, st.present_signaled, st.presented) = (true, true, true);
    let weak_gen = Arc::downgrade(&st.generation);
    let exports::CurrentSurfaceTexture::Success(frame) = exp_surf.finish_acquired_texture(surf_gen, device.0.clone(), cfg.usage, Arc::clone(&vf), st) else { panic!("expected Success") };
    let cloned_tex = frame.texture.clone();
    let view_live = frame.texture.create_view(&TextureViewDescriptor::default());
    assert!(view_live.raw.is_some());

    // Re-entrant acquire and duplicate `finish_acquired_texture` reject with `Validation`.
    let scope = device.push_error_scope(ErrorFilter::Validation);
    assert!(matches!(exp_surf.get_current_texture(), exports::CurrentSurfaceTexture::Validation));
    assert!(rune_core::task::block_on(scope.pop()).is_some());
    let dup_st = make_test_surface_texture(shared, vk::Image::from_raw(0x7099));
    let dup_gen = Arc::clone(&dup_st.generation);
    assert!(submit_binary_semaphore_op(shared, None, Some(dup_st.acquire_semaphore())) > 0);
    let dup_scope = device.push_error_scope(ErrorFilter::Validation);
    assert!(matches!(exp_surf.finish_acquired_texture(surf_gen, device.0.clone(), cfg.usage, Arc::clone(&vf), dup_st), exports::CurrentSurfaceTexture::Validation));
    assert!(rune_core::task::block_on(dup_scope.pop()).is_some());
    assert!(lock_unpoison(&dup_gen.acquire_semaphores[0]).previously_used_serial > 0 && dup_gen.needs_recreate.load(Ordering::Acquire));
    assert!(lock_unpoison(&shared.active_surfaces).contains_key(&img));

    // Present clears liveness; cloned texture rejects new views while pinning `SwapchainGeneration`.
    frame.present();
    assert!(lock_unpoison(&exp_surf.inner.live_frame).is_none());
    let raw_cloned = cloned_tex.raw.as_ref().expect("raw texture");
    assert!(matches!(raw_cloned.create_view(&TextureViewDescriptor::default()), Err(VulkanError::InvalidArgument(_))));
    let s1 = submit_binary_semaphore_op(shared, None, None);
    raw_cloned.inner.mark_used(s1);
    assert!(weak_gen.upgrade().expect("pinned").last_used_serial.load(Ordering::Acquire) >= s1);
    drop(cloned_tex);
    let pinned_gen = weak_gen.upgrade().expect("view pins generation");
    assert_eq!(Arc::strong_count(&pinned_gen), 2);
    let s2 = submit_binary_semaphore_op(shared, None, None);
    view_live.raw.as_ref().unwrap().inner.texture.as_ref().unwrap().last_used_serial.store(s2, Ordering::Release);
    drop(view_live);
    assert_eq!(Arc::strong_count(&pinned_gen), 1);
    assert!(pinned_gen.last_used_serial.load(Ordering::Acquire) >= s2);
    drop(pinned_gen);
    assert!(weak_gen.upgrade().is_none());

    // `Drop` and `unconfigure` also clear `frame_live` so subsequent `create_view` calls fail.
    for uncfg in [false, true] {
        let mut s = make_test_surface_texture(shared, img);
        (s.acquire_consumed, s.presented) = (true, true);
        let exports::CurrentSurfaceTexture::Success(f) = exp_surf.finish_acquired_texture(surf_gen, device.0.clone(), cfg.usage, Arc::clone(&vf), s) else { panic!("expected Success") };
        let t = f.texture.clone();
        if uncfg { exp_surf.unconfigure(); } else { drop(f); }
        assert!(lock_unpoison(&exp_surf.inner.live_frame).is_none());
        assert!(matches!(t.raw.as_ref().unwrap().create_view(&TextureViewDescriptor::default()), Err(VulkanError::InvalidArgument(_))));
    }
    drop(exp_surf);
    device.poll(PollType::wait_indefinitely()).expect("poll cleanup");
    drop(backing);
}
