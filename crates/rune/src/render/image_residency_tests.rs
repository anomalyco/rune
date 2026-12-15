//! End-to-end GPU tests for process-wide GPU image residency budgets (`GpuBudget`, `GpuStats`),
//! global LRU eviction, head/tail non-blank scroll-back, Metal `MTLPurgeableState.volatile` +
//! `empty` purge/reload, multi-window shared budgets, and rest/memory-pressure integration (#6108).

use std::sync::{Arc, RwLockWriteGuard};
use std::time::Duration;

use crate::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer};
use crate::{
    App, AppSpec, Color, Env, GpuBudget, Image, ImageCache, ImageLimits, Runtime, el, row,
};

struct GpuBudgetGuard {
    _scope: rune_image::GpuBudgetTestScopeGuard,
    _lock: RwLockWriteGuard<'static, ()>,
}

impl GpuBudgetGuard {
    fn lock() -> Self {
        let lock = super::image_upload_offthread_tests::lock_gpu_image_test_exclusive();
        let scope = rune_image::enter_gpu_budget_test_scope();
        rune_image::reset_residency_for_test();
        rune_image::set_allowed_gpu_uploaders_for_test(Some(&[]));
        Self { _scope: scope, _lock: lock }
    }

    fn allow_gpus(&self, keys: &[u64]) {
        rune_image::set_allowed_gpu_uploaders_for_test(Some(keys));
    }
}

impl Drop for GpuBudgetGuard {
    fn drop(&mut self) {
        rune_image::reset_residency_for_test();
    }
}

