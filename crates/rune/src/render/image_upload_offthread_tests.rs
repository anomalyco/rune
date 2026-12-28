//! End-to-end GPU and CPU tests for off-UI-thread image texture creation, upload, lazy sub-mip
//! offload, `Image::warm()` / `Image::is_resident()`, never-half-written publication, scroll-back
//! re-show, and zero-rewrite shelf growth (#6107).

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard, mpsc};
use std::time::Duration;

/// Coordinates GPU image tests across `rune::render`: tests that mutate process-global
/// `ImageCache::set_gpu_budget`, reset residency, or rely on exclusive upload-worker state hold
/// the write lock, while default unbudgeted image tests hold a shared read lock so they still run
/// in parallel with each other without observing transient budgets or foreign-device tails.
static GPU_IMAGE_TEST_LOCK: RwLock<()> = RwLock::new(());

pub(crate) fn lock_gpu_image_test_exclusive() -> RwLockWriteGuard<'static, ()> {
    GPU_IMAGE_TEST_LOCK
        .write()
        .unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn lock_gpu_image_test_shared() -> RwLockReadGuard<'static, ()> {
    GPU_IMAGE_TEST_LOCK
        .read()
        .unwrap_or_else(|e| e.into_inner())
}

fn lock_gpu_upload_test() -> RwLockWriteGuard<'static, ()> {
    lock_gpu_image_test_exclusive()
}

use crate::pixels::{Backing, ImageAtlas};
use crate::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer, cpu_boot};
use crate::{
    Color, Env, Image, ImageCache, ImageFilter, ImageLimits, Runtime, el, row,
};

fn encode_solid_png(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
    crate::tooling::test_png::encode_solid_rgba(w, h, rgba)
}

fn wait_until(timeout: Duration, mut pred: impl FnMut() -> bool) -> bool {
    let start = crate::time::now();
    while !pred() {
        if start.elapsed() >= timeout {
            return false;
        }
        std::thread::yield_now();
    }
    true
}

fn pixel_at(buf: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
    let off = ((y * w + x) * 4) as usize;
    [buf[off], buf[off + 1], buf[off + 2], buf[off + 3]]
}

fn assert_rgb_near(got: [u8; 4], want: [u8; 4], label: &str) {
    for c in 0..4 {
        assert!(
            got[c].abs_diff(want[c]) <= 2,
            "{label}: got {got:?}, want {want:?}"
        );
    }
}

/// Acceptance check #3: calling `Image::warm()` and waiting for `is_resident()` uploads both
/// large (>256 px) and small (<=256 px) images off the UI thread so the first drawn frame reads
/// back exact pixels with 0 UI-thread texture creations, 0 UI-thread writes, and 0 UI-thread mips.
#[test]
fn warm_image_draws_on_first_frame_with_zero_ui_thread_gpu_work() {
    let _serial = lock_gpu_upload_test();
    let Some(gpu) = Gpu::test_headless() else { return };
    let key = gpu.device_key().as_u64();
    let woken = Arc::new(AtomicBool::new(false));
    let w = Arc::clone(&woken);
    let cache = ImageCache::new(Arc::new(move || {
        w.store(true, Ordering::Release);
    }));

    let big = cache.rgba(512, 288, [210, 50, 70, 255].repeat(512 * 288));
    let small = cache.rgba(64, 64, [40, 190, 80, 255].repeat(64 * 64));
    big.warm();
    small.warm();

    assert!(
        wait_until(Duration::from_secs(5), || {
            big.is_resident_on(key) && small.is_resident_on(key)
        }),
        "warmed images must become resident off-thread"
    );
    assert!(woken.load(Ordering::Acquire), "warm upload must wake app");

    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.attach_gpu(&gpu);
    let mut rt = Runtime::new(
        (big.clone(), small.clone()),
        |(b, s), _| {
            row()
                .size(128.0, 64.0)
                .fill(Color::BLACK)
                .child(el().size(64.0, 64.0).pixels(b.pixels()))
                .child(el().size(64.0, 64.0).pixels(s.pixels()))
        },
        (128.0, 64.0),
        Env::new(true, 1.0),
    );
    rt.images.set_gpu_device_key(Some(key));
    let target = Offscreen::with_format(&gpu.device, 128, 64, OFFSCREEN_FORMAT);

    // Reset UI-thread counters right before first frame placement + upload.
    let _reset_gpu = rune_render_core::take_image_upload_thread_counters();
    let _reset_mip = rune_image::take_sub_mip_builds_on_current_thread();

    rt.frame(0.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);

    let ui = rune_render_core::take_image_upload_thread_counters();
    let ui_mips = rune_image::take_sub_mip_builds_on_current_thread();
    assert_eq!(ui.textures_created, 0, "UI thread must create 0 textures for warmed images");
    assert_eq!(ui.texture_writes, 0, "UI thread must perform 0 writes for warmed images");
    assert_eq!(ui_mips, 0, "UI thread must build 0 sub-mips for warmed images");
    assert_eq!(ui.textures_adopted, 2, "UI thread must adopt both warmed textures in O(1)");

    let out = target.read(&gpu.device);
    assert_rgb_near(pixel_at(&out, 128, 32, 32), [210, 50, 70, 255], "warmed large image");
    assert_rgb_near(pixel_at(&out, 128, 96, 32), [40, 190, 80, 255], "warmed small image");
}

