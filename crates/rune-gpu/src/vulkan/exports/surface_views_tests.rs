use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use core::time::Duration;
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread;

use crate::types::{
    CommandEncoderDescriptor, DeviceDescriptor, ErrorFilter, Extent3d, InstanceDescriptor,
    PollType, RequestAdapterOptions, TextureDimension, TextureFormat, TextureUsages,
    TextureViewDescriptor,
};
use crate::vulkan::device::VulkanDeviceShared;
use crate::vulkan::exports::resources::Texture;
use crate::vulkan::exports::{self, TextureDescriptor};
use crate::vulkan::surface::{VulkanSurface, VulkanSurfaceHandle};
use crate::vulkan::swapchain::{SwapchainGeneration, VulkanSurfaceTexture};
use crate::vulkan::sync::VulkanSync;
use crate::vulkan::{VulkanError, lock_unpoison, state_for_layout, vk_ffi as vk};

use super::super::{Surface, SurfaceTexture, peek_matching_active_surfaces};
use super::{MAX_CACHED_VIEWS_PER_IMAGE, insert_view, new_swapchain_texture};

fn try_open_device() -> Option<(exports::Device, exports::Queue)> {
    let instance = exports::Instance::new(InstanceDescriptor::new_without_display_handle());
    let adapter = rune_core::task::block_on(
        instance.request_adapter(&RequestAdapterOptions::default()),
    )
    .ok()?;
    rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default())).ok()
}

fn make_generation(
    shared: &Arc<VulkanDeviceShared>,
    images: Vec<vk::Image>,
    format: TextureFormat,
    raw_surface: u64,
) -> Arc<SwapchainGeneration> {
    let count = images.len();
    let surface_handle = Arc::new(VulkanSurfaceHandle::new_for_test(
        vk::SurfaceKHR::from_raw(raw_surface),
        |_| {},
    ));
    Arc::new(SwapchainGeneration {
        device: Arc::clone(shared),
        raw: vk::SwapchainKHR::null(),
        format,
        extent: vk::Extent2D { width: 4, height: 4 },
        images,
        views: Vec::new(),
        acquire_semaphores: Vec::new(),
        present_semaphores: Vec::new(),
        image_layouts: Mutex::new(vec![vk::ImageLayout::UNDEFINED; count]),
        last_used_serial: AtomicU64::new(0),
        has_presented: AtomicBool::new(false),
        presented_images_mask: AtomicU32::new(0),
        allows_preserving: true,
        needs_recreate: AtomicBool::new(false),
        defer_retire: AtomicBool::new(false),
        surface_handle,
    })
}

fn acquire_test_frame(
    exp_surf: &Surface<'_>,
    device: &exports::Device,
    generation: &Arc<SwapchainGeneration>,
    index: u32,
    raw_image: vk::Image,
    usage: TextureUsages,
    view_formats: &Arc<[TextureFormat]>,
    init_layout: vk::ImageLayout,
    cacheable: bool,
    present_signaled: bool,
    presented: bool,
) -> (SurfaceTexture, Arc<AtomicBool>) {
    let frame_live = Arc::new(AtomicBool::new(true));
    let ext = Extent3d {
        width: generation.extent.width,
        height: generation.extent.height,
        depth_or_array_layers: 1,
    };
    let tex = new_swapchain_texture(
        &device.0,
        generation,
        raw_image,
        generation.format,
        ext,
        usage,
        Arc::clone(view_formats),
        init_layout,
        &frame_live,
    );
    let st = VulkanSurfaceTexture {
        generation: Arc::clone(generation),
        index,
        acquire_sem_idx: 0,
        suboptimal: false,
        image_preserved: false,
        submit_failed: false,
        acquire_consumed: true,
        present_signaled,
        presented,
    };
    let raw = Arc::new(Mutex::new(Some(st)));
    let prev = lock_unpoison(&exp_surf.inner.live_frame)
        .replace((Arc::clone(&raw), Arc::clone(&frame_live)));
    drop(prev);
    lock_unpoison(&device.0.shared.active_surfaces).insert(raw_image, Arc::clone(&raw));
    let swapchain_gen = exp_surf.inner.swapchain_gen.load(Ordering::Acquire);
    let cache_slot = (cacheable && (index as usize) < generation.images.len()).then_some(index);
    let frame = SurfaceTexture {
        texture: Texture::valid(tex),
        suboptimal: false,
        inner: Arc::clone(&exp_surf.inner),
        swapchain_gen,
        cache_slot,
        image_info: None,
        device: device.0.clone(),
        hub: Arc::clone(&device.0.shared.error_hub),
        raw,
        frame_live: Some(Arc::clone(&frame_live)),
    };
    (frame, frame_live)
}

