#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
use std::sync::Arc;
use std::time::Duration;

use super::presence::Presence;
use super::{AppSpec, Overlay, OverlaySpec};
use crate::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer};
use crate::window::Rest;
use crate::window::rest::{PRESSED_AFTER, REST_AFTER};
use crate::{Color, Cx, El, Spring, SpringPair, Transition, el, text};

struct SwapState {
    flips: usize,
}

fn swap_view(s: &SwapState, _: &mut Cx<SwapState>) -> El {
    let i = s.flips % 2;
    let fade = Spring::new(0.16, 0.0);
    el().size(440.0, 208.0)
        .child(
            el().absolute(20.0, 0.0)
                .size(400.0, 184.0)
                .radius(16.0)
                .fill(Color::BLACK.alpha(0.9)),
        )
        .child(
            el().key(format!("panel-{i}"))
                .absolute(20.0, 0.0)
                .size(400.0, 184.0)
                .transition(Transition::opacity().springs(SpringPair::new(fade, fade)))
                .child(
                    el().absolute(24.0, 36.0)
                        .size(352.0, 120.0)
                        .radius(12.0)
                        .fill(Color::WHITE.alpha(if i == 0 { 0.12 } else { 0.22 }))
                        .child(
                            text(if i == 0 { "Panel Zero" } else { "Panel One" })
                                .color(Color::WHITE),
                        ),
                ),
        )
}

#[test]
fn overlay_rest_deadline_fires_once_and_idle_overlay_has_zero_wakes_and_frames() {
    fn view(_: &(), _: &mut Cx<()>) -> El { el().size(120.0, 40.0) }
    let app = AppSpec::new("overlay-rest", (120.0, 40.0), || (), view);
    let (mut overlay, _) = Overlay::new(
        OverlaySpec::new("overlay-rest", app.size, view).options(Default::default()),
        (),
        &app,
    );
    overlay.presence = Presence::Shown { occluded: false };
    overlay.dirty = false;
    overlay.idle = true;

    assert_eq!(overlay.rest, Rest::Rested);
    assert_eq!(overlay.wake_deadline(), None);

    let t0 = crate::time::now();
    overlay.note_presented_with(t0, false);
    assert_eq!(overlay.wake_deadline(), Some(t0 + REST_AFTER));

    // Before REST_AFTER, waking does not give back and keeps the single deadline.
    overlay.wake_due(t0 + REST_AFTER - Duration::from_millis(1));
    assert_eq!(overlay.wake_deadline(), Some(t0 + REST_AFTER));

    // A new drawn frame before REST_AFTER pushes the deadline out (stays warm during active use).
    let t1 = t0 + Duration::from_secs(5);
    overlay.note_presented_with(t1, false);
    assert_eq!(overlay.wake_deadline(), Some(t1 + REST_AFTER));

    // Low-memory pressure shortens the deadline to PRESSED_AFTER.
    let t2 = t1 + Duration::from_secs(1);
    overlay.note_presented_with(t2, true);
    assert_eq!(overlay.wake_deadline(), Some(t2 + PRESSED_AFTER));

    // Passing the deadline gives back once and leaves no repeating timer or pending draw.
    let commits = overlay.rt.stats.commits;
    overlay.wake_due(t2 + PRESSED_AFTER);
    assert_eq!(overlay.rest, Rest::Idle);
    assert_eq!(overlay.wake_deadline(), None, "rest fires once and arms no repeating timer");
    assert!(!overlay.dirty, "giving back at rest does not dirty the overlay");
    assert!(overlay.idle, "giving back at rest keeps the overlay idle");
    assert_eq!(overlay.rt.stats.commits, commits, "rest triggers zero frames");

    // Further wakes while idle do nothing.
    overlay.wake_due(t2 + PRESSED_AFTER + Duration::from_secs(60));
    assert_eq!(overlay.rest, Rest::Idle);
    assert_eq!(overlay.wake_deadline(), None);
    assert!(!overlay.dirty);
    assert!(overlay.idle);
    assert_eq!(overlay.rt.stats.commits, commits);

    // Hiding steps Unseen -> Rested and leaves no wake deadline.
    overlay.hide();
    assert_eq!(overlay.rest, Rest::Rested);
    assert_eq!(overlay.wake_deadline(), None);

    // Hiding an overlay with release_gpu_when_hidden also clears the rest timer.
    let spec = OverlaySpec::new("overlay-rest-now", app.size, view)
        .options(Default::default())
        .release_gpu_when_hidden();
    let (mut releasing, _) = Overlay::new(spec, (), &app);
    releasing.presence = Presence::Shown { occluded: false };
    releasing.note_presented_with(t0, false);
    assert_eq!(releasing.wake_deadline(), Some(t0 + REST_AFTER));
    releasing.hide();
    assert_eq!(releasing.rest, Rest::Rested);
    assert_eq!(releasing.wake_deadline(), None);

    // On macOS, becoming occluded while visible steps Unseen -> Rested.
    #[cfg(target_os = "macos")]
    {
        overlay.presence = Presence::Shown { occluded: false };
        overlay.note_presented_with(t0, false);
        assert_eq!(overlay.wake_deadline(), Some(t0 + REST_AFTER));
        overlay.occluded(true);
        assert_eq!(overlay.rest, Rest::Rested);
        assert_eq!(overlay.wake_deadline(), None);
    }
}

