//! Tests for synchronous CPU subtree capture of released `gpu_only` images.

#![cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use rune_image::pixels::{Backing, ImageAtlas, Placed};
use rune_image::{ImageCache, ImageLimits, Pixels};
use rune_paint::{Instance, KIND_IMAGE, NO_CLIP, SubtreeCapture, shader_consts as sc};
use rune_text::{Atlas, FontSmoothing};

use crate::CpuPainter;
use crate::subtree::paint_prepared_subtree_pixels;

fn make_capture(size: (u32, u32), instances: Vec<Instance>) -> SubtreeCapture<FontSmoothing> {
    SubtreeCapture {
        instances,
        size,
        srgb_blend: true,
        fade_stops: [0.0; 2],
        font_smoothing: FontSmoothing::Off,
        has_surfaces: false,
        element_shaders: Vec::new(),
        layer_masks: Vec::new(),
        layer_motion_blurs: Vec::new(),
        layer_scroll_fade_blurs: Vec::new(),
        layer_drop_shadows: Vec::new(),
        layer_render_effects: Vec::new(),
        backdrop_filters: Vec::new(),
        effect_backdrops: Vec::new(),
    }
}

fn image_instance(placed: Placed, rect: [f32; 4], premul: bool) -> Instance {
    let flags = if premul { sc::IMAGE_FLAG_PREMULTIPLIED as f32 } else { 0.0 };
    Instance {
        rect,
        radii: [0.0; 4],
        fill: [0.0, 0.0, 0.0, 1.0],
        border: [0.0; 4],
        params: [placed.page as f32, KIND_IMAGE, flags, 1.0],
        uv: placed.rect.map(|v| v as f32),
        clip: NO_CLIP,
        fade: [0; 4],
    }
}

fn load_solid_gpu_only(cache: &ImageCache, w: u32, h: u32, rgba: [u8; 4]) -> rune_image::Image {
    let png = rune_image::encode_png_rgba8(w, h, &rgba.repeat((w * h) as usize))
        .expect("encode solid RGBA8 PNG");
    let img = cache.load_with_limits(png, ImageLimits::new().with_mips(false).with_gpu_only(true));
    assert_eq!(img.wait(), Ok([w, h]));
    img
}

#[test]
fn subtree_capture_reloads_released_gpu_only_shelf_image_and_preserves_memory_savings() {
    let cache = ImageCache::new(Arc::new(|| {}));
    let target = load_solid_gpu_only(&cache, 16, 16, [200, 40, 60, 255]);
    let unrelated = load_solid_gpu_only(&cache, 16, 16, [20, 180, 90, 255]);

    let unrelated_reloads = Arc::new(AtomicUsize::new(0));
    let unrelated_px = Pixels::from_rgba_gpu_only(16, 16, [10, 20, 30, 255].repeat(16 * 16));
    {
        let counter = Arc::clone(&unrelated_reloads);
        unrelated_px.on_reload(move |_| {
            counter.fetch_add(1, Ordering::SeqCst);
        });
    }

    let mut images = ImageAtlas::default();
    images.set_backing(Backing::Gpu);
    let p_target = images.place(target.pixels(), [16.0, 16.0]).expect("place target");
    let p_unrelated = images.place(unrelated.pixels(), [16.0, 16.0]).expect("place unrelated");
    let p_unrelated_px = images.place(&unrelated_px, [16.0, 16.0]).expect("place unrelated_px");
    assert_eq!(p_target.page, p_unrelated.page, "shared shelf page");
    assert_eq!(p_target.page, p_unrelated_px.page, "shared shelf page");

    images.drain_page_uploads(p_target.page, false, |_, _, _, _, _| {});
    assert_eq!(target.decoded_bytes(), 0);
    assert_eq!(unrelated.decoded_bytes(), 0);
    assert!(unrelated_px.rgba().is_empty());

    let capture = make_capture((16, 16), vec![image_instance(p_target, [0.0, 0.0, 16.0, 16.0], true)]);
    let mut atlas = Atlas::new();
    let pixels = paint_prepared_subtree_pixels(&capture, "card", &mut atlas, &images, None)
        .expect("subtree capture must reload released gpu_only image");
    assert_eq!(pixels.size(), (16, 16));
    let rgba = pixels.rgba();
    let inked = rgba.chunks_exact(4).filter(|px| px[3] > 0).count();
    assert_eq!(inked, 16 * 16, "every pixel of the captured image must be inked");
    let center = &rgba[(8 * 16 + 8) * 4..(8 * 16 + 8) * 4 + 4];
    assert!(
        center[0] > 180 && center[1] < 60 && center[2] < 80 && center[3] == 255,
        "expected ~[200, 40, 60, 255], got {center:?}"
    );

    // Capture-only reload is released again; unrelated slots on the same shelf page stay untouched.
    assert_eq!(target.decoded_bytes(), 0, "capture-only CPU copy must be re-released");
    assert_eq!(unrelated.decoded_bytes(), 0, "unrelated gpu_only image must stay released");
    assert_eq!(unrelated_reloads.load(Ordering::SeqCst), 0, "unrelated slot must not reload");

    // A second capture via CpuPainter also succeeds after re-release.
    let mut painter = CpuPainter::new(2);
    let again = painter
        .capture_prepared_subtree(&capture, "card", &mut atlas, &images)
        .expect("repeat subtree capture");
    assert_eq!(again.rgba(), rgba);
    assert_eq!(target.decoded_bytes(), 0);
}

