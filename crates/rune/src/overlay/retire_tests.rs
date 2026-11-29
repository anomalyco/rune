//! Overlay wiring of non-blocking GPU retirement (`window::retire`): drop, hidden images and park.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::overlay::{AppSpec, Overlay, OverlaySpec};
use crate::render::{OFFSCREEN_FORMAT, Offscreen, Renderer};
use crate::window::retire::tests::BusyGpu;
use crate::{Cx, El, Pixels};

#[test]
fn drop_overlay_core_polls_shared_device_without_blocking() {
    fn view(_: &(), _: &mut Cx<()>) -> El { crate::el().size(16.0, 16.0) }
    let app = AppSpec::new("drop-poll", (16.0, 16.0), || (), view);
    let make = || Overlay::new(OverlaySpec::new("drop-poll", app.size, view).options(Default::default()), (), &app).0;

    let Some(mut busy) = BusyGpu::try_new() else { return };
    busy.drain();

    // Idle shared device: Drop drops the renderer then polls non-blockingly so queued work retires.
    let mut overlay = make();
    overlay.core.gpu = Some(busy.gpu.clone());
    overlay.core.renderer = Some(Renderer::new(&busy.gpu.device, OFFSCREEN_FORMAT));
    // Flush any mapped_at_creation buffer uploads queued by Renderer::new so the queue is truly idle.
    busy.gpu.queue.submit(std::iter::empty());
    busy.drain();
    let polled = Arc::new(AtomicBool::new(false));
    let flag = polled.clone();
    busy.gpu.queue.on_submitted_work_done(move || flag.store(true, Ordering::Release));
    assert!(!polled.load(Ordering::Acquire), "callback waits for a device poll");
    drop(overlay);
    assert!(polled.load(Ordering::Acquire), "Drop for OverlayCore must poll a shared device after dropping its renderer");

    // Busy shared device: Drop returns without waiting for in-flight work.
    let mut overlapped = false;
    for &planned in busy.attempts() {
        let mut overlay = make();
        overlay.core.gpu = Some(busy.gpu.clone());
        overlay.core.renderer = Some(Renderer::new(&busy.gpu.device, OFFSCREEN_FORMAT));
        let started = crate::time::now();
        let (chunks, sibling_done) = busy.submit_busy(planned);
        drop(overlay);
        assert!(!busy.gpu.is_lost());
        if !sibling_done.load(Ordering::Acquire) {
            overlapped = true;
            busy.drain();
            break;
        }
        busy.per_chunk = busy.per_chunk.min(started.elapsed() / chunks.max(1));
    }
    if !overlapped {
        busy.drain();
        assert!(!busy.async_window, "Drop for OverlayCore must not wait for in-flight work on a shared GPU");
        eprintln!(
            "note: software adapter ({}) could not keep queued work in flight; skipping busy-overlap assertion",
            busy.gpu.adapter.get_info().name,
        );
    }
}