#[test]
fn visible_overlay_gives_back_spare_layer_targets_at_rest_and_reuses_them_across_swaps() {
    let Some(gpu) = Gpu::test_headless() else { return };
    // Detach from process-global off-thread image upload broadcast so parallel ImageCache tests
    // cannot inject standalone textures onto this test's device while checking HAL counters.
    rune_image::unregister_gpu_uploader(gpu.device_key().as_u64());
    let gpu = Arc::new(gpu);
    let app = AppSpec::new("overlay-swap-rest", (440.0, 208.0), || SwapState { flips: 0 }, swap_view);
    let (mut overlay, _) = Overlay::new(
        OverlaySpec::new("overlay-swap-rest", app.size, swap_view).options(Default::default()),
        SwapState { flips: 0 },
        &app,
    );
    overlay.rt.set_system_reduced_motion(false);
    overlay.presence = Presence::Shown { occluded: false };
    overlay.core.gpu = Some(gpu.clone());
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.layers.spare_policy = rune_render_fx::layers::SparePolicy::STANDARD;
    overlay.core.renderer = Some(renderer);
    let target = Offscreen::new(&gpu.device, 440, 208);

    let render_once = |overlay: &mut Overlay<SwapState>| {
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        overlay.render_offscreen(&gpu, &mut enc, &target.view, OFFSCREEN_FORMAT, (440, 208), 1.0 / 60.0);
        overlay.core.renderer.as_mut().unwrap().submit(&gpu.queue, enc);
        gpu.device.poll(rune_gpu::PollType::wait_indefinitely()).expect("poll");
    };

    // Initial frame + settle.
    overlay.rt.frame(0.0);
    render_once(&mut overlay);
    for _ in 0..60 {
        let animating = overlay.rt.frame(1.0 / 60.0);
        render_once(&mut overlay);
        if !animating { break; }
    }

    #[cfg(feature = "test-gpu-counters")]
    let mut base_hal = None;

    // 110 alternating keyed opacity-transition flips: both spare layer targets are reused
    // without allocating again and HAL counters stay flat from flip 10 to flip 110.
    for flip in 1..=110 {
        overlay.rt.state.flips = flip;
        overlay.rt.invalidate();
        for _ in 0..60 {
            let animating = overlay.rt.frame(1.0 / 60.0);
            render_once(&mut overlay);
            if !animating { break; }
        }
        #[cfg(feature = "test-gpu-counters")]
        if flip == 10 {
            gpu.device.poll(rune_gpu::PollType::wait_indefinitely()).expect("settle baseline HAL counters");
            let c = gpu.device.get_internal_counters().hal;
            base_hal = Some((
                c.textures.read(),
                c.texture_memory.read(),
                c.buffers.read(),
                c.buffer_memory.read(),
                c.texture_views.read(),
                c.bind_groups.read(),
            ));
        }
    }

    let renderer = overlay.core.renderer.as_ref().unwrap();
    assert_eq!(renderer.layer_stats().allocations, 2, "alternating swaps reuse 2 layer targets");
    assert_eq!(renderer.spare_layers(), 2, "settled swap keeps 2 spare layer targets warm before rest");

    #[cfg(feature = "test-gpu-counters")]
    {
        gpu.device.poll(rune_gpu::PollType::wait_indefinitely()).expect("settle post-swap HAL counters");
        let c = gpu.device.get_internal_counters().hal;
        let now_hal = (
            c.textures.read(),
            c.texture_memory.read(),
            c.buffers.read(),
            c.buffer_memory.read(),
            c.texture_views.read(),
            c.bind_groups.read(),
        );
        assert_eq!(now_hal, base_hal.unwrap(), "HAL counters stay flat across 100 alternating swaps");
    }

    // Record the last visible frame at t0, mark settled/idle.
    let t0 = crate::time::now();
    overlay.dirty = false;
    overlay.idle = true;
    overlay.note_presented_with(t0, false);
    assert_eq!(overlay.wake_deadline(), Some(t0 + REST_AFTER));

    // Still warm just before REST_AFTER.
    overlay.wake_due(t0 + REST_AFTER - Duration::from_millis(1));
    assert_eq!(overlay.core.renderer.as_ref().unwrap().spare_layers(), 2);
    assert_eq!(overlay.wake_deadline(), Some(t0 + REST_AFTER));

    #[cfg(feature = "test-gpu-counters")]
    let textures_before_rest = gpu.device.get_internal_counters().hal.textures.read();
    let commits_before_rest = overlay.rt.stats.commits;

    // Once REST_AFTER elapses, spare layer targets are given back and HAL textures drop by 2.
    overlay.wake_due(t0 + REST_AFTER);
    assert_eq!(overlay.rest, Rest::Idle);
    assert_eq!(overlay.core.renderer.as_ref().unwrap().spare_layers(), 0, "rest trims all spare layer targets");
    #[cfg(feature = "test-gpu-counters")]
    assert_eq!(
        gpu.device.get_internal_counters().hal.textures.read(),
        textures_before_rest - 2,
        "giving back spare layer targets frees both HAL textures"
    );

    // At rest, no timer remains armed and no frames run.
    assert_eq!(overlay.wake_deadline(), None, "no repeating timer after rest");
    assert!(!overlay.dirty);
    assert!(overlay.idle);
    assert_eq!(overlay.rt.stats.commits, commits_before_rest);
    overlay.wake_due(t0 + REST_AFTER + Duration::from_secs(60));
    assert_eq!(overlay.wake_deadline(), None);
    assert!(!overlay.dirty);
    assert!(overlay.idle);
    assert_eq!(overlay.rt.stats.commits, commits_before_rest);
}