fn encode_solid_png(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut writer = enc.write_header().expect("png header");
    writer
        .write_image_data(&rgba.repeat((w * h) as usize))
        .expect("png body");
    drop(writer);
    out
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

fn load_192_gpu_only(cache: &ImageCache, rgba: [u8; 4]) -> Image {
    let png = encode_solid_png(192, 192, rgba);
    let limits = ImageLimits::new().with_gpu_only(true).with_mips(false);
    let img = cache.load_with_limits(png, limits);
    assert_eq!(img.wait(), Ok([192, 192]));
    img
}

/// Check 1 (live GPU): 20 distinct 192×192 `gpu_only` images drawn under a `20 * 147,456` budget
/// survive 600 empty frames; re-showing image 0 reads back exact pixels on the first frame with
/// 0 texture writes and 0 CPU RAM.
#[test]
fn gpu_residency_kept_across_600_frames_zero_writes_and_exact_pixels() {
    let guard = GpuBudgetGuard::lock();
    let Some(gpu) = Gpu::test_headless() else { return };
    let dev_key = gpu.device_key().as_u64();
    guard.allow_gpus(&[dev_key]);

    const HEAD_BYTES: u64 = 192 * 192 * 4;
    const BUDGET: u64 = 20 * HEAD_BYTES;
    ImageCache::set_gpu_budget(Some(GpuBudget { resident: BUDGET, volatile: 0 }));

    let cache = ImageCache::new(Arc::new(|| {}));
    let colors: Vec<[u8; 4]> = (0..20u8)
        .map(|i| [20 + i * 10, 40 + i * 8, 220 - i * 8, 255])
        .collect();
    let imgs: Vec<Image> = colors.iter().map(|&c| load_192_gpu_only(&cache, c)).collect();

    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.attach_gpu(&gpu);
    let target = Offscreen::with_format(&gpu.device, 192, 192, OFFSCREEN_FORMAT);
    let mut rt = Runtime::new(
        Option::<Image>::None,
        |cur, _| {
            let mut root = el().size(192.0, 192.0).fill(Color::BLACK);
            if let Some(img) = cur {
                root = root.child(el().size(192.0, 192.0).pixels(img.pixels()));
            }
            root
        },
        (192.0, 192.0),
        Env::new(true, 1.0),
    );
    rt.images.set_backing(crate::pixels::Backing::Gpu);
    rt.images.set_gpu_device_key(Some(dev_key));

    // Draw each of images 0..19 until uploaded and rendered.
    for img in &imgs {
        rt.update(|cur, tx| {
            *cur = Some(img.clone());
            tx.instant();
        });
        rt.frame(0.0);
        renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
        if img.decoded_bytes() > 0 {
            assert!(
                wait_until(Duration::from_secs(5), || img.is_resident_on(dev_key)),
                "off-thread upload must complete"
            );
            rt.update(|_, tx| {
                tx.instant();
            });
            rt.frame(0.0);
            renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
        }
        assert_eq!(img.decoded_bytes(), 0);
        assert!(ImageCache::gpu_stats().resident_bytes <= BUDGET);
    }
    assert_eq!(ImageCache::gpu_stats().resident_bytes, BUDGET);

    // Draw nothing for 600 frames (instant unmount so no default exit fade keeps image 19 painted).
    rt.update(|cur, tx| {
        *cur = None;
        tx.instant();
    });
    for _ in 0..600 {
        rt.frame(0.0);
    }
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    assert_eq!(ImageCache::gpu_stats().resident_bytes, BUDGET);

    // Re-show image 0 -> exact pixels on first frame with 0 writes and 0 reloads!
    let _reset = rune_render::take_image_upload_thread_counters();
    rt.update(|cur, tx| {
        *cur = Some(imgs[0].clone());
        tx.instant();
    });
    rt.frame(0.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    let ui = rune_render::take_image_upload_thread_counters();
    assert_eq!(ui.texture_writes, 0, "re-showing resident image must do 0 texture writes");
    assert_eq!(imgs[0].decoded_bytes(), 0, "re-showing resident image must do 0 reloads");
    let out = target.read(&gpu.device);
    assert_rgb_near(pixel_at(&out, 192, 96, 96), colors[0], "re-shown image 0 pixels");
}

/// Check 4 (live Apple Metal / cross-platform): `resident = 0, volatile = N * 147,456` transitions
/// textures to `MTLPurgeableState.volatile`, and after emptying them (`setPurgeableState(.empty)`),
/// re-showing image 0 reloads cleanly and never samples stale/uninitialised texels.
#[test]
fn gpu_residency_metal_volatile_purge_and_reload() {
    let guard = GpuBudgetGuard::lock();
    let Some(gpu) = Gpu::test_headless() else { return };
    if !rune_gpu::supports_purgeable_textures(&gpu.device) {
        return;
    }
    let dev_key = gpu.device_key().as_u64();
    guard.allow_gpus(&[dev_key]);

    const COUNT: usize = 8;
    const HEAD_BYTES: u64 = 192 * 192 * 4;
    ImageCache::set_gpu_budget(Some(GpuBudget {
        resident: 0,
        volatile: (COUNT as u64) * HEAD_BYTES,
    }));

    let cache = ImageCache::new(Arc::new(|| {}));
    let color0 = [210, 60, 45, 255];
    let imgs: Vec<Image> = (0..COUNT)
        .map(|i| {
            let c = if i == 0 { color0 } else { [30 + (i as u8) * 20, 120, 200, 255] };
            load_192_gpu_only(&cache, c)
        })
        .collect();

    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.attach_gpu(&gpu);
    let target = Offscreen::with_format(&gpu.device, 192, 192, OFFSCREEN_FORMAT);
    // Mode: 0 = all images, 1 = nothing, 2 = image 0 full-frame
    let mut rt = Runtime::new(
        (imgs.clone(), 0u8),
        |(list, mode), _| match *mode {
            0 => {
                let mut r = row().size(192.0, 192.0).fill(Color::BLACK);
                for img in list {
                    r = r.child(el().size(24.0, 24.0).pixels(img.pixels()));
                }
                r
            }
            2 => el()
                .size(192.0, 192.0)
                .fill(Color::BLACK)
                .child(el().size(192.0, 192.0).pixels(list[0].pixels())),
            _ => el().size(192.0, 192.0).fill(Color::BLACK),
        },
        (192.0, 192.0),
        Env::new(true, 1.0),
    );
    rt.images.set_backing(crate::pixels::Backing::Gpu);
    rt.images.set_gpu_device_key(Some(dev_key));

    // Wait for off-thread head uploads kicked off by decode to publish on `dev_key` before Frame 1.
    let expected_bytes = (COUNT as u64) * HEAD_BYTES;
    assert!(
        wait_until(Duration::from_secs(5), || {
            let stats = ImageCache::gpu_stats();
            stats.resident_bytes + stats.volatile_bytes == expected_bytes
                && imgs.iter().all(|img| img.is_resident_on(dev_key))
        }),
        "all {COUNT} gpu_only heads must publish before Frame 1 residency assertion"
    );

    // Frame 1: draw all images -> all resident during frame 1.
    rt.frame(0.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    assert_eq!(ImageCache::gpu_stats().resident_bytes, expected_bytes);

    // Frame 2: draw nothing (instant unmount so no default opacity exit fade keeps heads painted
    // at dt = 0.0) -> all transition to Volatile (`MTLPurgeableState.volatile`).
    rt.update(|(_, mode), tx| {
        *mode = 1;
        tx.instant();
    });
    rt.frame(0.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    assert_eq!(ImageCache::gpu_stats().resident_bytes, 0);
    assert_eq!(ImageCache::gpu_stats().volatile_bytes, (COUNT as u64) * HEAD_BYTES);

    // Empty all volatile Metal textures via `setPurgeableState(.empty)`.
    assert_eq!(rune_image::purge_all_volatile_for_test(), COUNT);

    // Re-show image 0 on the SAME runtime: first frame sees Empty -> triggers reload, never draws stale pixels.
    rt.update(|(_, mode), tx| {
        *mode = 2;
        tx.instant();
    });
    rt.frame(0.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);

    // Wait for reload + off-thread upload to complete, then draw and verify exact pixels.
    assert!(
        wait_until(Duration::from_secs(5), || imgs[0].is_resident_on(dev_key)),
        "emptied volatile gpu_only image must reload and re-upload"
    );
    rt.update(|_, tx| {
        tx.instant();
    });
    rt.frame(0.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    let out = target.read(&gpu.device);
    assert_rgb_near(pixel_at(&out, 192, 96, 96), color0, "reloaded image 0 after Metal empty purge");
}

/// Verifies `App::image_gpu_budget` wires cleanly into `ImageCache::gpu_budget()`.
#[test]
fn app_builder_sets_process_wide_image_gpu_budget() {
    let _guard = GpuBudgetGuard::lock();
    let budget = GpuBudget { resident: 48 * 1024 * 1024, volatile: 96 * 1024 * 1024 };
    let spec = AppSpec::new("Photos", (320.0, 240.0), || (), |_, _| el());
    let _app = App::new(spec).image_gpu_budget(Some(budget));
    assert_eq!(ImageCache::gpu_budget(), Some(budget));
    let spec2 = AppSpec::new("Reset", (320.0, 240.0), || (), |_, _| el());
    let _app2 = App::new(spec2).image_gpu_budget(None);
    assert_eq!(ImageCache::gpu_budget(), None);
}

/// Acceptance checks #1, #2, #3, #5, #6, #7 (#6505) on a live GPU:
/// - Steady frames visit 0 pages in `upload_images` and perform 0 UI-thread texture creates/writes.
/// - Two windows share ONE device tail pool (`GpuStats::tail_bytes` unchanged across windows).
/// - `GpuStats::tail_bytes` is reported apart from `resident_bytes` and drops to 0 when handles drop.
/// - After evicting all heads, both windows draw the exact colored tails (never blank).
/// - On Apple Silicon native Metal, zero `MTLBlitCommandEncoder`s are opened for image uploads.
#[test]
fn gpu_budget_shared_tails_zero_ui_writes_o_changed_steady_frame_and_two_windows() {
    let guard = GpuBudgetGuard::lock();
    let Some(gpu) = Gpu::test_headless() else { return };
    let dev_key = gpu.device_key().as_u64();
    guard.allow_gpus(&[dev_key]);

    const COUNT: usize = 32;
    let wakes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let w = Arc::clone(&wakes);
    let cache = ImageCache::new(Arc::new(move || {
        w.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }));

    // Tight head budget holding ~8 heads while 32 multi-mip 256×256 gpu_only images load.
    let head_bytes = rune_image::rgba_head_bytes([256, 256], 9);
    let budget = 8 * head_bytes;
    ImageCache::set_gpu_budget(Some(GpuBudget { resident: budget, volatile: 0 }));

    let blits_before = rune_gpu::metal_device_blit_encoders_created(&gpu.device);
    let colors: Vec<[u8; 4]> = (0..COUNT)
        .map(|i| [40 + ((i * 19) % 200) as u8, 60 + ((i * 29) % 180) as u8, 220 - ((i * 5) % 180) as u8, 255])
        .collect();
    let limits = ImageLimits::new().with_gpu_only(true);
    let mut imgs: Vec<Image> = colors
        .iter()
        .map(|&c| {
            let png = encode_solid_png(256, 256, c);
            cache.load_with_limits(png, limits)
        })
        .collect();

    for img in &imgs {
        assert_eq!(img.wait(), Ok([256, 256]));
        assert!(img.is_ready());
    }
    // Wait until all 32 tails + queued heads finish releasing CPU bytes.
    assert!(
        wait_until(Duration::from_secs(5), || {
            imgs.iter().all(|img| img.decoded_bytes() == 0)
        }),
        "all gpu_only images must release CPU bytes after off-thread upload"
    );

    let stats_after_load = ImageCache::gpu_stats();
    assert!(
        stats_after_load.tail_bytes > 0,
        "device-shared tail pool must report non-zero tail_bytes apart from resident_bytes"
    );
    assert!(
        stats_after_load.resident_bytes <= budget,
        "resident head bytes {} must stay within budget {budget}",
        stats_after_load.resident_bytes
    );

    // Two independent windows (Renderer + Runtime) drawing a subset of the same images.
    let make_window = |list: Vec<Image>| {
        let mut rt = Runtime::new(
            list,
            |items, _| {
                let mut r = row().size(256.0, 64.0).fill(Color::BLACK);
                for img in items {
                    r = r.child(el().size(64.0, 64.0).pixels(img.pixels()));
                }
                r
            },
            (256.0, 64.0),
            Env::new(true, 1.0),
        );
        rt.images.set_backing(crate::pixels::Backing::Gpu);
        rt.images.set_gpu_device_key(Some(dev_key));
        rt
    };

    let mut r_a = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    r_a.attach_gpu(&gpu);
    let mut r_b = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    r_b.attach_gpu(&gpu);
    let target_a = Offscreen::with_format(&gpu.device, 256, 64, OFFSCREEN_FORMAT);
    let target_b = Offscreen::with_format(&gpu.device, 256, 64, OFFSCREEN_FORMAT);
    let mut rt_a = make_window(imgs[0..4].to_vec());
    let mut rt_b = make_window(imgs[0..4].to_vec());

    if rune_gpu::uses_shared_textures(&gpu.device) {
        assert_eq!(
            rune_gpu::metal_device_blit_encoders_created(&gpu.device),
            blits_before,
            "all 32 off-thread Shared Metal head & tail uploads must open 0 MTLBlitCommandEncoders"
        );
    }

    // First draw in BOTH windows: 0 UI-thread texture creates, 0 UI-thread writes, and 0 upload blits!
    let _reset = rune_render::take_image_upload_thread_counters();
    rt_a.frame(0.0);
    r_a.upload_images(&gpu.device, &gpu.queue, &mut rt_a.images);
    rt_b.frame(0.0);
    r_b.upload_images(&gpu.device, &gpu.queue, &mut rt_b.images);
    if rune_gpu::uses_shared_textures(&gpu.device) {
        assert_eq!(
            rune_gpu::metal_device_blit_encoders_created(&gpu.device),
            blits_before,
            "binding shared tails & heads in both windows must open 0 MTLBlitCommandEncoders"
        );
    }
    r_a.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target_a, &mut rt_a);
    r_b.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target_b, &mut rt_b);
    let first_ui = rune_render::take_image_upload_thread_counters();
    assert_eq!(first_ui.textures_created, 0, "UI thread must create 0 image textures");
    assert_eq!(first_ui.texture_writes, 0, "UI thread must run 0 image texture writes");

    // Two windows share ONE device tail pool (tail_bytes unchanged!).
    assert_eq!(
        ImageCache::gpu_stats().tail_bytes,
        stats_after_load.tail_bytes,
        "two windows must share one copy of the device tail pool"
    );

    // Steady frame in window A: 0 pages visited in `upload_images` and 0 slot scans!
    let visits_before = rt_a.images.slot_visits();
    let _reset2 = rune_render::take_image_upload_thread_counters();
    rt_a.frame(1.0 / 60.0);
    r_a.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target_a, &mut rt_a);
    let steady_ui = rune_render::take_image_upload_thread_counters();
    assert_eq!(steady_ui.upload_pages_visited, 0, "steady frame must visit 0 image pages");
    assert_eq!(steady_ui.textures_created, 0);
    assert_eq!(steady_ui.texture_writes, 0);
    assert_eq!(rt_a.images.slot_visits() - visits_before, 0);

    // Verify exact non-blank pixels in BOTH windows (even for evicted image 0 -> draws tail!).
    let out_a = target_a.read(&gpu.device);
    let out_b = target_b.read(&gpu.device);
    for i in 0..4 {
        let x = (i as u32) * 64 + 32;
        assert_rgb_near(pixel_at(&out_a, 256, x, 32), colors[i], &format!("win A tile {i}"));
        assert_rgb_near(pixel_at(&out_b, 256, x, 32), colors[i], &format!("win B tile {i}"));
    }

    if rune_gpu::uses_shared_textures(&gpu.device) {
        // Exactly 3 blits across the whole test: one `Offscreen::copy` readback per
        // `render_runtime_to_offscreen` call (r_a frame 0, r_b frame 0, r_a steady frame) —
        // zero image-upload or draw-path `MTLBlitCommandEncoder`s!
        assert_eq!(
            rune_gpu::metal_device_blit_encoders_created(&gpu.device) - blits_before,
            3,
            "only the 3 Offscreen::copy readbacks may open MTLBlitCommandEncoders (0 for image uploads/draws)"
        );
    }

    // Dropping every image handle frees the device tail pool immediately.
    drop(rt_a);
    drop(rt_b);
    drop(r_a);
    drop(r_b);
    imgs.clear();
    assert_eq!(ImageCache::gpu_stats().tail_bytes, 0);
    assert_eq!(ImageCache::gpu_stats().resident_bytes, 0);
}

/// Verifies batched off-thread upload encoder coalescing on non-Shared backends (and zero blits on
/// Apple Silicon Shared Metal) when warming multiple images concurrently.
#[test]
fn batched_offthread_uploads_coalesce_command_encoders() {
    let guard = GpuBudgetGuard::lock();
    let Some(gpu) = Gpu::test_headless() else { return };
    let dev_key = gpu.device_key().as_u64();
    guard.allow_gpus(&[dev_key]);

    let cache = ImageCache::new(Arc::new(|| {}));
    const N: usize = 12;
    let imgs: Vec<Image> = (0..N)
        .map(|i| {
            let c = [30 + (i as u8) * 15, 100, 200 - (i as u8) * 10, 255];
            let img = cache.rgba(128, 128, c.repeat(128 * 128));
            assert_eq!(img.wait(), Ok([128, 128]));
            img
        })
        .collect();

    let blits_before = rune_gpu::metal_device_blit_encoders_created(&gpu.device);
    let enc_before = rune_render::upload_encoders_submitted();
    for img in &imgs {
        img.warm();
    }
    assert!(
        wait_until(Duration::from_secs(5), || {
            imgs.iter().all(|img| img.is_resident_on(dev_key))
        }),
        "all warmed images must become resident"
    );

    if rune_gpu::uses_shared_textures(&gpu.device) {
        assert_eq!(
            rune_gpu::metal_device_blit_encoders_created(&gpu.device),
            blits_before,
            "Shared Metal path must open 0 blit encoders"
        );
    } else {
        let enc_used = rune_render::upload_encoders_submitted() - enc_before;
        assert!(
            enc_used >= 1 && enc_used <= N as u64,
            "non-Shared worker must upload through batched CommandEncoders (got {enc_used} for {N} images)"
        );
    }
}

/// Per-slot tail reuse by GPU submission serial (#6559): freeing half the slots on a full
/// 256×256 RGBA8 tail page while newer frames keep sampling the remaining live slots reclaims
/// the freed slots once their captured submission completes — zero overflow tail pages allocated!
#[test]
fn tail_pool_reuses_freed_slots_by_submission_serial_during_active_scroll() {
    let guard = GpuBudgetGuard::lock();
    let Some(gpu) = Gpu::test_headless() else { return };
    guard.allow_gpus(&[gpu.device_key().as_u64()]);

    // Tiny head budget so all draws sample the shared 256×256 RGBA8 tail pool (16 × 64×64 slots).
    ImageCache::set_gpu_budget(Some(GpuBudget {
        resident: 64 * 1024,
        volatile: 0,
    }));

    let cache = ImageCache::new(Arc::new(|| {}));
    let load_128 = |rgba: [u8; 4]| -> Image {
        let img = cache.load_with_limits(
            encode_solid_png(128, 128, rgba),
            ImageLimits::new().with_gpu_only(true),
        );
        assert_eq!(img.wait(), Ok([128, 128]));
        assert!(img.is_ready());
        img
    };

    // Fill all 16 64×64 slots on page 0 (256×256 RGBA8 = 262,144 B).
    let mut imgs: Vec<Image> = (0..16u8)
        .map(|i| load_128([30 + i * 12, 80 + i * 8, 220 - i * 10, 255]))
        .collect();
    const ONE_TAIL_PAGE: u64 = 256 * 256 * 4;
    assert_eq!(
        ImageCache::gpu_stats().tail_bytes,
        ONE_TAIL_PAGE,
        "16 64×64 tails must fill exactly one 256×256 RGBA8 tail page"
    );

    let dev_key = gpu.device_key().as_u64();
    let mut rt = Runtime::new(
        imgs.clone(),
        |items, _| {
            let mut r = row().size(512.0, 64.0).fill(Color::BLACK);
            for img in items {
                r = r.child(el().size(32.0, 32.0).pixels(img.pixels()));
            }
            r
        },
        (512.0, 64.0),
        Env::new(true, 1.0),
    );
    rt.images.set_backing(crate::pixels::Backing::Gpu);
    rt.images.set_gpu_device_key(Some(dev_key));
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.attach_gpu(&gpu);
    let target = Offscreen::with_format(&gpu.device, 512, 64, OFFSCREEN_FORMAT);

    // Frame 1 (serial 1): submit draw sampling all 16 slots on tail page 0 without waiting yet.
    rt.frame(0.0);
    renderer.upload_images(&gpu.device, &gpu.queue, &mut rt.images);
    renderer.prepare(
        &gpu.device,
        &gpu.queue,
        &mut rt.text.atlas,
        &rt.instances,
        (512, 64),
    );
    let mut enc1 = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc1, &target.view, [0.0, 0.0, 0.0, 1.0]);
    renderer.submit(&gpu.queue, enc1);

    // Immediately drop the first 8 images (capturing serial 1's fence while page 0 may be busy),
    // then encode frame 2 sampling the remaining 8 slots on page 0 WITHOUT submitting enc2 yet so
    // page 0 stays non-idle (`uses.active > 0`) even after serial 1 completes on the GPU!
    imgs.drain(0..8);
    rt.state = imgs.clone();
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    renderer.upload_images(&gpu.device, &gpu.queue, &mut rt.images);
    renderer.prepare(
        &gpu.device,
        &gpu.queue,
        &mut rt.text.atlas,
        &rt.instances,
        (512, 64),
    );
    let mut enc2 = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc2, &target.view, [0.0, 0.0, 0.0, 1.0]);

    // Wait for serial 1 to finish while enc2 still keeps tail page 0 non-idle!
    gpu.device.poll(rune_gpu::PollType::wait_indefinitely()).ok();

    // Load 8 brand-new images while enc2 holds page 0 non-idle: the 8 slots freed after serial 1
    // must reclaim by submission serial and reuse page 0 with 0 overflow tail pages!
    let new_colors: [[u8; 4]; 8] = [
        [240, 20, 20, 255],
        [20, 240, 20, 255],
        [20, 20, 240, 255],
        [240, 240, 20, 255],
        [240, 20, 240, 255],
        [20, 240, 240, 255],
        [200, 120, 40, 255],
        [120, 40, 200, 255],
    ];
    let new_imgs: Vec<Image> = new_colors.iter().map(|&c| load_128(c)).collect();
    assert_eq!(
        ImageCache::gpu_stats().tail_bytes,
        ONE_TAIL_PAGE,
        "freed tail slots must be reused on page 0 by submission serial without allocating an overflow page"
    );

    // Finish frame 2 cleanly, then draw the 8 newly packed images and verify exact pixels.
    renderer.submit(&gpu.queue, enc2);
    rt.state = new_imgs;
    rt.invalidate();
    rt.frame(2.0 / 60.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    let out = target.read(&gpu.device);
    for (i, &want) in new_colors.iter().enumerate() {
        let x = (i as u32) * 32 + 16;
        assert_rgb_near(pixel_at(&out, 512, x, 16), want, &format!("reused tail slot {i}"));
    }

    drop(rt);
    drop(renderer);
    imgs.clear();
    assert_eq!(ImageCache::gpu_stats().tail_bytes, 0);
}

/// Adopting a `SharedTailPageRef` published by one GPU device/backend (e.g. native Metal
/// `test_headless()`) on a different GPU device/backend (e.g. wgpu-core `test_headless_wgpu()`)
/// must reject the mismatched `device_key` and fall through cleanly to synchronous upload instead
/// of binding a foreign `wgpu::Texture` (`DispatchTextureView is not core`).
#[test]
fn foreign_device_shared_tail_page_falls_back_cleanly_without_cross_backend_bind() {
    let guard = GpuBudgetGuard::lock();
    let Some(gpu_a) = Gpu::test_headless() else { return };
    let Some(gpu_b) = Gpu::test_headless_wgpu() else { return };
    let key_a = gpu_a.device_key().as_u64();
    guard.allow_gpus(&[key_a]);

    ImageCache::set_gpu_budget(Some(GpuBudget {
        resident: 64 * 1024,
        volatile: 0,
    }));

    let cache = ImageCache::new(Arc::new(|| {}));
    let color = [220u8, 70, 50, 255];
    let img = cache.load_with_limits(encode_solid_png(128, 128, color), ImageLimits::new());
    assert_eq!(img.wait(), Ok([128, 128]));
    assert!(img.is_ready());

    let mut images = crate::pixels::ImageAtlas::default();
    images.set_backing(crate::pixels::Backing::Gpu);
    images.set_gpu_device_key(Some(key_a));
    let placed = images
        .place(img.pixels(), [32.0, 32.0])
        .expect("places device-A shared tail");
    assert!(
        images.pages[placed.page]
            .shared_tail_ref()
            .is_some_and(|r| r.device_key == key_a),
        "tail page must belong to gpu_a before foreign-device upload"
    );
    images.end_frame();

    let mut renderer_b = Renderer::new(&gpu_b.device, OFFSCREEN_FORMAT);
    renderer_b.attach_gpu(&gpu_b);
    let mut atlas = crate::text::Atlas::new();
    let target_b = Offscreen::with_format(&gpu_b.device, 64, 64, OFFSCREEN_FORMAT);

    // Must not bind gpu_a's texture onto gpu_b's device; falls through cleanly to sync upload.
    renderer_b.upload_images(&gpu_b.device, &gpu_b.queue, &mut images);
    let inst = crate::render::Instance {
        rect: [0.0, 0.0, 64.0, 64.0],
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
    renderer_b.prepare(&gpu_b.device, &gpu_b.queue, &mut atlas, &[inst], (64, 64));
    let mut enc = gpu_b.device.create_command_encoder(&Default::default());
    renderer_b.draw(&mut enc, &target_b.view, [0.0, 0.0, 0.0, 1.0]);
    target_b.copy(&mut enc);
    renderer_b.submit(&gpu_b.queue, enc);
    let out = target_b.read(&gpu_b.device);
    assert_rgb_near(
        pixel_at(&out, 64, 32, 32),
        color,
        "foreign-device shared tail fallback pixels",
    );
}

/// Foreign-device `SharedTailPageRef` holding a block-compressed (`ASTC 4x4`) tail must fall
/// through to `upload_block_tail_page` and populate real pixels on the replacement texture
/// (native ASTC or software RGBA8 fallback) instead of leaving it blank.
#[test]
fn foreign_device_shared_block_tail_page_falls_back_cleanly() {
    let guard = GpuBudgetGuard::lock();
    let Some(gpu_a) = Gpu::test_headless() else { return };
    let Some(gpu_b) = Gpu::test_headless_wgpu() else { return };
    let key_a = gpu_a.device_key().as_u64();
    guard.allow_gpus(&[key_a]);

    ImageCache::set_gpu_budget(Some(GpuBudget {
        resident: 64 * 1024,
        volatile: 0,
    }));

    let color = [60u8, 195, 110, 255];
    let mut blk = [0u8; 16];
    blk[0..8].copy_from_slice(&0xFFFF_FFFF_FFFF_FDFCu64.to_le_bytes());
    let srgb_u16 = |c: u8| -> u16 { (u16::from(c) << 8) | 0x80 };
    blk[8..10].copy_from_slice(&srgb_u16(color[0]).to_le_bytes());
    blk[10..12].copy_from_slice(&srgb_u16(color[1]).to_le_bytes());
    blk[12..14].copy_from_slice(&srgb_u16(color[2]).to_le_bytes());
    blk[14..16].copy_from_slice(&(((u16::from(color[3])) << 8) | u16::from(color[3])).to_le_bytes());

    let mut levels: Vec<Arc<[u8]>> = Vec::new();
    let (mut w, mut h) = (128u32, 128u32);
    loop {
        let count = (w.div_ceil(4) * h.div_ceil(4)) as usize;
        levels.push(Arc::from(blk.repeat(count)));
        if w == 1 && h == 1 {
            break;
        }
        w = (w / 2).max(1);
        h = (h / 2).max(1);
    }

    let cache = ImageCache::new(Arc::new(|| {}));
    let img = cache.blocks(
        [0x69; 32],
        crate::Blocks {
            format: crate::BlockFormat::Astc { w: 4, h: 4 },
            size: [128, 128],
            levels,
            gamut: crate::ColorGamut::Srgb,
            srgb: true,
            premultiplied: true,
        },
    );
    assert_eq!(img.wait(), Ok([128, 128]));
    assert!(
        wait_until(Duration::from_secs(5), || img.is_ready()),
        "block tail must publish on gpu_a"
    );

    let mut images = crate::pixels::ImageAtlas::default();
    images.set_backing(crate::pixels::Backing::Gpu);
    images.set_gpu_device_key(Some(key_a));
    let placed = images
        .place(img.pixels(), [32.0, 32.0])
        .expect("places device-A shared block tail");
    assert!(
        images.pages[placed.page]
            .shared_tail_ref()
            .is_some_and(|r| r.device_key == key_a),
        "block tail page must belong to gpu_a before foreign-device upload"
    );
    assert!(
        matches!(
            images.pages[placed.page].tail_meta(),
            Some(rune_image::TailPageMeta::Block { .. })
        ),
        "expected block tail page metadata"
    );
    images.end_frame();

    let mut renderer_b = Renderer::new(&gpu_b.device, OFFSCREEN_FORMAT);
    renderer_b.attach_gpu(&gpu_b);
    let mut atlas = crate::text::Atlas::new();
    let target_b = Offscreen::with_format(&gpu_b.device, 64, 64, OFFSCREEN_FORMAT);

    renderer_b.upload_images(&gpu_b.device, &gpu_b.queue, &mut images);
    let inst = crate::render::Instance {
        rect: [0.0, 0.0, 64.0, 64.0],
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
    renderer_b.prepare(&gpu_b.device, &gpu_b.queue, &mut atlas, &[inst], (64, 64));
    let mut enc = gpu_b.device.create_command_encoder(&Default::default());
    renderer_b.draw(&mut enc, &target_b.view, [0.0, 0.0, 0.0, 1.0]);
    target_b.copy(&mut enc);
    renderer_b.submit(&gpu_b.queue, enc);
    let out = target_b.read(&gpu_b.device);
    assert_rgb_near(
        pixel_at(&out, 64, 32, 32),
        color,
        "foreign-device shared block tail fallback pixels",
    );
}

/// Foreign-device `SharedTailPageRef` for a `with_gpu_only(true)` image whose CPU pixels were
/// already released must request an async reload on frame 1, keep the page queued for retry, and
/// recover exact pixels on frame 2 without panicking or staying blank.
#[test]
fn foreign_device_shared_gpu_only_tail_reloads_and_recovers_pixels() {
    let guard = GpuBudgetGuard::lock();
    let Some(gpu_a) = Gpu::test_headless() else { return };
    let Some(gpu_b) = Gpu::test_headless_wgpu() else { return };
    let key_a = gpu_a.device_key().as_u64();
    guard.allow_gpus(&[key_a]);

    ImageCache::set_gpu_budget(Some(GpuBudget {
        resident: 64 * 1024,
        volatile: 0,
    }));

    let cache = ImageCache::new(Arc::new(|| {}));
    let color = [55u8, 130, 230, 255];
    let img = cache.load_with_limits(
        encode_solid_png(128, 128, color),
        ImageLimits::new().with_gpu_only(true),
    );
    assert_eq!(img.wait(), Ok([128, 128]));
    assert!(img.is_ready());
    assert!(
        wait_until(Duration::from_secs(5), || img.decoded_bytes() == 0),
        "gpu_only image must release CPU bytes after gpu_a tail upload"
    );

    let mut images = crate::pixels::ImageAtlas::default();
    images.set_backing(crate::pixels::Backing::Gpu);
    images.set_gpu_device_key(Some(key_a));
    let placed = images
        .place(img.pixels(), [32.0, 32.0])
        .expect("places device-A gpu_only shared tail");
    assert!(
        images.pages[placed.page]
            .shared_tail_ref()
            .is_some_and(|r| r.device_key == key_a),
        "gpu_only tail page must belong to gpu_a"
    );
    images.end_frame();

    let mut renderer_b = Renderer::new(&gpu_b.device, OFFSCREEN_FORMAT);
    renderer_b.attach_gpu(&gpu_b);
    let mut atlas = crate::text::Atlas::new();
    let target_b = Offscreen::with_format(&gpu_b.device, 64, 64, OFFSCREEN_FORMAT);

    // Frame 1: foreign shared tail sees released CPU pixels -> schedules reload and queues retry.
    renderer_b.upload_images(&gpu_b.device, &gpu_b.queue, &mut images);
    assert!(
        wait_until(Duration::from_secs(5), || img.decoded_bytes() > 0),
        "foreign-device fallback must trigger async reload for released gpu_only image"
    );

    // Frame 2: retry uploads reloaded pixels onto gpu_b's texture and releases CPU bytes again.
    renderer_b.upload_images(&gpu_b.device, &gpu_b.queue, &mut images);
    assert_eq!(
        img.decoded_bytes(),
        0,
        "recovered gpu_only fallback upload must release reloaded CPU pixels"
    );
    let inst = crate::render::Instance {
        rect: [0.0, 0.0, 64.0, 64.0],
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
    renderer_b.prepare(&gpu_b.device, &gpu_b.queue, &mut atlas, &[inst], (64, 64));
    let mut enc = gpu_b.device.create_command_encoder(&Default::default());
    renderer_b.draw(&mut enc, &target_b.view, [0.0, 0.0, 0.0, 1.0]);
    target_b.copy(&mut enc);
    renderer_b.submit(&gpu_b.queue, enc);
    let out = target_b.read(&gpu_b.device);
    assert_rgb_near(
        pixel_at(&out, 64, 32, 32),
        color,
        "reloaded foreign-device gpu_only tail pixels",
    );
}