/// Acceptance check #2: pausing the upload worker after writing the first half of mip 0 never
/// exposes a half-written texture or uninitialised memory to any frame; every frame shows either
/// the placeholder underneath or the complete image matching its reference.
#[test]
fn never_draws_half_written_texture_during_upload_pause() {
    let _serial = lock_gpu_upload_test();
    let Some(gpu) = Gpu::test_headless() else { return };
    let key = gpu.device_key().as_u64();
    let cache = ImageCache::new(Arc::new(|| {}));

    // Top half red, bottom half green (> STANDALONE_IMAGE_THRESHOLD so it takes the standalone path).
    let w = rune_image::STANDALONE_IMAGE_THRESHOLD + 64;
    let mut rgba = Vec::with_capacity((w * 200 * 4) as usize);
    for y in 0..200u32 {
        let px = if y < 100 { [220u8, 40, 40, 255] } else { [40u8, 220, 40, 255] };
        for _ in 0..w {
            rgba.extend_from_slice(&px);
        }
    }
    let img = cache.rgba(w, 200, rgba);
    assert_eq!(img.wait(), Ok([w, 200]));

    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let release_rx = std::sync::Mutex::new(release_rx);
    rune_render_core::install_half_write_hook(
        key,
        img.id(),
        Arc::new(move || {
            entered_tx.send(()).ok();
            let rx = release_rx.lock().unwrap_or_else(|e| e.into_inner());
            let _received = rx.recv_timeout(Duration::from_secs(5));
        }),
    );

    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.attach_gpu(&gpu);
    let mut rt = Runtime::new(
        img.clone(),
        |img, _| {
            el().size(64.0, 64.0)
                .fill(Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 })
                .pixels(img.pixels())
                .image_filter(ImageFilter::Nearest)
        },
        (64.0, 64.0),
        Env::new(true, 1.0),
    );
    rt.images.set_backing(Backing::Gpu);
    rt.images.set_gpu_device_key(Some(key));
    let target = Offscreen::with_format(&gpu.device, 64, 64, OFFSCREEN_FORMAT);

    // Trigger upload via warm() and wait until worker has written top half of mip 0 and paused.
    img.warm();
    entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("upload worker must hit half-write pause hook");

    // Draw several frames while paused: every pixel must be placeholder blue, never half-written.
    for frame in 0..3 {
        assert!(!img.is_resident_on(key), "frame {frame}: must not be resident while half-written");
        rt.invalidate();
        rt.frame(frame as f64 / 60.0);
        renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
        let out = target.read(&gpu.device);
        assert_rgb_near(
            pixel_at(&out, 64, 32, 12),
            [0, 0, 255, 255],
            "paused top must show placeholder",
        );
        assert_rgb_near(
            pixel_at(&out, 64, 32, 52),
            [0, 0, 255, 255],
            "paused bottom must show placeholder",
        );
    }

    // Release the worker and wait for atomic publication.
    release_tx.send(()).ok();
    assert!(
        wait_until(Duration::from_secs(5), || img.is_resident_on(key)),
        "image must become resident once worker resumes"
    );
    rune_render_core::clear_half_write_hook(key, img.id());

    let _reset = rune_render_core::take_image_upload_thread_counters();
    rt.invalidate();
    rt.frame(1.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    let ui = rune_render_core::take_image_upload_thread_counters();
    assert_eq!(ui.textures_created, 0);
    assert_eq!(ui.texture_writes, 0);

    let out = target.read(&gpu.device);
    assert_rgb_near(
        pixel_at(&out, 64, 32, 12),
        [220, 40, 40, 255],
        "completed top half must match red",
    );
    assert_rgb_near(
        pixel_at(&out, 64, 32, 52),
        [40, 220, 40, 255],
        "completed bottom half must match green",
    );
}