#[test]
fn hidden_overlay_keeping_renderer_gives_back_scratch_layers_on_unseen() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let gpu = Arc::new(gpu);
    let app = AppSpec::new("overlay-unseen-rest", (440.0, 208.0), || SwapState { flips: 0 }, swap_view);
    let (mut overlay, _) = Overlay::new(
        OverlaySpec::new("overlay-unseen-rest", app.size, swap_view).options(Default::default()),
        SwapState { flips: 0 },
        &app,
    );
    overlay.rt.set_system_reduced_motion(false);
    overlay.presence = Presence::Shown { occluded: false };
    overlay.core.gpu = Some(gpu.clone());
    overlay.core.renderer = Some(Renderer::new(&gpu.device, OFFSCREEN_FORMAT));
    let target = Offscreen::new(&gpu.device, 440, 208);

    // Initial settled frame, then one flip mid-transition so both layer targets are live scratch targets.
    overlay.rt.frame(0.0);
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    overlay.render_offscreen(&gpu, &mut enc, &target.view, OFFSCREEN_FORMAT, (440, 208), 0.0);
    overlay.core.renderer.as_mut().unwrap().submit(&gpu.queue, enc);
    gpu.device.poll(rune_gpu::PollType::wait_indefinitely()).expect("poll");

    #[cfg(feature = "test-gpu-counters")]
    let base_textures = gpu.device.get_internal_counters().hal.textures.read();

    overlay.rt.state.flips = 1;
    overlay.rt.invalidate();
    assert!(overlay.rt.frame(1.0 / 60.0), "mid-fade transition is animating");
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    overlay.render_offscreen(&gpu, &mut enc, &target.view, OFFSCREEN_FORMAT, (440, 208), 1.0 / 60.0);
    overlay.core.renderer.as_mut().unwrap().submit(&gpu.queue, enc);
    gpu.device.poll(rune_gpu::PollType::wait_indefinitely()).expect("poll");

    assert_eq!(overlay.core.renderer.as_ref().unwrap().layer_stats().targets, 2, "mid-fade holds 2 live scratch targets");
    #[cfg(feature = "test-gpu-counters")]
    assert_eq!(gpu.device.get_internal_counters().hal.textures.read(), base_textures + 2);

    overlay.note_presented_with(crate::time::now(), false);
    assert!(overlay.wake_deadline().is_some());

    // Hiding while keeping the renderer steps Unseen -> GiveBackAll without blocking.
    overlay.hide();
    assert_eq!(overlay.rest, Rest::Rested);
    assert_eq!(overlay.core.renderer.as_ref().unwrap().layer_stats().targets, 0, "Unseen drops live scratch targets");
    assert_eq!(overlay.core.renderer.as_ref().unwrap().spare_layers(), 0);
    assert_eq!(overlay.wake_deadline(), None, "idle GPU retires immediately with no leftover deadline");
    #[cfg(feature = "test-gpu-counters")]
    assert_eq!(
        gpu.device.get_internal_counters().hal.textures.read(),
        base_textures,
        "Unseen frees both scratch layer HAL textures"
    );
}