#[test]
fn drop_hidden_images_and_park_do_not_block_on_busy_shared_gpu_and_retire_on_later_turn() {
    fn view(px: &Option<Pixels>, _: &mut Cx<Option<Pixels>>) -> El {
        let mut root = crate::el().size(16.0, 16.0);
        if let Some(px) = px { root = root.child(crate::el().key("shot").size(4.0, 4.0).pixels(px)); }
        root
    }
    let app = AppSpec::new("busy-hide", (16.0, 16.0), || None::<Pixels>, view);
    let Some(mut busy) = BusyGpu::try_new() else { return };

    // 1. drop_hidden_images on a busy shared device returns immediately and retires on later wake_due.
    let mut overlapped = false;
    for &planned in busy.attempts() {
        let px = Pixels::new();
        px.set(4, 4, [200, 40, 20, 255].repeat(16));
        let weak_px = Arc::downgrade(&px.source);
        let (mut overlay, _) = Overlay::new(OverlaySpec::new("busy-hide", app.size, view).options(Default::default()), Some(px), &app);
        overlay.core.gpu = Some(busy.gpu.clone());
        overlay.core.renderer = Some(Renderer::new(&busy.gpu.device, OFFSCREEN_FORMAT));
        let target = Offscreen::new(&busy.gpu.device, 16, 16);
        busy.drain();
        #[cfg(feature = "test-gpu-counters")]
        let base_textures = busy.gpu.device.get_internal_counters().hal.textures.read();
        overlay.rt.frame(0.0);
        let mut enc = busy.gpu.device.create_command_encoder(&Default::default());
        overlay.render_offscreen(&busy.gpu, &mut enc, &target.view, OFFSCREEN_FORMAT, (16, 16), 0.0);
        overlay.core.renderer.as_mut().unwrap().submit(&busy.gpu.queue, enc);
        let frame_done = Arc::new(AtomicBool::new(false));
        let ff = frame_done.clone();
        busy.gpu.queue.on_submitted_work_done(move || ff.store(true, Ordering::Release));
        assert!(overlay.core.renderer.as_ref().unwrap().has_images());
        #[cfg(feature = "test-gpu-counters")]
        assert!(busy.gpu.device.get_internal_counters().hal.textures.read() > base_textures);

        let started = crate::time::now();
        let (chunks, sibling_done) = busy.submit_busy(planned);
        overlay.drop_hidden_images();
        overlay.rt.state = None;
        assert!(!busy.gpu.is_lost());
        assert!(overlay.rt.images.pages.is_empty());
        assert!(!overlay.core.renderer.as_ref().unwrap().has_images());
        assert!(weak_px.upgrade().is_none(), "tree no longer pins Pixels after hide");
        if !sibling_done.load(Ordering::Acquire) {
            assert!(overlay.wake_deadline().is_some(), "busy shared GPU schedules deferred retirement");
            let wait = crate::time::now();
            while let Some(due) = overlay.wake_deadline() {
                assert!(wait.elapsed() < Duration::from_secs(5), "deferred retirement did not finish");
                std::thread::sleep(Duration::from_millis(2));
                overlay.wake_due(due);
            }
            assert!(frame_done.load(Ordering::Acquire), "overlay frame submission retired via wake_due");
            assert!(sibling_done.load(Ordering::Acquire), "shared queue retired via wake_due");
            #[cfg(feature = "test-gpu-counters")]
            assert_eq!(busy.gpu.device.get_internal_counters().hal.textures.read(), base_textures,
                "GPU image texture freed once in-flight work completes");
            overlapped = true;
            break;
        }
        if !busy.async_window {
            busy.drain();
            assert!(overlay.wake_deadline().is_none(), "drained queue leaves no pending retirement");
            assert!(frame_done.load(Ordering::Acquire), "overlay frame submission retired");
            assert!(sibling_done.load(Ordering::Acquire), "shared queue retired");
            #[cfg(feature = "test-gpu-counters")]
            assert_eq!(busy.gpu.device.get_internal_counters().hal.textures.read(), base_textures,
                "GPU image texture freed once work completes");
            break;
        }
        busy.per_chunk = busy.per_chunk.min(started.elapsed() / chunks.max(1));
    }
    if !overlapped {
        assert!(!busy.async_window, "drop_hidden_images must not wait for in-flight work on a shared GPU");
        eprintln!(
            "note: software adapter ({}) could not keep queued work in flight; skipping drop_hidden_images overlap assertion",
            busy.gpu.adapter.get_info().name,
        );
    }

    // 2. park (with renderer, and without renderer) on a busy shared device returns immediately
    //    without pinning the shared Arc<Gpu>, and retires on later wake_due.
    for with_renderer in [true, false] {
        let mut overlapped = false;
        for &planned in busy.attempts() {
            busy.drain();
            #[cfg(feature = "test-gpu-counters")]
            let base_textures = busy.gpu.device.get_internal_counters().hal.textures.read();
            let spec = OverlaySpec::new("busy-park", app.size, view).options(Default::default()).release_gpu_when_hidden();
            let (mut overlay, _) = Overlay::new(spec, None, &app);
            overlay.core.gpu = Some(busy.gpu.clone());
            if with_renderer {
                overlay.core.renderer = Some(Renderer::new(&busy.gpu.device, OFFSCREEN_FORMAT));
            }
            let started = crate::time::now();
            let (chunks, sibling_done) = busy.submit_busy(planned);
            overlay.core.park();
            assert!(!busy.gpu.is_lost());
            assert!(overlay.core.gpu.is_none());
            assert!(overlay.core.renderer.is_none());
            assert_eq!(Arc::strong_count(&busy.gpu), 1, "park releases strong Arc<Gpu> even while retire is pending");
            if !sibling_done.load(Ordering::Acquire) {
                assert!(overlay.wake_deadline().is_some(), "busy park schedules deferred retirement");
                let wait = crate::time::now();
                while let Some(due) = overlay.wake_deadline() {
                    assert!(wait.elapsed() < Duration::from_secs(5), "deferred park retirement did not finish");
                    std::thread::sleep(Duration::from_millis(2));
                    overlay.wake_due(due);
                }
                assert!(sibling_done.load(Ordering::Acquire), "park retired shared queue via wake_due");
                #[cfg(feature = "test-gpu-counters")]
                assert_eq!(busy.gpu.device.get_internal_counters().hal.textures.read(), base_textures,
                    "parked renderer textures freed once in-flight work completes");
                overlapped = true;
                break;
            }
            if !busy.async_window {
                busy.drain();
                assert!(overlay.wake_deadline().is_none(), "drained park leaves no pending retirement");
                assert!(sibling_done.load(Ordering::Acquire), "shared queue retired");
                #[cfg(feature = "test-gpu-counters")]
                assert_eq!(busy.gpu.device.get_internal_counters().hal.textures.read(), base_textures,
                    "parked renderer textures freed once work completes");
                break;
            }
            busy.per_chunk = busy.per_chunk.min(started.elapsed() / chunks.max(1));
        }
        if !overlapped {
            assert!(!busy.async_window, "park (with_renderer={with_renderer}) must not wait for in-flight work on a shared GPU");
            eprintln!(
                "note: software adapter ({}) could not keep queued work in flight; skipping park overlap assertion (with_renderer={with_renderer})",
                busy.gpu.adapter.get_info().name,
            );
        }
    }
}