/// Acceptance checks #1 & #4: flinging through distinct large tiles performs zero UI-thread image
/// texture creations, writes, or sub-mip builds, and scrolling back to earlier tiles (both warm
/// in LRU and after eviction) draws each tile's exact pixels without bleeding another tile.
#[test]
fn scroll_fling_and_reshow_perform_zero_ui_thread_image_gpu_work() {
    let _serial = lock_gpu_upload_test();
    let Some(gpu) = Gpu::test_headless() else { return };
    let key = gpu.device_key().as_u64();
    let cache = ImageCache::new(Arc::new(|| {}));

    const TOTAL: usize = 16;
    const VISIBLE: usize = 4;
    let w = rune_image::STANDALONE_IMAGE_THRESHOLD + 64;
    let colors: Vec<[u8; 4]> = (0..TOTAL)
        .map(|i| [((i * 37 + 40) % 240) as u8, ((i * 73 + 60) % 240) as u8, ((i * 113 + 80) % 240) as u8, 255])
        .collect();
    let images: Vec<Image> = colors
        .iter()
        .map(|&c| cache.rgba(w, 288, c.repeat((w * 288) as usize)))
        .collect();
    for img in &images {
        assert_eq!(img.wait(), Ok([w, 288]));
    }

    struct State {
        images: Vec<Image>,
        offset: usize,
    }
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.attach_gpu(&gpu);
    let mut rt = Runtime::new(
        State { images: images.clone(), offset: 0 },
        |s, _| {
            let mut r = row().size(256.0, 64.0).fill(Color::BLACK);
            for i in 0..VISIBLE {
                let img = &s.images[s.offset + i];
                r = r.child(el().size(64.0, 64.0).pixels(img.pixels()));
            }
            r
        },
        (256.0, 64.0),
        Env::new(true, 1.0),
    );
    rt.images.set_backing(Backing::Gpu);
    rt.images.set_gpu_device_key(Some(key));
    let target = Offscreen::with_format(&gpu.device, 256, 64, OFFSCREEN_FORMAT);

    let _reset_gpu = rune_render_core::take_image_upload_thread_counters();
    let _reset_mip = rune_image::take_sub_mip_builds_on_current_thread();

    let mut total_adopted = 0u64;
    let verify_window = |renderer: &mut Renderer,
                         rt: &mut Runtime<State>,
                         total_adopted: &mut u64,
                         offset: usize,
                         label: &str| {
        rt.state.offset = offset;
        rt.invalidate();
        rt.frame(0.0);
        renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, rt);
        // Wait for worker uploads triggered by placement to publish.
        assert!(
            wait_until(Duration::from_secs(5), || {
                (offset..offset + VISIBLE).all(|idx| rt.state.images[idx].is_resident_on(key))
            }),
            "{label}: all visible tiles must land from off-thread worker"
        );
        rt.invalidate();
        rt.frame(1.0 / 60.0);
        renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, rt);

        let ui = rune_render_core::take_image_upload_thread_counters();
        assert_eq!(ui.textures_created, 0, "{label}: UI thread created textures");
        assert_eq!(ui.texture_writes, 0, "{label}: UI thread wrote textures");
        *total_adopted += ui.textures_adopted;

        let out = target.read(&gpu.device);
        for i in 0..VISIBLE {
            let x = (i as u32) * 64 + 32;
            assert_rgb_near(
                pixel_at(&out, 256, x, 32),
                colors[offset + i],
                &format!("{label} tile {}", offset + i),
            );
        }
    };

    // Scroll forward through all 16 distinct 512x288 tiles.
    for offset in [0usize, 4, 8, 12] {
        verify_window(&mut renderer, &mut rt, &mut total_adopted, offset, "forward fling");
    }
    // Scroll back to 0..4 while still warm in LRU -> draws on first frame with zero UI upload.
    rt.state.offset = 0;
    rt.invalidate();
    rt.frame(0.5);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    let warm_back_ui = rune_render_core::take_image_upload_thread_counters();
    assert_eq!(warm_back_ui.textures_created, 0);
    assert_eq!(warm_back_ui.texture_writes, 0);
    total_adopted += warm_back_ui.textures_adopted;
    let out_warm = target.read(&gpu.device);
    for i in 0..VISIBLE {
        assert_rgb_near(pixel_at(&out_warm, 256, (i as u32) * 64 + 32, 32), colors[i], "warm scroll-back");
    }

    // Evict GPU resident cache, scroll away and back -> re-uploads off-thread with zero UI work.
    rune_render_core::evict_all_resident(key);
    verify_window(&mut renderer, &mut rt, &mut total_adopted, 8, "post-evict away");
    verify_window(&mut renderer, &mut rt, &mut total_adopted, 0, "post-evict scroll-back");

    assert_eq!(rune_image::take_sub_mip_builds_on_current_thread(), 0);
    assert!(total_adopted >= TOTAL as u64, "expected >= {TOTAL} adopted textures, got {total_adopted}");
}