#[test]
fn overlay_give_back_drops_freed_image_textures_at_rest_and_all_on_hide_then_wakes() {
    use crate::pixels::Pixels;
    struct ImageState {
        small: Pixels,
        large: Pixels,
        show_small: bool,
        show_large: bool,
    }
    fn img_view(s: &ImageState, _: &mut Cx<ImageState>) -> El {
        let mut root = el().size(16.0, 16.0);
        if s.show_small {
            root = root.child(el().size(8.0, 8.0).pixels(&s.small));
        }
        if s.show_large {
            root = root.child(el().size(8.0, 8.0).pixels(&s.large));
        }
        root
    }

    let Some(gpu) = Gpu::test_headless() else { return };
    let gpu = Arc::new(gpu);
    let small = Pixels::new();
    small.set(4, 4, [255, 0, 0, 255].repeat(16));
    let large = Pixels::new();
    large.set(1025, 64, [0, 200, 40, 255].repeat(1025 * 64));

    fn init_state() -> ImageState {
        ImageState { small: Pixels::new(), large: Pixels::new(), show_small: true, show_large: true }
    }
    let app = AppSpec::new("overlay-image-rest", (16.0, 16.0), init_state, img_view);
    let (mut overlay, _) = Overlay::new(
        OverlaySpec::new("overlay-image-rest", app.size, img_view).options(Default::default()),
        ImageState { small, large, show_small: true, show_large: true },
        &app,
    );
    overlay.presence = Presence::Shown { occluded: false };
    overlay.core.gpu = Some(gpu.clone());
    overlay.core.renderer = Some(Renderer::new(&gpu.device, OFFSCREEN_FORMAT));
    let target = Offscreen::new(&gpu.device, 16, 16);

    #[cfg(feature = "test-gpu-counters")]
    let (base_textures, base_mem) = {
        let c = gpu.device.get_internal_counters().hal;
        (c.textures.read(), c.texture_memory.read())
    };

    let render_read = |overlay: &mut Overlay<ImageState>| -> Vec<u8> {
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        overlay.render_offscreen(&gpu, &mut enc, &target.view, OFFSCREEN_FORMAT, (16, 16), 0.0);
        target.copy(&mut enc);
        overlay.core.renderer.as_mut().unwrap().submit(&gpu.queue, enc);
        target.read(&gpu.device)
    };

    // Frame 1: both small (shelf page 0: 1024xIMAGE_PAGE_START_ROWS) and large (standalone page 1: 1025x64) shown.
    let page0_bytes = 1024u64 * u64::from(crate::pixels::IMAGE_PAGE_START_ROWS) * 4;
    let page1_bytes = 1025u64 * 64 * 4;
    overlay.rt.frame(0.0);
    let _ = render_read(&mut overlay);
    assert_eq!(overlay.rt.images.pages.len(), 2);
    assert_eq!(overlay.core.renderer.as_ref().unwrap().image_texture_count(), 2);
    assert_eq!(overlay.core.renderer.as_ref().unwrap().image_texture_bytes(), page0_bytes + page1_bytes);
    #[cfg(feature = "test-gpu-counters")]
    let tracks_mem = {
        let c = gpu.device.get_internal_counters().hal;
        assert_eq!(c.textures.read(), base_textures + 2, "two image page textures uploaded");
        c.texture_memory.read() > base_mem
    };

    // Frame 2: small removed, large stays. Shelf page 0 stays warm until rest.
    overlay.rt.state.show_small = false;
    overlay.rt.settle_all();
    overlay.rt.frame(0.0);
    let before_hide = render_read(&mut overlay);
    #[cfg(feature = "test-gpu-counters")]
    let (tex_before_rest, mem_before_rest) = {
        let c = gpu.device.get_internal_counters().hal;
        (c.textures.read(), c.texture_memory.read())
    };
    #[cfg(feature = "test-gpu-counters")]
    assert_eq!(tex_before_rest, base_textures + 2);

    // Idle rest (GiveBackUnused): page 0's CPU buffer is emptied and its GPU texture drops;
    // page 1 is still on screen and keeps its GPU texture.
    let t0 = crate::time::now();
    overlay.note_presented_with(t0, false);
    overlay.wake_due(t0 + REST_AFTER);
    assert_eq!(overlay.rest, Rest::Idle);
    assert!(!overlay.rt.images.pages[0].is_active());
    assert!(overlay.rt.images.pages[1].is_active());
    assert_eq!(overlay.rt.images.cpu_bytes(), 0);
    assert_eq!(overlay.core.renderer.as_ref().unwrap().image_texture_count(), 1, "visible page stays resident at rest");
    assert_eq!(overlay.core.renderer.as_ref().unwrap().image_texture_bytes(), page1_bytes);
    #[cfg(feature = "test-gpu-counters")]
    {
        let c = gpu.device.get_internal_counters().hal;
        assert_eq!(c.textures.read(), base_textures + 1, "rest frees emptied page 0 GPU texture");
        if tracks_mem {
            assert!(c.texture_memory.read() < mem_before_rest, "rest reclaims page 0 HAL texture memory");
        }
    }

    // Hidden (GiveBackAll): every image GPU texture, CPU atlas page and tree Pixels ref drops.
    overlay.hide();
    assert_eq!(overlay.rest, Rest::Rested);
    assert!(overlay.rt.images.pages.is_empty(), "hide drops CPU image atlas pages");
    assert_eq!(Arc::strong_count(&overlay.rt.state.large.source), 1, "hidden overlay tree no longer pins Pixels");
    assert!(overlay.rt.stale(), "hide marks view dirty so wake rebuilds and re-uploads kept images");
    assert_eq!(overlay.core.renderer.as_ref().unwrap().image_texture_count(), 0, "hide drops all GPU image textures");
    assert_eq!(overlay.core.renderer.as_ref().unwrap().image_texture_bytes(), 0);
    #[cfg(feature = "test-gpu-counters")]
    {
        let c = gpu.device.get_internal_counters().hal;
        assert_eq!(c.textures.read(), base_textures, "hide frees all image HAL textures");
        assert_eq!(c.texture_memory.read(), base_mem, "hide reclaims all image HAL texture memory");
    }

    // Wake: first drawn frame rebuilds (dirty from hide) and re-uploads identically with no blank or stale frame.
    overlay.presence = Presence::Shown { occluded: false };
    overlay.rt.frame(0.0);
    let after_wake = render_read(&mut overlay);
    assert_eq!(after_wake, before_hide, "waking from hide draws the image identically on its first frame");
    assert!(overlay.core.renderer.as_ref().unwrap().has_images());
    #[cfg(feature = "test-gpu-counters")]
    assert_eq!(gpu.device.get_internal_counters().hal.textures.read(), base_textures + 1);
}
#[test]
fn overlay_idle_rest_after_24_resizes_retires_metal_submissions_and_releases_spare_textures() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let Some(gpu) = Gpu::test_headless() else { return };
    let gpu = Arc::new(gpu);
    fn resize_view(_: &(), _: &mut Cx<()>) -> El {
        crate::col().w_full().h_full().fill(crate::Color::BLACK)
            .child(el().key("card").w_full().h(80.0).radius(8.0).opacity(0.95).fill(crate::Color::WHITE.alpha(0.2)).child(crate::text("Resize")))
            .child(el().key("blur").size(96.0, 32.0).radius(8.0).backdrop_blur(8.0).fill(crate::Color::WHITE.alpha(0.12)))
            .child(el().key("cached").w_full().h(64.0).cache().fill(crate::Color::WHITE.alpha(0.15)).child(crate::text("Cached")))
    }
    let app = AppSpec::new("overlay-resize-rest", (440.0, 208.0), || (), resize_view);
    let (mut overlay, _) = Overlay::new(
        OverlaySpec::new("overlay-resize-rest", app.size, resize_view).options(Default::default()),
        (),
        &app,
    );
    overlay.presence = Presence::Shown { occluded: false };
    overlay.core.gpu = Some(gpu.clone());
    overlay.core.renderer = Some(Renderer::new(&gpu.device, OFFSCREEN_FORMAT));

    let draw_at = |overlay: &mut Overlay<()>, w: u32, h: u32| {
        overlay.rt.set_viewport((w as f32, h as f32), 1.0);
        overlay.rt.frame(1.0 / 60.0);
        let target = Offscreen::new(&gpu.device, w, h);
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        overlay.render_offscreen(&gpu, &mut enc, &target.view, OFFSCREEN_FORMAT, (w, h), 1.0 / 60.0);
        overlay.core.renderer.as_mut().unwrap().submit(&gpu.queue, enc);
    };

    // Warm baseline at (440, 208), settled and retired.
    draw_at(&mut overlay, 440, 208);
    gpu.device.poll(rune_gpu::PollType::wait_indefinitely()).expect("baseline poll");
    #[cfg(all(target_os = "macos", feature = "test-gpu-counters"))]
    let (base_textures, base_tracked, base_layers) = {
        let r = overlay.core.renderer.as_ref().unwrap();
        (
            gpu.device.get_internal_counters().hal.textures.read(),
            r.gpu_resource_usage().texture_totals().count as isize,
            r.layer_stats().targets as isize,
        )
    };

    // 24 rapid resizes without intermediate polls, ending back at (440, 208).
    for i in 1..=23u32 {
        let w = 320 + (i * 37) % 360;
        let h = 180 + (i * 29) % 240;
        draw_at(&mut overlay, w, h);
    }
    draw_at(&mut overlay, 440, 208);

    let retired = Arc::new(AtomicBool::new(false));
    let done = retired.clone();
    gpu.queue.on_submitted_work_done(move || done.store(true, Ordering::Release));

    overlay.dirty = false;
    overlay.idle = true;
    let deadline = crate::time::now() + Duration::from_secs(5);
    loop {
        let now = crate::time::now();
        overlay.note_presented_with(now, false);
        overlay.wake_due(now + REST_AFTER);
        if cfg!(not(target_os = "macos")) || retired.load(Ordering::Acquire) || crate::time::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(overlay.rest, Rest::Idle);
    assert_eq!(overlay.core.renderer.as_ref().unwrap().spare_layers(), 0, "rest trims all spare layer targets");
    #[cfg(target_os = "macos")]
    assert!(retired.load(Ordering::Acquire), "macOS idle rest must poll and retire completed Metal command buffers");
    #[cfg(all(target_os = "macos", feature = "test-gpu-counters"))]
    {
        let r = overlay.core.renderer.as_ref().unwrap();
        let after_tracked = r.gpu_resource_usage().texture_totals().count as isize;
        assert_eq!(
            (base_layers, r.layer_stats().targets),
            (2, 1),
            "idle rest must drop the 1 uncached opacity layer and keep the 1 El::cache target",
        );
        assert_eq!(
            gpu.device.get_internal_counters().hal.textures.read(),
            base_textures + (after_tracked - base_tracked),
            "24 resizes followed by idle rest must match exact tracked texture delta",
        );
    }
}
#[test]
fn should_poll_on_idle_rest_polls_on_macos_and_only_for_oversized_uploads_elsewhere() {
    use crate::window::rest::should_poll_on_idle_rest;
    assert!(should_poll_on_idle_rest(true, false));
    assert!(should_poll_on_idle_rest(true, true));
    assert!(!should_poll_on_idle_rest(false, false));
    assert!(should_poll_on_idle_rest(false, true));
}

