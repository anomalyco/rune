use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::types::{
    CompositeAlphaMode, DeviceDescriptor, Extent3d, InstanceDescriptor, PollType, PresentMode,
    RequestAdapterOptions, SurfaceColorSpace, SurfaceConfiguration, SurfaceStatus,
    TextureDimension, TextureFormat, TextureUsages,
};

use super::super::exports;
use super::super::surface::{VulkanSurface, VulkanSurfaceHandle};
use super::super::vk_ffi as vk;
use super::super::{lock_unpoison, texture_format_to_vk};
use super::policy::{
    acquired_image_layout, mark_presented_image, plan_swapchain_create, take_presented_image,
};
use super::{
    BinarySemSlot, PresentRects, SwapchainGeneration, SwapchainState, VulkanSurfaceTexture,
    VulkanSwapchain,
};

#[test]
fn mailbox_wayland_incremental_present_preserves_layout_and_image_info() {
    let caps = vk::SurfaceCapabilitiesKHR {
        min_image_count: 2,
        max_image_count: 8,
        current_extent: vk::Extent2D { width: 4, height: 4 },
        min_image_extent: vk::Extent2D { width: 1, height: 1 },
        max_image_extent: vk::Extent2D { width: 4096, height: 4096 },
        supported_transforms: vk::SurfaceTransformFlagsKHR::IDENTITY,
        current_transform: vk::SurfaceTransformFlagsKHR::IDENTITY,
        supported_composite_alpha: vk::CompositeAlphaFlagsKHR::OPAQUE,
        supported_usage_flags: vk::ImageUsageFlags::COLOR_ATTACHMENT
            | vk::ImageUsageFlags::TRANSFER_DST,
        ..Default::default()
    };
    let formats = [vk::SurfaceFormatKHR {
        format: texture_format_to_vk(TextureFormat::Bgra8UnormSrgb),
        color_space: vk::ColorSpaceKHR::SRGB_NONLINEAR,
    }];
    let all_modes = [
        vk::PresentModeKHR::FIFO,
        vk::PresentModeKHR::MAILBOX,
        vk::PresentModeKHR::IMMEDIATE,
        vk::PresentModeKHR::FIFO_RELAXED,
    ];
    let cases = [
        (PresentMode::Mailbox, true, true, true),
        (PresentMode::Fifo, true, true, true),
        (PresentMode::Immediate, true, true, false),
        (PresentMode::FifoRelaxed, true, true, false),
        (PresentMode::Mailbox, false, true, false),
        (PresentMode::Mailbox, true, false, false),
    ];
    let cfg_for = |present_mode| SurfaceConfiguration {
        usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_DST,
        format: TextureFormat::Bgra8UnormSrgb,
        color_space: SurfaceColorSpace::Auto,
        width: 4,
        height: 4,
        present_mode,
        desired_maximum_frame_latency: 2,
        alpha_mode: CompositeAlphaMode::Opaque,
        view_formats: Vec::new(),
    };

    for &(mode, is_wayland, has_incremental_present, want) in &cases {
        let plan = plan_swapchain_create(
            vk::SurfaceKHR::from_raw(0x88),
            &cfg_for(mode),
            &caps,
            &formats,
            &all_modes,
            false,
            is_wayland && has_incremental_present,
            vk::SwapchainKHR::null(),
        )
        .unwrap()
        .expect("plan");
        assert_eq!(plan.allows_preserving, want, "{mode:?} wayland={is_wayland} inc={has_incremental_present}");
        assert_eq!(plan.create_info.clipped, if want { vk::FALSE } else { vk::TRUE });
        let mask = AtomicU32::new(0);
        assert!(!take_presented_image(&mask, 0, plan.allows_preserving));
        mark_presented_image(&mask, 0, plan.allows_preserving);
        let preserved = take_presented_image(&mask, 0, plan.allows_preserving);
        assert_eq!(preserved, want);
        assert_eq!(
            acquired_image_layout(preserved),
            if want { vk::ImageLayout::PRESENT_SRC_KHR } else { vk::ImageLayout::UNDEFINED },
        );
    }

    let instance = exports::Instance::new(InstanceDescriptor::new_without_display_handle());
    let Ok(adapter) = rune_core::task::block_on(instance.request_adapter(&RequestAdapterOptions::default())) else {
        return;
    };
    let Ok((device, queue)) = rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default())) else {
        return;
    };
    let shared = &device.0.shared;
    let cfg = cfg_for(PresentMode::Mailbox);
    let backing = device.create_texture(&exports::TextureDescriptor {
        label: Some("mailbox_preserving_backing"),
        size: Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: cfg.format,
        usage: cfg.usage,
        view_formats: &[],
    });
    let img = backing.raw_vulkan().expect("backing").raw();
    let vf: Arc<[TextureFormat]> = Arc::from(cfg.view_formats.as_slice());

    for (idx, &(mode, is_wayland, has_incremental_present, want)) in cases.iter().enumerate() {
        let mut handle = VulkanSurfaceHandle::new_for_test(vk::SurfaceKHR::from_raw(0x5A30 + idx as u64), |_| {});
        handle.is_wayland = is_wayland;
        let handle = Arc::new(handle);
        let plan = plan_swapchain_create(
            handle.raw,
            &cfg_for(mode),
            &caps,
            &formats,
            &all_modes,
            false,
            handle.is_wayland && has_incremental_present,
            vk::SwapchainKHR::null(),
        )
        .unwrap()
        .expect("plan");
        // SAFETY: `shared.raw` is a live logical device; both semaphores are owned by `generation`.
        let acq_sem = unsafe { shared.raw.create_semaphore(&vk::SemaphoreCreateInfo::default()) }.expect("acq sem");
        // SAFETY: `shared.raw` is a live logical device; both semaphores are owned by `generation`.
        let pres_sem = unsafe { shared.raw.create_semaphore(&vk::SemaphoreCreateInfo::default()) }.expect("pres sem");
        let generation = Arc::new(SwapchainGeneration {
            device: Arc::clone(shared),
            raw: vk::SwapchainKHR::null(),
            format: cfg.format,
            extent: vk::Extent2D { width: 4, height: 4 },
            images: vec![img],
            views: Vec::new(),
            acquire_semaphores: vec![Mutex::new(BinarySemSlot::new(acq_sem))],
            present_semaphores: vec![Mutex::new(BinarySemSlot::new(pres_sem))],
            image_layouts: Mutex::new(vec![vk::ImageLayout::UNDEFINED]),
            last_used_serial: AtomicU64::new(0),
            has_presented: AtomicBool::new(false),
            presented_images_mask: AtomicU32::new(0),
            allows_preserving: plan.allows_preserving,
            needs_recreate: AtomicBool::new(false),
            defer_retire: AtomicBool::new(false),
            surface_handle: Arc::clone(&handle),
        });
        let sc = VulkanSwapchain {
            generation: Arc::clone(&generation),
            presents_rects_supported: has_incremental_present,
            retired: AtomicBool::new(false),
            op_lock: Mutex::new(()),
            state: Mutex::new(SwapchainState {
                next_acquire_index: 0,
                next_acquire_timeout: None,
                present_rects: PresentRects::new(has_incremental_present, generation.extent),
                present_timing: super::PresentTimingState::new(false),
            }),
        };
        let exp_surf = exports::Surface::new(VulkanSurface::new_for_test(Arc::clone(&shared.instance), handle), None);
        *lock_unpoison(&exp_surf.inner.bound_device) = Some((device.0.clone(), cfg.usage, Arc::clone(&vf)));
        let surf_gen = exp_surf.inner.swapchain_gen.load(Ordering::Acquire);

        let st_pres = VulkanSurfaceTexture {
            generation: Arc::clone(&generation),
            index: 0,
            acquire_sem_idx: 0,
            suboptimal: false,
            image_preserved: false,
            submit_failed: false,
            acquire_consumed: true,
            present_signaled: true,
            presented: false,
        };
        assert!(matches!(sc.present_with(&queue.0, st_pres, |_| Ok(false)), Ok(SurfaceStatus::Good)));
        let preserved = take_presented_image(&generation.presented_images_mask, 0, generation.allows_preserving);
        generation.set_image_layout(0, acquired_image_layout(preserved));
        assert_eq!(preserved, want);
        assert_eq!(
            generation.image_layout(0),
            if want { vk::ImageLayout::PRESENT_SRC_KHR } else { vk::ImageLayout::UNDEFINED },
        );
        let st_acq = VulkanSurfaceTexture {
            generation: Arc::clone(&generation),
            index: 0,
            acquire_sem_idx: 0,
            suboptimal: false,
            image_preserved: preserved,
            submit_failed: false,
            acquire_consumed: true,
            present_signaled: false,
            presented: true,
        };
        let exports::CurrentSurfaceTexture::Success(frame) =
            exp_surf.finish_acquired_texture(surf_gen, device.0.clone(), cfg.usage, Arc::clone(&vf), st_acq)
        else {
            panic!("expected Success");
        };
        assert_eq!(frame.swapchain_image_info(), want.then_some((0, true)));
        drop(frame);
        drop(exp_surf);
        drop(sc);
        drop(generation);
    }
    device.poll(PollType::wait_indefinitely()).expect("poll cleanup");
    drop(backing);
}