/// Acceptance check #5: a `with_gpu_only(true)` small image on a shared shelf page draws its own
/// pixels across 30 frames of shelf growth (`64 -> 128 -> 256 -> 512` rows), writes its pixels
/// exactly once (copying grown rows instead of re-uploading from CPU), never triggers re-decode,
/// and keeps `decoded_bytes() == 0` from the frame after its first upload.
#[test]
fn gpu_only_small_image_survives_shelf_growth_with_zero_rewrites_and_zero_redecodes() {
    let _serial = lock_gpu_upload_test();
    let Some(gpu) = Gpu::test_headless() else { return };
    let cache = ImageCache::new(Arc::new(|| {}));
    let target_color = [230u8, 60, 190, 255];
    let png = encode_solid_png(32, 32, target_color);
    let pinned = cache.load_with_limits(png, ImageLimits::new().with_gpu_only(true));
    assert_eq!(pinned.wait(), Ok([32, 32]));
    assert_eq!(pinned.decoded_bytes(), 32 * 32 * 4);

    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.attach_gpu(&gpu);
    let mut images = ImageAtlas::default();
    let mut atlas = crate::text::Atlas::new();
    let target = Offscreen::with_format(&gpu.device, 32, 32, OFFSCREEN_FORMAT);

    // Frame 0: initial upload of `pinned` onto shelf page 0 (64 rows).
    let p0 = images.place(pinned.pixels(), [32.0, 32.0]).expect("places pinned");
    assert_eq!(p0.page, 0);
    assert_eq!(images.pages[0].height, 64);
    images.end_frame();
    renderer.upload_images(&gpu.device, &gpu.queue, &mut images);
    assert_eq!(
        pinned.decoded_bytes(),
        0,
        "decoded_bytes must drop to 0 immediately after first upload (no deferred release)"
    );

    let draw_pinned = |r: &mut Renderer, _imgs: &mut ImageAtlas, ta: &mut crate::text::Atlas, placed: crate::pixels::Placed| {
        let inst = crate::render::Instance {
            rect: [0.0, 0.0, 32.0, 32.0],
            radii: [0.0; 4],
            fill: [0.0, 0.0, 0.0, 1.0],
            border: [0.0; 4],
            params: [
                placed.page as f32,
                crate::render::KIND_IMAGE,
                crate::render::instance::shader_consts::IMAGE_FLAG_PREMULTIPLIED as f32,
                1.0,
            ],
            uv: placed.rect.map(|v| v as f32),
            clip: crate::render::NO_CLIP,
            fade: [0; 4],
        };
        r.prepare(&gpu.device, &gpu.queue, ta, &[inst], (32, 32));
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        r.draw(&mut enc, &target.view, [0.0, 0.0, 0.0, 1.0]);
        target.copy(&mut enc);
        r.submit(&gpu.queue, enc);
        target.read(&gpu.device)
    };

    let out0 = draw_pinned(&mut renderer, &mut images, &mut atlas, p0);
    assert_rgb_near(pixel_at(&out0, 32, 16, 16), target_color, "frame 0 pinned");

    // Frames 1..=30: keep `pinned` alive and place 30 distinct 128x128 small images on the same
    // shelf page, forcing multiple power-of-two height growths (64 -> 128 -> 256 -> 512).
    let mut extras = Vec::new();
    let _reset = rune_render_core::take_image_upload_thread_counters();
    let mut total_growth_copies = 0u64;
    let mut total_writes = 0u64;
    for i in 0..30u8 {
        let extra = crate::Pixels::from_rgba(128, 128, [i.wrapping_mul(7), 90, 140, 255].repeat(128 * 128));
        let p_pin = images.place(pinned.pixels(), [32.0, 32.0]).expect("pinned stays placed");
        assert_eq!(p_pin, p0);
        for e in &extras {
            assert!(images.place(e, [128.0, 128.0]).is_some());
        }
        assert!(images.place(&extra, [128.0, 128.0]).is_some());
        extras.push(extra);
        images.end_frame();
        renderer.upload_images(&gpu.device, &gpu.queue, &mut images);

        let c = rune_render_core::take_image_upload_thread_counters();
        total_growth_copies += c.gpu_copies;
        total_writes += c.texture_writes;

        assert_eq!(
            pinned.decoded_bytes(),
            0,
            "frame {}: pinned must stay at 0 decoded_bytes without re-decoding on growth",
            i + 1
        );
        let out = draw_pinned(&mut renderer, &mut images, &mut atlas, p_pin);
        assert_rgb_near(pixel_at(&out, 32, 16, 16), target_color, "pinned after shelf growth");
    }

    assert!(
        images.pages[0].height >= 512,
        "expected shelf page 0 to grow >= 512 rows, got {}",
        images.pages[0].height
    );
    assert!(
        total_growth_copies >= 3,
        "expected >= 3 shelf-growth row copies (64->128->256->512), got {total_growth_copies}"
    );
    // Exactly 1 write per newly placed extra image (30 total) — zero re-writes of existing slots!
    assert_eq!(
        total_writes, 30,
        "shelf growth must copy existing rows rather than re-writing them from CPU (got {total_writes} writes for 30 new images)"
    );
}