#[test]
fn stale_texture_and_cb_stay_invalid_after_reacquire_while_view_id_reuses() {
    let Some((device, queue)) = try_open_device() else { return };
    let shared = &device.0.shared;
    let base_views = shared.counters.texture_views.load(Ordering::Relaxed);
    let fmt = TextureFormat::Rgba8Unorm;
    let alias = TextureFormat::Rgba8UnormSrgb;
    let usage = TextureUsages::RENDER_ATTACHMENT | TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST;
    let ext = Extent3d { width: 4, height: 4, depth_or_array_layers: 1 };
    let vf: Arc<[TextureFormat]> = Arc::from([alias].as_slice());

    let backing = device.create_texture(&TextureDescriptor {
        label: Some("swapchain_view_cache_backing"),
        size: ext,
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: fmt,
        usage,
        view_formats: &[alias],
    });
    let img = backing.raw_vulkan().expect("backing").raw();
    let gen1 = make_generation(shared, vec![img], fmt, 0x6A01);
    let weak_gen1 = Arc::downgrade(&gen1);
    let exp_surf = Surface::new(
        VulkanSurface::new_for_test(Arc::clone(&shared.instance), Arc::clone(&gen1.surface_handle)),
        None,
    );
    *lock_unpoison(&exp_surf.inner.bound_device) = Some((device.0.clone(), usage, Arc::clone(&vf)));

    let (frame_a, live_a) = acquire_test_frame(
        &exp_surf, &device, &gen1, 0, img, usage, &vf, vk::ImageLayout::UNDEFINED, true, true, true,
    );
    let stale_tex = frame_a.texture.clone();
    let v_none = frame_a.cached_view(None);
    let v_same = frame_a.cached_view(Some(fmt));
    let v_alias = frame_a.cached_view(Some(alias));
    let raw_none = v_none.raw.as_ref().expect("native view");
    let raw_same = v_same.raw.as_ref().expect("same-format view");
    let raw_alias = v_alias.raw.as_ref().expect("alias view");
    let view_id_a = raw_none.id();
    let raw_handle_a = raw_none.raw();
    assert!(Arc::ptr_eq(&raw_none.inner, &raw_same.inner));
    assert_ne!(raw_none.id(), raw_alias.id());
    assert_eq!(v_none.texture(), &frame_a.texture);
    assert_eq!(shared.counters.texture_views.load(Ordering::Relaxed), base_views + 2);
    let weak_owner = Arc::downgrade(&raw_none.inner);

    // Record unsubmitted command buffers referencing frame A's texture before presenting.
    let src_buf = device.create_buffer(&crate::types::BufferDescriptor {
        label: Some("stale_src"),
        size: 256,
        usage: crate::types::BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    let dst_buf = device.create_buffer(&crate::types::BufferDescriptor {
        label: Some("valid_dst"),
        size: 256,
        usage: crate::types::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let record_copy = |tex: &Texture| {
        let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
        enc.copy_buffer_to_texture(
            crate::types::TexelCopyBufferInfo {
                buffer: &src_buf,
                layout: crate::types::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(256),
                    rows_per_image: Some(1),
                },
            },
            crate::types::TexelCopyTextureInfo {
                texture: tex,
                mip_level: 0,
                origin: crate::types::Origin3d::ZERO,
                aspect: crate::types::TextureAspect::All,
            },
            Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
        );
        enc.finish()
    };
    let stale_cb = record_copy(&stale_tex).raw.expect("stale cb");
    let stale_alone = record_copy(&stale_tex);
    let stale_mixed_a = record_copy(&stale_tex);
    let stale_mixed_b = record_copy(&stale_tex);

    lock_unpoison(&stale_tex.raw_vulkan().expect("raw").inner.subresource_states)[0] =
        state_for_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL);
    drop((v_none, v_same, v_alias));
    frame_a.present();
    assert!(!live_a.load(Ordering::Acquire));

    // Re-acquire image 0 as frame B: stale frame A stays permanently invalid while view_id reuses.
    let (frame_b, live_b) = acquire_test_frame(
        &exp_surf, &device, &gen1, 0, img, usage, &vf, vk::ImageLayout::PRESENT_SRC_KHR, true, true,
        true,
    );
    assert!(!live_a.load(Ordering::Acquire), "stale frame_live must stay false across re-acquire");
    assert!(live_b.load(Ordering::Acquire));
    assert!(!Arc::ptr_eq(&live_a, &live_b));
    assert_ne!(stale_tex, frame_b.texture);
    assert!(matches!(
        stale_tex.raw_vulkan().expect("raw").create_view(&TextureViewDescriptor::default()),
        Err(VulkanError::InvalidArgument(_))
    ));
    assert!(
        peek_matching_active_surfaces(&shared.active_surfaces, &[stale_cb]).is_empty(),
        "stale unsubmitted CB from frame A must not match frame B's active surface slot"
    );
    // Reject stale CBs before `vkQueueSubmit` both alone and in mixed batches (without poisoning frame B).
    let serial_before = shared.sync.last_submitted_serial();
    let scope_alone = device.push_error_scope(ErrorFilter::Validation);
    assert_eq!(queue.submit([stale_alone]).index, 0);
    assert!(rune_core::task::block_on(scope_alone.pop()).is_some());
    assert_eq!(shared.sync.last_submitted_serial(), serial_before);
    let mut valid_enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    valid_enc.copy_buffer_to_buffer(&src_buf, 0, &dst_buf, 0, 16);
    let scope_mixed_a = device.push_error_scope(ErrorFilter::Validation);
    assert_eq!(queue.submit([stale_mixed_a, valid_enc.finish()]).index, 0);
    assert!(rune_core::task::block_on(scope_mixed_a.pop()).is_some());
    assert_eq!(shared.sync.last_submitted_serial(), serial_before);
    let scope_mixed_b = device.push_error_scope(ErrorFilter::Validation);
    assert_eq!(queue.submit([record_copy(&frame_b.texture), stale_mixed_b]).index, 0);
    assert!(rune_core::task::block_on(scope_mixed_b.pop()).is_some());
    assert_eq!(shared.sync.last_submitted_serial(), serial_before);
    assert!(lock_unpoison(&frame_b.raw).as_ref().is_some_and(|st| !st.submit_failed));

    let raw_tex_b = frame_b.texture.raw_vulkan().expect("raw_b");
    assert_eq!(raw_tex_b.committed_layout(0, 0), vk::ImageLayout::PRESENT_SRC_KHR);
    let v_hit = frame_b.cached_view(None);
    let raw_hit = v_hit.raw.as_ref().expect("hit");
    assert_eq!((raw_hit.id(), raw_hit.raw()), (view_id_a, raw_handle_a));
    assert_eq!(v_hit.texture(), &frame_b.texture);
    assert!(Arc::ptr_eq(&raw_hit.texture().expect("backing").inner, &raw_tex_b.inner));
    assert_eq!(shared.counters.texture_views.load(Ordering::Relaxed), base_views + 2);

    // Serial updates on the per-acquisition alias propagate to the cached root owner.
    raw_hit.inner.mark_used(7);
    assert_eq!(weak_owner.upgrade().expect("owner").last_used_serial.load(Ordering::Acquire), 7);
    raw_hit.inner.last_used_serial.store(9, Ordering::Release);
    drop(v_hit);
    assert_eq!(weak_owner.upgrade().expect("owner").last_used_serial.load(Ordering::Acquire), 9);
    // Reset to 0 before unconfigure since no real GPU submission produced serial 9.
    weak_owner.upgrade().expect("owner").last_used_serial.store(0, Ordering::Release);
    raw_tex_b.inner.last_used_serial.store(0, Ordering::Release);
    stale_tex.raw_vulkan().expect("raw").inner.last_used_serial.store(0, Ordering::Release);
    gen1.last_used_serial.store(0, Ordering::Release);

    // Invalid format aliases are reported and never cached.
    let scope = device.push_error_scope(ErrorFilter::Validation);
    let bad = frame_b.cached_view(Some(TextureFormat::Bgra8Unorm));
    assert!(bad.raw.is_none());
    assert!(rune_core::task::block_on(scope.pop()).is_some());
    assert_eq!(shared.counters.texture_views.load(Ordering::Relaxed), base_views + 2);
    drop(bad);
    frame_b.present();

    exp_surf.unconfigure();
    assert!(lock_unpoison(&exp_surf.inner.cached_views).is_none());
    assert!(weak_owner.upgrade().is_none());
    drop((stale_tex, gen1, exp_surf, src_buf, dst_buf));
    assert!(weak_gen1.upgrade().is_none());
    device.poll(PollType::wait_indefinitely()).expect("poll cleanup");
    assert_eq!(shared.counters.texture_views.load(Ordering::Relaxed), base_views);
    drop(backing);
}

#[test]
fn double_release_frame_and_drop_after_reacquire_leave_successor_live() {
    let Some((device, _queue)) = try_open_device() else { return };
    let shared = &device.0.shared;
    let fmt = TextureFormat::Rgba8Unorm;
    let usage = TextureUsages::RENDER_ATTACHMENT;
    let ext = Extent3d { width: 4, height: 4, depth_or_array_layers: 1 };
    let vf: Arc<[TextureFormat]> = Arc::from(&[] as &[TextureFormat]);

    let backing = device.create_texture(&TextureDescriptor {
        label: Some("double_release_backing"),
        size: ext,
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: fmt,
        usage,
        view_formats: &[],
    });
    let img = backing.raw_vulkan().expect("backing").raw();
    let gen1 = make_generation(shared, vec![img], fmt, 0x6A04);
    let exp_surf = Surface::new(
        VulkanSurface::new_for_test(Arc::clone(&shared.instance), Arc::clone(&gen1.surface_handle)),
        None,
    );

    let (mut frame_a, live_a) = acquire_test_frame(
        &exp_surf, &device, &gen1, 0, img, usage, &vf, vk::ImageLayout::UNDEFINED, true, true, true,
    );
    assert!(frame_a.cached_view(None).raw.is_some());
    // Simulate `present()` calling `release_frame()` before `frame_a`'s `Drop` executes.
    let taken_a = frame_a.release_frame();
    assert!(taken_a.is_some() && !live_a.load(Ordering::Acquire) && frame_a.frame_live.is_none());
    drop(taken_a);

    // Another thread immediately re-acquires image 0 as frame B before frame A drops.
    let (frame_b, live_b) = acquire_test_frame(
        &exp_surf, &device, &gen1, 0, img, usage, &vf, vk::ImageLayout::UNDEFINED, true, true, true,
    );
    assert!(frame_a.release_frame().is_none());
    drop(frame_a);

    assert!(live_b.load(Ordering::Acquire), "successor frame_live must remain true");
    assert!(lock_unpoison(&exp_surf.inner.live_frame).is_some());
    assert!(lock_unpoison(&shared.active_surfaces).contains_key(&img));
    assert!(lock_unpoison(&exp_surf.inner.cached_views).is_some());
    assert!(frame_b.texture.create_view(&TextureViewDescriptor::default()).raw.is_some());
    frame_b.present();
    drop((gen1, exp_surf));
    device.poll(PollType::wait_indefinitely()).expect("poll cleanup");
    drop(backing);
}

#[test]
fn swapchain_view_cache_invalidates_on_discard_gen_swap_and_bounds_entries() {
    let Some((device, _queue)) = try_open_device() else { return };
    let shared = &device.0.shared;
    let fmt = TextureFormat::Rgba8Unorm;
    let usage = TextureUsages::RENDER_ATTACHMENT;
    let ext = Extent3d { width: 4, height: 4, depth_or_array_layers: 1 };
    let vf: Arc<[TextureFormat]> = Arc::from(&[] as &[TextureFormat]);

    let backing = device.create_texture(&TextureDescriptor {
        label: Some("swapchain_view_cache_backing_2"),
        size: ext,
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: fmt,
        usage,
        view_formats: &[],
    });
    let img = backing.raw_vulkan().expect("backing").raw();
    let gen_a = make_generation(shared, vec![img], fmt, 0x6A02);
    let weak_a = Arc::downgrade(&gen_a);
    let gen_b = make_generation(shared, vec![img], fmt, 0x6A03);
    let exp_surf = Surface::new(
        VulkanSurface::new_for_test(Arc::clone(&shared.instance), Arc::clone(&gen_a.surface_handle)),
        None,
    );

    // Uncacheable (unconfigured) and out-of-range frames leave the cache empty.
    let (uncached, _) = acquire_test_frame(
        &exp_surf, &device, &gen_a, 0, img, usage, &vf, vk::ImageLayout::UNDEFINED, false, true,
        true,
    );
    assert!(uncached.cached_view(None).raw.is_some());
    uncached.present();
    let (oob, _) = acquire_test_frame(
        &exp_surf, &device, &gen_a, 3, img, usage, &vf, vk::ImageLayout::UNDEFINED, true, true, true,
    );
    assert!(oob.cached_view(None).raw.is_some());
    oob.present();
    assert!(lock_unpoison(&exp_surf.inner.cached_views).is_none());

    // Generation swap retires the previous cache outside the mutex.
    let (frame_a, _) = acquire_test_frame(
        &exp_surf, &device, &gen_a, 0, img, usage, &vf, vk::ImageLayout::UNDEFINED, true, true, true,
    );
    assert!(frame_a.cached_view(None).raw.is_some());
    frame_a.present();
    drop(gen_a);
    assert!(weak_a.upgrade().is_some());

    let (frame_b, live_b) = acquire_test_frame(
        &exp_surf, &device, &gen_b, 0, img, usage, &vf, vk::ImageLayout::UNDEFINED, true, false,
        false,
    );
    let sample_view = frame_b.cached_view(None);
    assert!(sample_view.raw.is_some());
    assert!(weak_a.upgrade().is_none(), "generation swap must retire previous generation cache");

    // Per-image view list stays bounded and returns evicted views to drop outside the mutex.
    let raw_b = frame_b.texture.raw_vulkan().expect("raw_b");
    let owner_b = Arc::clone(&sample_view.raw.as_ref().expect("sample").inner);
    let gen_num = exp_surf.inner.swapchain_gen.load(Ordering::Acquire);
    let keys = [
        Some(TextureFormat::Rgba8UnormSrgb),
        Some(TextureFormat::Bgra8Unorm),
        Some(TextureFormat::Bgra8UnormSrgb),
        Some(TextureFormat::Rgba16Float),
    ];
    let mut saw_eviction = false;
    for key in keys {
        let (_, retired, evicted) = insert_view(
            &exp_surf.inner.cached_views, &live_b, &exp_surf.inner.swapchain_gen,
            gen_num, &gen_b, 0, raw_b, key, Arc::clone(&owner_b),
        );
        assert!(retired.is_none());
        if evicted.is_some() {
            saw_eviction = true;
            drop(evicted);
        }
    }
    assert!(saw_eviction);
    assert_eq!(
        lock_unpoison(&exp_surf.inner.cached_views).as_ref().map(|c| c.slots[0].len()),
        Some(MAX_CACHED_VIEWS_PER_IMAGE)
    );

    // Unpresented drop clears the matching generation's cache, and stale inserts stay rejected.
    let stale_tex = frame_b.texture.clone();
    drop(frame_b);
    assert!(lock_unpoison(&exp_surf.inner.cached_views).is_none());
    let (winner, retired, evicted) = insert_view(
        &exp_surf.inner.cached_views, &live_b, &exp_surf.inner.swapchain_gen,
        gen_num, &gen_b, 0, stale_tex.raw_vulkan().expect("raw"), None, owner_b,
    );
    assert!(winner.is_none() && retired.is_none() && evicted.is_some());
    assert!(lock_unpoison(&exp_surf.inner.cached_views).is_none());

    drop((evicted, sample_view, stale_tex, live_b, gen_b, exp_surf));
    device.poll(PollType::wait_indefinitely()).expect("poll cleanup");
    drop(backing);
}

#[test]
fn concurrent_flush_waits_for_mid_flight_image_view_destroy() {
    struct ReleaseOnDrop<'a>(&'a (Mutex<bool>, Condvar));
    impl Drop for ReleaseOnDrop<'_> {
        fn drop(&mut self) {
            let (lock, cv) = self.0;
            *lock_unpoison(lock) = true;
            cv.notify_all();
        }
    }

    let sync = VulkanSync::new_fence_ring();
    let release = (Mutex::new(false), Condvar::new());
    let (entered_tx, entered_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();
    let log = Mutex::new(Vec::<u8>::new());
    let fb = vk::Framebuffer::from_raw(901);
    let iv = vk::ImageView::from_raw(902);
    assert!(sync.enqueue_framebuffer_retire(0, fb, || false));

    let (sync_ref, release_ref, log_ref) = (&sync, &release, &log);
    let (entered, wait_res) = thread::scope(|s| {
        let release_guard = ReleaseOnDrop(release_ref);
        s.spawn(move || {
            sync_ref.retire_image_view_at_with(
                0,
                iv,
                || false,
                |_| lock_unpoison(log_ref).push(1),
                |_| {
                    entered_tx.send(()).ok();
                    let (lock, cv) = release_ref;
                    let mut ready = lock_unpoison(lock);
                    while !*ready {
                        ready = cv.wait(ready).unwrap_or_else(|e| e.into_inner());
                    }
                    lock_unpoison(log_ref).push(2);
                },
            );
        });
        let entered = entered_rx.recv().is_ok();
        s.spawn(move || {
            sync_ref.flush_image_views_with(Some(0), || false, |_| {}, |_| {});
            lock_unpoison(log_ref).push(3);
            done_tx.send(()).ok();
        });
        let wait_res = done_rx.recv_timeout(Duration::from_millis(50));
        drop(release_guard);
        (entered, wait_res)
    });

    assert!(entered);
    assert!(matches!(wait_res, Err(mpsc::RecvTimeoutError::Timeout)));
    assert_eq!(*lock_unpoison(&log), vec![1, 2, 3]);

    // Hardware-loss flush (`None`, `is_lost = true`) drains uncompleted framebuffers before views.
    let fb_lost = vk::Framebuffer::from_raw(903);
    let iv_lost = vk::ImageView::from_raw(904);
    assert!(!sync.enqueue_framebuffer_retire(42, fb_lost, || false));
    sync.retire_image_view_at_with(42, iv_lost, || false, |_| panic!("early"), |_| panic!("early"));
    let lost_log = Mutex::new(Vec::<u8>::new());
    sync.flush_image_views_with(None, || true, |_| lock_unpoison(&lost_log).push(1), |_| lock_unpoison(&lost_log).push(2));
    assert_eq!(*lock_unpoison(&lost_log), vec![1, 2]);
}

#[test]
fn swapchain_view_cache_clears_on_surface_drop_without_unconfigure() {
    let Some((device, _queue)) = try_open_device() else { return };
    let shared = &device.0.shared;
    let base_views = shared.counters.texture_views.load(Ordering::Relaxed);
    let fmt = TextureFormat::Rgba8Unorm;
    let usage = TextureUsages::RENDER_ATTACHMENT;
    let ext = Extent3d { width: 4, height: 4, depth_or_array_layers: 1 };
    let vf: Arc<[TextureFormat]> = Arc::from(&[] as &[TextureFormat]);

    let backing = device.create_texture(&TextureDescriptor {
        label: Some("swapchain_view_cache_drop_backing"),
        size: ext,
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: fmt,
        usage,
        view_formats: &[],
    });
    let img = backing.raw_vulkan().expect("backing").raw();
    let gen1 = make_generation(shared, vec![img], fmt, 0x6A04);
    let weak_gen1 = Arc::downgrade(&gen1);
    let exp_surf = Surface::new(
        VulkanSurface::new_for_test(Arc::clone(&shared.instance), Arc::clone(&gen1.surface_handle)),
        None,
    );
    *lock_unpoison(&exp_surf.inner.bound_device) = Some((device.0.clone(), usage, Arc::clone(&vf)));
    let inner = Arc::clone(&exp_surf.inner);

    let (frame, _) = acquire_test_frame(
        &exp_surf, &device, &gen1, 0, img, usage, &vf, vk::ImageLayout::UNDEFINED, true, true, true,
    );
    let view = frame.cached_view(None);
    let weak_owner = Arc::downgrade(&view.raw.as_ref().expect("native view").inner);
    assert_eq!(shared.counters.texture_views.load(Ordering::Relaxed), base_views + 1);
    drop(view);
    frame.present();
    drop(gen1);
    assert!(weak_owner.upgrade().is_some(), "cached view stays alive across present");
    assert!(weak_gen1.upgrade().is_some(), "cache retains its swapchain generation while live");

    // Dropping `Surface` directly (as Android surface detach/drop does) must retire cached views
    // immediately even without a prior `unconfigure()` and while another `SurfaceInner` ref lives.
    drop(exp_surf);
    assert!(lock_unpoison(&inner.cached_views).is_none());
    assert!(weak_owner.upgrade().is_none());
    assert!(weak_gen1.upgrade().is_none());
    drop(inner);

    device.poll(PollType::wait_indefinitely()).expect("poll cleanup");
    assert_eq!(shared.counters.texture_views.load(Ordering::Relaxed), base_views);
    drop(backing);
}