#[test]
fn hidden_overlay_releases_glyph_masks_on_hide_and_restores_them_on_show() {
    fn label_view(_: &(), _: &mut Cx<()>) -> El {
        el().size(240.0, 64.0)
            .fill(Color::BLACK)
            .child(text("Launcher item one").color(Color::WHITE))
    }

    fn run_case(gpu: Option<Arc<Gpu>>) {
        let app = AppSpec::new("overlay-masks", (240.0, 64.0), || (), label_view);
        let spec = OverlaySpec::new("overlay-masks", app.size, label_view)
            .options(Default::default())
            .release_gpu_when_hidden();
        let (mut overlay, _) = Overlay::new(spec, (), &app);
        overlay.presence = Presence::Shown { occluded: false };

        // Attach a headless GPU renderer (when provided) before the first frame, matching
        // `rebuild_renderer_core`, so before-hide and after-show use the same rasterizer pipeline.
        let target = gpu.as_ref().map(|g| Offscreen::new(&g.device, 240, 64));
        if let Some(gpu) = &gpu {
            let renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
            renderer.attach_text(&mut overlay.rt.text.atlas);
            overlay.core.gpu = Some(gpu.clone());
            overlay.core.renderer = Some(renderer);
        }

        // Initial visible frame populates glyph entries, shelf rows, glyph cache and text quads.
        // CPU-backed atlases hold a flat CPU page; GPU-backed Windfoil glyphs reserve atlas slots
        // without allocating flat CPU pages, and GPU upload drops any flat CPU page shadow.
        overlay.rt.frame(0.0);
        assert!(overlay.rt.text.has_masks(), "shown frame populates glyph masks");
        assert!(overlay.rt.text.atlas.page_rows(0) > 0, "shown frame allocates atlas shelf rows");
        assert!(overlay.rt.text.atlas.glyph_entries() > 0);
        assert!(overlay.rt.paint.text_quad_count() > 0);
        if gpu.is_none() {
            assert_eq!(overlay.rt.text.atlas.backing(), crate::text::AtlasBacking::Cpu);
            assert!(!overlay.rt.text.atlas.data.is_empty(), "CPU-backed shown frame allocates glyph mask page");
            assert!(overlay.rt.text.atlas.cpu_bytes() > 0);
        }

        let before_hide = if let (Some(gpu), Some(target)) = (&gpu, &target) {
            let mut enc = gpu.device.create_command_encoder(&Default::default());
            overlay.render_offscreen(gpu, &mut enc, &target.view, OFFSCREEN_FORMAT, (240, 64), 0.0);
            target.copy(&mut enc);
            overlay.core.renderer.as_mut().unwrap().submit(&gpu.queue, enc);
            let atlas = &overlay.rt.text.atlas;
            assert_eq!(atlas.backing(), crate::text::AtlasBacking::Gpu);
            assert!(atlas.data.is_empty() && atlas.data.capacity() == 0, "GPU upload drops flat CPU shadow");
            assert!(overlay.rt.text.has_masks() && atlas.page_rows(0) > 0 && atlas.glyph_entries() > 0);
            Some(target.read(&gpu.device))
        } else {
            None
        };

        // Hide: ReleaseGpu drops GPU surface AND releases glyph/outline/sparse masks, glyph cache and text quads.
        let resets_before_hide = overlay.rt.text.atlas.resets();
        overlay.hide();
        assert!(overlay.core.renderer.is_none() && overlay.core.gpu.is_none(), "hide releases GPU renderer");
        let atlas = &overlay.rt.text.atlas;
        assert!(!overlay.rt.text.has_masks(), "hide releases all glyph masks and outline records");
        assert!(atlas.data.is_empty() && atlas.data.capacity() == 0, "hide releases atlas page bytes");
        assert_eq!(atlas.cpu_bytes(), 0, "hide frees all CPU and sparse atlas bytes");
        assert_eq!(atlas.backing(), crate::text::AtlasBacking::Cpu);
        assert_eq!(atlas.page_count(), 1);
        assert_eq!(atlas.page_rows(0), 0, "hide clears atlas shelf allocations");
        assert_eq!(atlas.glyph_entries(), 0);
        assert!(!atlas.has_pending_fills() && !atlas.has_sparse_masks(0) && !atlas.outlines.has_records());
        assert!(atlas.resets() > resets_before_hide, "hide resets atlas generation");
        assert_eq!(overlay.rt.paint.text_quad_count(), 0);

        // Next show re-attaches a fresh renderer, re-places masks cleanly and draws identically.
        overlay.mark_shown_for_test();
        if let Some(gpu) = &gpu {
            let renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
            renderer.attach_text(&mut overlay.rt.text.atlas);
            overlay.core.gpu = Some(gpu.clone());
            overlay.core.renderer = Some(renderer);
            overlay.rt.text.atlas.invalidate();
        }
        overlay.rt.frame(0.0);
        assert!(overlay.rt.text.has_masks(), "show places glyph masks again");
        assert!(overlay.rt.text.atlas.page_rows(0) > 0, "show allocates atlas shelf rows again");
        assert!(overlay.rt.text.atlas.glyph_entries() > 0);
        assert!(overlay.rt.paint.text_quad_count() > 0);
        if gpu.is_none() {
            assert!(!overlay.rt.text.atlas.data.is_empty(), "CPU-backed show allocates glyph mask page again");
            assert!(overlay.rt.text.atlas.cpu_bytes() > 0);
        }

        if let (Some(gpu), Some(target), Some(before_hide)) = (&gpu, &target, before_hide) {
            let mut enc = gpu.device.create_command_encoder(&Default::default());
            overlay.render_offscreen(gpu, &mut enc, &target.view, OFFSCREEN_FORMAT, (240, 64), 0.0);
            target.copy(&mut enc);
            overlay.core.renderer.as_mut().unwrap().submit(&gpu.queue, enc);
            let atlas = &overlay.rt.text.atlas;
            assert_eq!(atlas.backing(), crate::text::AtlasBacking::Gpu);
            assert!(atlas.data.is_empty() && atlas.data.capacity() == 0, "re-shown GPU upload keeps flat shadow dropped");
            let after_show = target.read(&gpu.device);
            assert_eq!(after_show, before_hide, "re-shown overlay renders glyphs identically");
        }
    }

    run_case(None);
    if let Some(gpu) = Gpu::test_headless().map(Arc::new) {
        run_case(Some(gpu));
    }
}