/// Device loss / Gpu drop immediately invalidates residency without leaking GPU handles, and
/// `CpuPainter` renders standalone images with exact pixel parity.
#[test]
fn device_loss_invalidates_residency_and_cpu_painter_matches_gpu() {
    let _serial = lock_gpu_upload_test();
    let Some(gpu) = Gpu::test_headless() else { return };
    let key = gpu.device_key().as_u64();
    let cache = ImageCache::new(Arc::new(|| {}));
    let color = [90u8, 160, 225, 255];
    let img = cache.rgba(300, 200, color.repeat(300 * 200));
    img.warm();
    assert!(wait_until(Duration::from_secs(5), || img.is_resident_on(key)));

    let mut rt = Runtime::new(
        img.clone(),
        |img, _| el().size(64.0, 64.0).fill(Color::BLACK).pixels(img.pixels()),
        (64.0, 64.0),
        Env::new(true, 1.0),
    );
    rt.set_srgb_blend(true);
    rt.frame(0.0);

    // CpuPainter renders the standalone page cleanly.
    let mut cpu_bgra = vec![0u8; 64 * 64 * 4];
    let scene = cpu_boot::Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (64, 64), [0.0; 4])
        .srgb_blend(true);
    cpu_boot::CpuPainter::new(1)
        .paint(&scene, &mut cpu_boot::Target::new(&mut cpu_bgra, 64, 64))
        .expect("CpuPainter paints standalone image");
    let at = (32 * 64 + 32) * 4;
    let cpu_rgba = [cpu_bgra[at + 2], cpu_bgra[at + 1], cpu_bgra[at], cpu_bgra[at + 3]];
    assert_rgb_near(cpu_rgba, color, "CpuPainter standalone readback");

    // Device loss evicts residency immediately.
    gpu.mark_lost();
    assert!(
        !img.is_resident_on(key),
        "device loss must immediately clear Image::is_resident"
    );
}