#[test]
fn subtree_capture_reloads_released_gpu_only_standalone_image_and_rereleases() {
    let cache = ImageCache::new(Arc::new(|| {}));
    let img = load_solid_gpu_only(&cache, 520, 16, [30, 120, 220, 255]);

    let mut images = ImageAtlas::default();
    images.set_backing(Backing::Gpu);
    let placed = images.place(img.pixels(), [520.0, 16.0]).expect("place standalone");
    let upload = images.take_standalone_upload(placed.page).expect("standalone upload");
    images.finish_standalone_upload(placed.page, upload);
    assert_eq!(img.decoded_bytes(), 0);

    let capture = make_capture((32, 16), vec![image_instance(placed, [0.0, 0.0, 32.0, 16.0], true)]);
    let mut atlas = Atlas::new();
    let pixels = paint_prepared_subtree_pixels(&capture, "hero", &mut atlas, &images, None)
        .expect("standalone gpu_only subtree capture");
    let rgba = pixels.rgba();
    let center = &rgba[(8 * 32 + 16) * 4..(8 * 32 + 16) * 4 + 4];
    assert!(
        center[0] < 50 && center[1] > 100 && center[2] > 200 && center[3] == 255,
        "expected ~[30, 120, 220, 255], got {center:?}"
    );
    assert_eq!(img.decoded_bytes(), 0, "standalone capture-only CPU copy must be re-released");
}

#[test]
fn subtree_capture_keeps_reloaded_gpu_only_pixels_when_page_needs_gpu_upload() {
    let cache = ImageCache::new(Arc::new(|| {}));
    let img = load_solid_gpu_only(&cache, 16, 16, [90, 210, 50, 255]);

    let mut images = ImageAtlas::default();
    images.set_backing(Backing::Gpu);
    let placed = images.place(img.pixels(), [16.0, 16.0]).expect("place");
    images.drain_page_uploads(placed.page, false, |_, _, _, _, _| {});
    assert_eq!(img.decoded_bytes(), 0);

    // Simulate device loss / invalidation so the page needs a GPU re-upload.
    images.invalidate();

    let capture = make_capture((16, 16), vec![image_instance(placed, [0.0, 0.0, 16.0, 16.0], true)]);
    let mut atlas = Atlas::new();
    let pixels = paint_prepared_subtree_pixels(&capture, "card", &mut atlas, &images, None)
        .expect("capture after invalidate");
    assert_eq!(pixels.rgba()[3], 255);
    assert_eq!(
        img.decoded_bytes(),
        16 * 16 * 4,
        "reloaded CPU copy must stay resident while page awaits GPU re-upload"
    );
}