#[test]
fn hidden_handler_rebuild_leaves_released_overlay_masks_dropped() {
    struct KeyState {
        blurs: usize,
        releases: usize,
    }
    fn key_view(s: &KeyState, _: &mut Cx<KeyState>) -> El {
        el().size(240.0, 64.0)
            .on_key_up(|s: &mut KeyState, _ev, _tx| {
                s.releases += 1;
                true
            })
            .child(text(format!("blurs={} releases={}", s.blurs, s.releases)).color(Color::WHITE))
    }

    let app = AppSpec::new("overlay-hidden-commit", (240.0, 64.0), || KeyState { blurs: 0, releases: 0 }, key_view);
    let spec = OverlaySpec::new("overlay-hidden-commit", app.size, key_view)
        .options(crate::OverlayOptions { keys: crate::KeyPolicy::OnDemand, ..Default::default() })
        .on_focus(|s: &mut KeyState, focused, _tx| {
            if !focused { s.blurs += 1; }
        })
        .release_gpu_when_hidden();
    let (mut overlay, _) = Overlay::new(spec, KeyState { blurs: 0, releases: 0 }, &app);
    overlay.presence = Presence::Shown { occluded: false };
    overlay.rt.window_focus(true);
    overlay.rt.frame(0.0);
    assert!(!overlay.rt.text.atlas.data.is_empty());

    // Hiding a focused key-taking overlay delivers blur + keys_lost (which commits the view)
    // and must still end with masks released.
    overlay.hide();
    assert_eq!(overlay.rt.state.blurs, 1);
    assert!(overlay.rt.text.atlas.data.is_empty(), "blur commit on hide leaves masks released");
    assert_eq!(overlay.rt.text.atlas.glyph_entries(), 0);
    assert_eq!(overlay.rt.paint.text_quad_count(), 0);

    // A key release arriving while hidden runs its handler and commits, then drops masks again.
    let commits_before = overlay.rt.stats.commits;
    overlay.rt.key_up(crate::KeyEvent { key: crate::Key::Escape, mods: Default::default() });
    overlay.advance();
    assert_eq!(overlay.rt.state.releases, 1);
    assert!(overlay.rt.stats.commits > commits_before, "hidden handler rebuilt the view");
    assert!(overlay.rt.text.atlas.data.is_empty(), "hidden commit drops re-placed masks");
    assert_eq!(overlay.rt.text.atlas.glyph_entries(), 0);
    assert_eq!(overlay.rt.paint.text_quad_count(), 0);
}