/// Second `warm()` on an already-resident `with_gpu_only(true)` image is a no-op that keeps
/// `decoded_bytes() == 0`, and `CpuPainter` reloads and paints the same `with_gpu_only(true)`
/// standalone image with exact pixel parity against the GPU.
#[test]
fn second_warm_keeps_gpu_only_zero_ram_and_cpu_painter_matches_gpu() {
    let _serial = lock_gpu_upload_test();
    let Some(gpu) = Gpu::test_headless() else { return };
    let key = gpu.device_key().as_u64();
    let wakes = Arc::new(AtomicUsize::new(0));
    let w = Arc::clone(&wakes);
    let cache = ImageCache::new(Arc::new(move || {
        w.fetch_add(1, Ordering::Relaxed);
    }));

    let color = [180u8, 70, 220, 255];
    let png = encode_solid_png(300, 200, color);
    let img = cache.load_with_limits(png, ImageLimits::new().with_gpu_only(true));
    assert_eq!(img.wait(), Ok([300, 200]));
    assert!(
        wait_until(Duration::from_secs(5), || wakes.load(Ordering::Acquire) >= 1),
        "initial decode must fire cache waker"
    );

    let wakes_after_decode = wakes.load(Ordering::Acquire);
    img.warm();
    assert!(
        wait_until(Duration::from_secs(5), || {
            img.is_resident()
                && img.is_resident_on(key)
                && img.decoded_bytes() == 0
                && wakes.load(Ordering::Acquire) > wakes_after_decode
        }),
        "warmed gpu_only image must become resident, release CPU RAM, and wake"
    );

    // Second warm() must not reload discarded CPU pixels or trigger a reload wake.
    let wakes_after_warm = wakes.load(Ordering::Acquire);
    img.warm();
    assert!(img.is_resident_on(key));
    assert_eq!(
        img.decoded_bytes(),
        0,
        "second warm() on resident gpu_only image must keep decoded_bytes == 0"
    );
    assert_eq!(wakes.load(Ordering::Acquire), wakes_after_warm);

    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.attach_gpu(&gpu);
    let mut rt = Runtime::new(
        img.clone(),
        |img, _| el().size(64.0, 64.0).fill(Color::BLACK).pixels(img.pixels()),
        (64.0, 64.0),
        Env::new(true, 1.0),
    );
    rt.images.set_gpu_device_key(Some(key));
    rt.set_srgb_blend(true);
    let target = Offscreen::with_format(&gpu.device, 64, 64, OFFSCREEN_FORMAT);

    let _reset_gpu = rune_render_core::take_image_upload_thread_counters();
    let _reset_mip = rune_image::take_sub_mip_builds_on_current_thread();

    rt.frame(0.0);
    assert!(
        rt.instances.iter().any(|i| i.kind() == Some(crate::render::Kind::Image)),
        "resident gpu_only standalone image must emit a KIND_IMAGE instance on frame 0"
    );
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    let ui = rune_render_core::take_image_upload_thread_counters();
    let ui_mips = rune_image::take_sub_mip_builds_on_current_thread();
    assert_eq!(ui.textures_created, 0, "UI thread must create 0 textures for warmed gpu_only image");
    assert_eq!(ui.texture_writes, 0, "UI thread must perform 0 writes for warmed gpu_only image");
    assert_eq!(ui_mips, 0, "UI thread must build 0 sub-mips for warmed gpu_only image");
    assert_eq!(ui.textures_adopted, 1, "UI thread must adopt warmed gpu_only texture in O(1)");
    let gpu_out = target.read(&gpu.device);
    let gpu_rgba = pixel_at(&gpu_out, 64, 32, 32);
    assert_rgb_near(gpu_rgba, color, "GPU gpu_only standalone readback");
    assert_eq!(img.decoded_bytes(), 0);

    // CpuPainter falls back to read_page_rgba(), triggers async reload, and then paints exact pixels.
    let mut painter = cpu_boot::CpuPainter::new(1);
    let mut cpu_bgra = vec![0u8; 64 * 64 * 4];
    let scene1 = cpu_boot::Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (64, 64), [0.0; 4])
        .srgb_blend(true);
    painter
        .paint(&scene1, &mut cpu_boot::Target::new(&mut cpu_bgra, 64, 64))
        .expect("CpuPainter triggers gpu_only standalone reload");
    assert!(
        wait_until(Duration::from_secs(5), || img.decoded_bytes() > 0),
        "CpuPainter read_page_rgba() must reload released gpu_only standalone image"
    );
    let scene2 = cpu_boot::Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (64, 64), [0.0; 4])
        .srgb_blend(true);
    painter
        .paint(&scene2, &mut cpu_boot::Target::new(&mut cpu_bgra, 64, 64))
        .expect("CpuPainter paints reloaded gpu_only standalone image");
    let at = (32 * 64 + 32) * 4;
    let cpu_rgba = [cpu_bgra[at + 2], cpu_bgra[at + 1], cpu_bgra[at], cpu_bgra[at + 3]];
    assert_rgb_near(cpu_rgba, gpu_rgba, "CpuPainter gpu_only standalone parity with GPU");
}

