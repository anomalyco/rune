//! End-to-end GPU tests for process-wide GPU image residency budgets (`GpuBudget`, `GpuStats`),
//! global LRU eviction, head/tail non-blank scroll-back, Metal `MTLPurgeableState.volatile` +
//! `empty` purge/reload, multi-window shared budgets, and rest/memory-pressure integration (#6108).

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use crate::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer};
use crate::{
    App, AppSpec, Color, Env, GpuBudget, Image, ImageCache, ImageLimits, Runtime, el, row,
};

static GPU_BUDGET_TEST_LOCK: Mutex<()> = Mutex::new(());

struct GpuBudgetGuard {
    _lock: MutexGuard<'static, ()>,
}

impl GpuBudgetGuard {
    fn lock() -> Self {
        let lock = GPU_BUDGET_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        rune_image::reset_residency_for_test();
        Self { _lock: lock }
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
    let _guard = GpuBudgetGuard::lock();
    let Some(gpu) = Gpu::test_headless() else { return };
    let dev_key = gpu.device_key().as_u64();

    const HEAD_BYTES: u64 = 192 * 192 * 4;
    const BUDGET: u64 = 20 * HEAD_BYTES;
    ImageCache::set_gpu_budget(Some(GpuBudget { resident: BUDGET, volatile: 0 }));

    let cache = ImageCache::new(Arc::new(|| {}));
    let colors: Vec<[u8; 4]> = (0..20u8)
        .map(|i| [20 + i * 10, 40 + i * 8, 220 - i * 8, 255])
        .collect();
    let imgs: Vec<Image> = colors.iter().map(|&c| load_192_gpu_only(&cache, c)).collect();

    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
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
    let _guard = GpuBudgetGuard::lock();
    let Some(gpu) = Gpu::test_headless() else { return };
    if !rune_gpu::supports_purgeable_textures(&gpu.device) {
        return;
    }
    let dev_key = gpu.device_key().as_u64();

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

    // Frame 1: draw all images synchronously (frame 0) -> all resident during frame 1.
    rt.frame(0.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    assert_eq!(ImageCache::gpu_stats().resident_bytes, (COUNT as u64) * HEAD_BYTES);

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