#[test]
fn release_gpu_after_keeps_masks_until_due_and_keep_or_prewarm_retains_them() {
    fn label_view(_: &(), _: &mut Cx<()>) -> El {
        el().size(200.0, 48.0).child(text("Keep or release").color(Color::WHITE))
    }
    let app = AppSpec::new("overlay-policy", (200.0, 48.0), || (), label_view);

    // 1. Default Release::Keep keeps masks across hide.
    let (mut keep, _) = Overlay::new(
        OverlaySpec::new("keep", app.size, label_view).options(Default::default()),
        (),
        &app,
    );
    keep.presence = Presence::Shown { occluded: false };
    keep.rt.frame(0.0);
    assert!(!keep.rt.text.atlas.data.is_empty());
    keep.hide();
    assert!(!keep.rt.text.atlas.data.is_empty(), "Release::Keep keeps glyph masks on hide");
    assert!(keep.rt.text.atlas.glyph_entries() > 0);
    assert!(keep.rt.paint.text_quad_count() > 0);

    // 2. Prewarmed overlay keeps its masks even with release_gpu_when_hidden.
    let (mut prewarm, _) = Overlay::new(
        OverlaySpec::new("prewarm", app.size, label_view)
            .options(crate::OverlayOptions { prewarm: true, ..Default::default() })
            .release_gpu_when_hidden(),
        (),
        &app,
    );
    prewarm.presence = Presence::Shown { occluded: false };
    prewarm.rt.frame(0.0);
    assert!(!prewarm.rt.text.atlas.data.is_empty());
    prewarm.hide();
    assert!(!prewarm.rt.text.atlas.data.is_empty(), "prewarmed overlay keeps glyph masks on hide");
    assert!(prewarm.rt.text.atlas.glyph_entries() > 0);
    assert!(prewarm.rt.paint.text_quad_count() > 0);

    // 3. release_gpu_after keeps masks until the release deadline, then drops them (ignored on macOS).
    let (mut after, _) = Overlay::new(
        OverlaySpec::new("after", app.size, label_view)
            .options(Default::default())
            .release_gpu_after(Duration::from_secs(5)),
        (),
        &app,
    );
    after.presence = Presence::Shown { occluded: false };
    after.rt.frame(0.0);
    assert!(!after.rt.text.atlas.data.is_empty());
    after.hide();
    if cfg!(target_os = "macos") {
        assert!(!after.rt.text.atlas.data.is_empty(), "macOS ignores release_gpu_after");
        return;
    }
    let at = after.presence.release_at().expect("release_gpu_after arms deadline");
    assert!(!after.rt.text.atlas.data.is_empty(), "masks stay warm until release_gpu_after deadline");
    after.presence_due(at - Duration::from_millis(1));
    assert!(!after.rt.text.atlas.data.is_empty(), "masks stay warm before deadline");
    after.presence_due(at);
    assert!(after.rt.text.atlas.data.is_empty(), "masks release when release_gpu_after fires");
    assert_eq!(after.rt.text.atlas.glyph_entries(), 0);
    assert_eq!(after.rt.paint.text_quad_count(), 0);
}

#[test]
fn text_flight_in_the_air_does_not_hold_released_overlay_masks() {
    struct FlightState {
        draft: crate::edit::TextEdit,
        sent: bool,
    }
    fn flight_view(s: &FlightState, _: &mut Cx<FlightState>) -> El {
        let mut root = crate::col().size(280.0, 120.0);
        if s.sent {
            root = root.child(text("flying words").key("dest").color(Color::WHITE));
        }
        root.child(
            crate::el::text_input(&s.draft, crate::tok::TextStyle::new(14.0, 400.0))
                .key("src")
                .w_full()
                .h(40.0)
                .on_edit(|s: &mut FlightState| &mut s.draft)
                .on_submit(|s: &mut FlightState, tx: &mut crate::Tx| {
                    s.sent = true;
                    s.draft.clear();
                    tx.fly_text("src", "dest");
                }),
        )
    }

    let mut draft = crate::edit::TextEdit::new("flying words");
    draft.focused = true;
    let app = AppSpec::new(
        "overlay-flight-release",
        (280.0, 120.0),
        || FlightState { draft: crate::edit::TextEdit::new(""), sent: false },
        flight_view,
    );
    let spec = OverlaySpec::new("overlay-flight-release", app.size, flight_view)
        .options(Default::default())
        .release_gpu_when_hidden();
    let (mut overlay, _) = Overlay::new(spec, FlightState { draft, sent: false }, &app);
    overlay.rt.set_system_reduced_motion(false);
    overlay.presence = Presence::Shown { occluded: false };

    overlay.rt.frame(0.0);
    overlay.rt.key(crate::KeyEvent { key: crate::Key::Enter, mods: Default::default() });
    overlay.rt.frame(1.0 / 60.0);
    assert_eq!(overlay.rt.core().text_flight_count(), 1, "text flight is in the air");
    assert!(!overlay.rt.text.atlas.data.is_empty());

    // Hiding clears the in-flight text flight and releases every mask page and outline record.
    overlay.hide();
    assert_eq!(overlay.rt.core().text_flight_count(), 0, "hide clears active text flights");
    assert!(overlay.rt.text.atlas.data.is_empty(), "text flight does not hold atlas masks");
    assert!(!overlay.rt.text.atlas.outlines.has_records(), "hide releases outline records too");
    assert_eq!(overlay.rt.text.atlas.glyph_entries(), 0);
    assert_eq!(overlay.rt.paint.text_quad_count(), 0);

    // Showing again draws cleanly without stale flight quads, and once the destination's
    // entrance finishes it places its resting glyph masks in the atlas.
    overlay.mark_shown_for_test();
    overlay.rt.settle_reveal();
    overlay.rt.frame(1.0);
    overlay.rt.frame(0.0);
    assert!(!overlay.rt.text.atlas.data.is_empty(), "show places glyph masks again");
    assert!(overlay.rt.text.atlas.glyph_entries() > 0);
    assert_eq!(overlay.rt.core().text_flight_count(), 0);
}