/// An unbudgeted standalone image evicted while its view is hidden draws on the very first frame
/// its view returns, restores `is_resident_on` without building sub-mips on the UI thread, and
/// avoids a duplicate upload on the following frame (#13087).
#[test]
fn evicted_hidden_standalone_image_draws_on_first_return_frame() {
    let _serial = lock_gpu_upload_test();
    let Some(gpu) = Gpu::test_headless() else { return };
    let key = gpu.device_key().as_u64();
    let cache = ImageCache::new(Arc::new(|| {}));
    let w = rune_image::STANDALONE_IMAGE_THRESHOLD + 64;
    let color = [50u8, 200, 120, 255];
    let img = cache.rgba(w, 128, color.repeat((w * 128) as usize));
    assert_eq!(img.wait(), Ok([w, 128]));

    struct State {
        img: Image,
        visible: bool,
    }
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.attach_gpu(&gpu);
    let mut rt = Runtime::new(
        State { img: img.clone(), visible: true },
        |s, _| {
            let root = el().size(64.0, 64.0).fill(Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 });
            if s.visible { root.pixels(s.img.pixels()) } else { root }
        },
        (64.0, 64.0),
        Env::new(true, 1.0),
    );
    rt.images.set_backing(Backing::Gpu);
    rt.images.set_gpu_device_key(Some(key));
    let target = Offscreen::with_format(&gpu.device, 64, 64, OFFSCREEN_FORMAT);

    // Initial show: uploaded off-thread by the worker (materializing sub-mips there).
    rt.frame(0.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    assert!(wait_until(Duration::from_secs(5), || img.is_resident_on(key)));
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    assert_rgb_near(pixel_at(&target.read(&gpu.device), 64, 32, 32), color, "initial draw");

    // Hide the view, clear the atlas, and evict the shared GPU texture (simulating idle rest).
    rt.state.visible = false;
    rt.invalidate();
    rt.frame(1.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    rt.images.clear();
    renderer.upload_images(&gpu.device, &gpu.queue, &mut rt.images);
    rune_render_core::evict_all_resident(key);
    assert!(!img.is_resident_on(key));

    // Return: the very first frame draws the image immediately and republishes residency.
    let _reset_mip = rune_image::take_sub_mip_builds_on_current_thread();
    rt.state.visible = true;
    rt.invalidate();
    rt.frame(4.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    assert_rgb_near(pixel_at(&target.read(&gpu.device), 64, 32, 32), color, "first return frame");
    assert!(img.is_resident_on(key), "sync re-upload must republish residency");
    assert_eq!(rune_image::take_sub_mip_builds_on_current_thread(), 0);

    // Steady next frame performs zero UI-thread texture creation or writes.
    let _reset_gpu = rune_render_core::take_image_upload_thread_counters();
    rt.invalidate();
    rt.frame(4.0 + 1.0 / 60.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    let ui = rune_render_core::take_image_upload_thread_counters();
    assert_eq!(ui.textures_created, 0);
    assert_eq!(ui.texture_writes, 0);
}