#[test]
fn subtree_capture_handles_sync_and_pending_gpu_only_pixels() {
    let sync_reloads = Arc::new(AtomicUsize::new(0));
    let sync_px = Pixels::from_rgba_gpu_only(8, 8, [240, 160, 20, 255].repeat(8 * 8));
    {
        let counter = Arc::clone(&sync_reloads);
        sync_px.on_reload(move |target| {
            counter.fetch_add(1, Ordering::SeqCst);
            target.restore_gpu_only(8, 8, [240, 160, 20, 255].repeat(8 * 8));
        });
    }
    let async_px = Pixels::from_rgba_gpu_only(8, 8, [10, 200, 200, 255].repeat(8 * 8));

    let mut images = ImageAtlas::default();
    images.set_backing(Backing::Gpu);
    let p_sync = images.place(&sync_px, [8.0, 8.0]).expect("place sync");
    let p_async = images.place(&async_px, [8.0, 8.0]).expect("place async");
    images.drain_page_uploads(p_sync.page, false, |_, _, _, _, _| {});
    if p_async.page != p_sync.page {
        images.drain_page_uploads(p_async.page, false, |_, _, _, _, _| {});
    }
    assert!(sync_px.rgba().is_empty());
    assert!(async_px.rgba().is_empty());

    let mut atlas = Atlas::new();
    let cap_sync = make_capture((8, 8), vec![image_instance(p_sync, [0.0, 0.0, 8.0, 8.0], false)]);
    let out = paint_prepared_subtree_pixels(&cap_sync, "icon", &mut atlas, &images, None)
        .expect("sync on_reload must populate capture");
    assert_eq!(&out.rgba()[..4], &[240, 160, 20, 255]);
    assert_eq!(sync_reloads.load(Ordering::SeqCst), 1);
    assert!(sync_px.rgba().is_empty(), "capture-only sync reload must be re-released");

    // Re-capturing triggers on_reload again cleanly (reload_episode was cleared on restore).
    let out2 = paint_prepared_subtree_pixels(&cap_sync, "icon", &mut atlas, &images, None)
        .expect("second sync on_reload capture");
    assert_eq!(&out2.rgba()[..4], &[240, 160, 20, 255]);
    assert_eq!(sync_reloads.load(Ordering::SeqCst), 2);

    // Unrestored GPU-only Pixels returns an explicit error instead of blank pixels.
    let cap_async = make_capture((8, 8), vec![image_instance(p_async, [0.0, 0.0, 8.0, 8.0], false)]);
    let err = paint_prepared_subtree_pixels(&cap_async, "math", &mut atlas, &images, None)
        .expect_err("pending gpu_only Pixels must return Err, not zeroed pixels");
    assert!(err.contains("pending"), "unexpected error: {err}");
    assert!(async_px.needs_reload());
}

#[test]
fn subtree_capture_skips_image_reload_when_rejected_for_gpu() {
    let reloads = Arc::new(AtomicUsize::new(0));
    let px = Pixels::from_rgba_gpu_only(8, 8, [100, 100, 100, 255].repeat(8 * 8));
    {
        let counter = Arc::clone(&reloads);
        px.on_reload(move |_| {
            counter.fetch_add(1, Ordering::SeqCst);
        });
    }

    let mut images = ImageAtlas::default();
    images.set_backing(Backing::Gpu);
    let placed = images.place(&px, [8.0, 8.0]).expect("place");
    images.drain_page_uploads(placed.page, false, |_, _, _, _, _| {});

    let mut capture = make_capture((8, 8), vec![image_instance(placed, [0.0, 0.0, 8.0, 8.0], false)]);
    capture.font_smoothing = FontSmoothing::Slug;
    let mut atlas = Atlas::new();
    let err = paint_prepared_subtree_pixels(&capture, "slug", &mut atlas, &images, None)
        .expect_err("Slug text requires GPU");
    assert!(err.contains("GPU"), "unexpected error: {err}");
    assert_eq!(reloads.load(Ordering::SeqCst), 0, "rejected capture must not trigger reloads");
}