#[test]
fn overlay_custom_rest_after_avoids_mid_interval_wakes_and_clamps_under_low_memory() {
    fn view(_: &(), _: &mut Cx<()>) -> El { el().size(120.0, 40.0) }
    let app = AppSpec::new("overlay-custom-rest", (120.0, 40.0), || (), view);
    let ten_s = Duration::from_secs(10);

    // Default OverlaySpec keeps REST_AFTER (2 s).
    let (default_overlay, _) = Overlay::new(
        OverlaySpec::new("overlay-default-rest", app.size, view).options(Default::default()),
        (),
        &app,
    );
    assert_eq!(default_overlay.core.rest_after, REST_AFTER);

    // A 3 s-cadence overlay configured with rest_after(10 s) incurs zero mid-interval rest wakes.
    let (mut overlay, _) = Overlay::new(
        OverlaySpec::new("overlay-10s-rest", app.size, view)
            .options(Default::default())
            .rest_after(ten_s),
        (),
        &app,
    );
    assert_eq!(overlay.core.rest_after, ten_s);
    overlay.presence = Presence::Shown { occluded: false };
    overlay.dirty = false;
    overlay.idle = true;

    let t0 = crate::time::now();
    overlay.note_presented_with(t0, false);
    assert_eq!(overlay.wake_deadline(), Some(t0 + ten_s));

    for cycle in 1..=10u64 {
        let prev = t0 + Duration::from_secs((cycle - 1) * 3);
        let now = t0 + Duration::from_secs(cycle * 3);
        let wake = overlay.wake_deadline().expect("armed overlay rest deadline");
        assert!(
            wake > now,
            "3 s redraw cadence with 10 s rest_after must have zero mid-interval rest wakes (cycle {cycle})",
        );
        // Crossing the default 2 s REST_AFTER does not rest the overlay.
        overlay.wake_due(prev + REST_AFTER);
        assert!(matches!(overlay.rest, Rest::Drawing { .. }));
        assert_eq!(overlay.wake_deadline(), Some(prev + ten_s));
        // Next scheduled 3 s redraw pushes the 10 s deadline forward.
        overlay.wake_due(now);
        assert!(matches!(overlay.rest, Rest::Drawing { .. }));
        overlay.note_presented_with(now, false);
        assert_eq!(overlay.wake_deadline(), Some(now + ten_s));
    }

    // Once drawing stops, idle rest fires at 10 s (not before) and arms no repeating timer.
    let last = t0 + Duration::from_secs(30);
    overlay.wake_due(last + ten_s - Duration::from_millis(1));
    assert!(matches!(overlay.rest, Rest::Drawing { .. }));
    assert_eq!(overlay.wake_deadline(), Some(last + ten_s));

    overlay.wake_due(last + ten_s);
    assert_eq!(overlay.rest, Rest::Idle);
    assert_eq!(overlay.wake_deadline(), None);

    // Low-memory pressure still clamps to PRESSED_AFTER (1 s) even with rest_after = 10 s.
    let t_low = last + Duration::from_secs(15);
    overlay.note_presented_with(t_low, true);
    assert_eq!(overlay.wake_deadline(), Some(t_low + PRESSED_AFTER));
    overlay.wake_due(t_low + PRESSED_AFTER);
    assert_eq!(overlay.rest, Rest::Idle);
    assert_eq!(overlay.wake_deadline(), None);

    // Shorter custom rest_after (< PRESSED_AFTER) stays clamped at PRESSED_AFTER.min(rest_after).
    let short = Duration::from_millis(400);
    let (mut short_overlay, _) = Overlay::new(
        OverlaySpec::new("overlay-400ms-rest", app.size, view)
            .options(Default::default())
            .rest_after(short),
        (),
        &app,
    );
    short_overlay.presence = Presence::Shown { occluded: false };
    short_overlay.dirty = false;
    short_overlay.idle = true;
    short_overlay.note_presented_with(t_low, true);
    assert_eq!(short_overlay.wake_deadline(), Some(t_low + short));

    // Hiding still gives back everything immediately (Unseen -> Rested).
    overlay.note_presented_with(t_low + Duration::from_secs(2), false);
    assert!(matches!(overlay.rest, Rest::Drawing { .. }));
    overlay.hide();
    assert_eq!(overlay.rest, Rest::Rested);
    assert_eq!(overlay.wake_deadline(), None);
}
