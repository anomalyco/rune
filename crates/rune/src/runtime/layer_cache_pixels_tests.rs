use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use rune_runtime_paint::runtime::paint::caches::PaintSlotExt;

use super::*;
use super::tests::pixels;
use crate::pixels::{Backing, ImageAtlas, Pixels};
use crate::render::cpu_boot::{CpuPainter, Scene, Target as CpuTarget};
use crate::{Color, Cx, El, Env, ImageCache, Live, Runtime, el};

fn solid(w: u32, h: u32, c: [u8; 4]) -> Vec<u8> {
    c.repeat((w * h) as usize)
}

/// Minimal looping 2-frame 1x1 GIF89a (frame 0 red, frame 1 blue, 100 ms per frame).
fn two_frame_gif() -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"GIF89a");
    out.extend_from_slice(&[1, 0, 1, 0, 0x80, 0, 0]);
    out.extend_from_slice(&[255, 0, 0, 0, 0, 255]);
    out.extend_from_slice(&[0x21, 0xFF, 11]);
    out.extend_from_slice(b"NETSCAPE2.0");
    out.extend_from_slice(&[3, 1, 0, 0, 0]);
    for lzw in [0x44u8, 0x4Cu8] {
        out.extend_from_slice(&[0x21, 0xF9, 4, 0, 10, 0, 0, 0]);
        out.extend_from_slice(&[0x2C, 0, 0, 0, 0, 1, 0, 1, 0, 0]);
        out.extend_from_slice(&[2, 2, lzw, 0x01, 0]);
    }
    out.push(0x3B);
    out
}

fn step_gpu<S: 'static>(
    gpu: &Gpu,
    rt: &mut Runtime<S>,
    ren: &mut Renderer,
    target: &Offscreen,
    dt: f64,
    size: (u32, u32),
) -> (Vec<u8>, usize) {
    rt.frame(dt);
    ren.upload_images(&gpu.device, &gpu.queue, &mut rt.images);
    ren.prepare(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, size);
    let extra = ren.layer_stats().extra_passes;
    let out = pixels(gpu, ren, target);
    (out, extra)
}

#[test]
fn layer_cache_still_pixels_elides_while_moving_and_sibling_updates_same_page() {
    type S = (Pixels, Pixels, Live<[f32; 2]>);
    fn view(s: &S, _: &mut Cx<S>) -> El {
        el().size(96.0, 48.0)
            .child(
                el().size(32.0, 32.0)
                    .live_offset(&s.2)
                    .child(el().key("card").size(24.0, 24.0).cache().child(el().size(24.0, 24.0).pixels(&s.0))),
            )
            .child(el().absolute(64.0, 0.0).size(16.0, 16.0).pixels(&s.1))
    }
    let Some(gpu) = Gpu::test_headless() else { return };
    let target = Offscreen::new(&gpu.device, 96, 48);
    let mut ren = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let px_card = Pixels::from_rgba(16, 16, solid(16, 16, [255, 0, 0, 255]));
    let px_sib = Pixels::from_rgba(16, 16, solid(16, 16, [0, 0, 255, 255]));
    let off = Live::new([0.0, 0.0]);
    let mut rt = Runtime::new((px_card, px_sib.clone(), off.clone()), view, (96.0, 48.0), Env::new(true, 1.0));

    let (out, extra) = step_gpu(&gpu, &mut rt, &mut ren, &target, 0.0, (96, 48));
    assert_eq!(extra, 1, "frame 1 rasterizes cached subtree with still Pixels");
    assert_eq!(&out[(12 * 96 + 12) * 4..][..4], &[255, 0, 0, 255]);

    for (i, dx) in [4.0, 8.0, 12.0, 16.0].into_iter().enumerate() {
        px_sib.set(16, 16, solid(16, 16, [0, (50 * (i + 1)) as u8, 200, 255]));
        off.set([dx, 0.0]);
        let (out, extra) = step_gpu(&gpu, &mut rt, &mut ren, &target, 1.0 / 60.0, (96, 48));
        assert_eq!(extra, 0, "moving frame {i} must hit cache even as sibling on same shelf updates");
        assert_eq!(
            rt.instances.iter().map(|inst| inst.kind()).collect::<Vec<_>>(),
            vec![Some(Kind::Layer), Some(Kind::LayerEnd), Some(Kind::Image)],
            "cached subtree elides to [Layer, LayerEnd]",
        );
        let x = dx as usize + 12;
        assert_eq!(&out[(12 * 96 + x) * 4..][..4], &[255, 0, 0, 255]);
    }
}

#[test]
fn layer_cache_still_pixels_set_invalidates_moving_idle_and_overlay_gpu() {
    type S = (Pixels, Live<[f32; 2]>);
    fn view(s: &S, _: &mut Cx<S>) -> El {
        el().size(64.0, 32.0).child(
            el().size(32.0, 32.0)
                .live_offset(&s.1)
                .child(el().key("card").size(24.0, 24.0).cache().pixels(&s.0)),
        )
    }
    let Some(gpu) = Gpu::test_headless() else { return };
    let target = Offscreen::new(&gpu.device, 64, 32);
    let mut ren = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let px = Pixels::from_rgba(8, 8, solid(8, 8, [255, 0, 0, 255]));
    let off = Live::new([0.0, 0.0]);
    let mut rt = Runtime::new((px.clone(), off.clone()), view, (64.0, 32.0), Env::new(true, 1.0));

    let (_, extra) = step_gpu(&gpu, &mut rt, &mut ren, &target, 0.0, (64, 32));
    assert_eq!(extra, 1);

    // Move to enter elided state.
    off.set([8.0, 0.0]);
    let (_, extra) = step_gpu(&gpu, &mut rt, &mut ren, &target, 1.0 / 60.0, (64, 32));
    assert_eq!(extra, 0);
    assert_eq!(rt.instances.len(), 2);

    // 1. Update while moving -> re-rasterizes once, then elides.
    px.set(8, 8, solid(8, 8, [0, 255, 0, 255]));
    off.set([12.0, 0.0]);
    let (out, extra) = step_gpu(&gpu, &mut rt, &mut ren, &target, 1.0 / 60.0, (64, 32));
    assert_eq!(extra, 1);
    assert_eq!(&out[(12 * 64 + 24) * 4..][..4], &[0, 255, 0, 255]);
    off.set([16.0, 0.0]);
    assert_eq!(step_gpu(&gpu, &mut rt, &mut ren, &target, 1.0 / 60.0, (64, 32)).1, 0);

    // 2. Idle rest after elided frames -> `Pixels::set` wakes `all_shown_current` and updates once.
    assert_eq!(step_gpu(&gpu, &mut rt, &mut ren, &target, 1.0 / 60.0, (64, 32)).1, 0);
    assert!(rt.images.all_shown_current());
    px.set(8, 8, solid(8, 8, [0, 0, 255, 255]));
    assert!(!rt.images.all_shown_current());
    assert_eq!(rt.images.try_refresh_shown_in_place(), None);
    let (out, extra) = step_gpu(&gpu, &mut rt, &mut ren, &target, 1.0 / 60.0, (64, 32));
    assert_eq!(extra, 1);
    assert_eq!(&out[(12 * 64 + 28) * 4..][..4], &[0, 0, 255, 255]);

    // 3. After `end_overlay_frame` -> `Pixels::set` still invalidates and re-rasterizes once.
    assert_eq!(step_gpu(&gpu, &mut rt, &mut ren, &target, 1.0 / 60.0, (64, 32)).1, 0);
    rt.images.end_overlay_frame();
    assert!(rt.images.all_shown_current());
    px.set(8, 8, solid(8, 8, [255, 255, 0, 255]));
    assert!(!rt.images.all_shown_current());
    let (out, extra) = step_gpu(&gpu, &mut rt, &mut ren, &target, 1.0 / 60.0, (64, 32));
    assert_eq!(extra, 1);
    assert_eq!(&out[(12 * 64 + 28) * 4..][..4], &[255, 255, 0, 255]);
}

#[test]
fn layer_cache_still_pixels_set_invalidates_cpu_painter() {
    fn view(px: &Pixels, _: &mut Cx<Pixels>) -> El {
        el().size(32.0, 32.0).child(el().size(24.0, 24.0).cache().pixels(px))
    }
    let px = Pixels::from_rgba(4, 4, solid(4, 4, [255, 0, 0, 255]));
    let mut rt = Runtime::new(px.clone(), view, (32.0, 32.0), Env::new(true, 1.0));
    let mut painter = CpuPainter::new(1);
    let mut buf = vec![0u8; 32 * 32 * 4];
    fn paint_frame(rt: &mut Runtime<Pixels>, painter: &mut CpuPainter, buf: &mut [u8]) -> [u8; 4] {
        rt.frame(1.0 / 60.0);
        let core = rt.core_mut();
        painter.fill_masks(&mut core.text.atlas);
        let scene = Scene::new(&core.instances, &core.text.atlas, &core.images, (32, 32), core.clear_color())
            .srgb_blend(core.srgb_blend());
        painter.paint(&scene, &mut CpuTarget::with_stride(buf, 32, 32, 32 * 4)).expect("cpu paint");
        painter.sync_resident_caches(&mut core.text.atlas.resident_caches);
        let off = (12 * 32 + 12) * 4;
        [buf[off], buf[off + 1], buf[off + 2], buf[off + 3]]
    }

    let c1 = paint_frame(&mut rt, &mut painter, &mut buf);
    let c1_hit = paint_frame(&mut rt, &mut painter, &mut buf);
    assert_eq!(c1_hit, c1);
    assert_eq!(rt.instances.len(), 2, "CpuPainter caches and elides still Pixels");
    assert_eq!(painter.layer_cache_stats().misses, 1);

    px.set(4, 4, solid(4, 4, [0, 255, 0, 255]));
    let c2 = paint_frame(&mut rt, &mut painter, &mut buf);
    assert_ne!(c2, c1, "CpuPainter must repaint after Pixels::set");
    assert_eq!(c2[1], 255, "green channel updated in CpuPainter output: {c2:?}");
    assert_eq!(painter.layer_cache_stats().misses, 2);
}

#[test]
fn layer_cache_animated_gif_stays_live_and_gpu_only_unready_waits() {
    fn view(px: &Pixels, _: &mut Cx<Pixels>) -> El {
        el().size(32.0, 32.0).child(
            el().size(24.0, 24.0)
                .fill(Color { r: 0.1, g: 0.1, b: 0.1, a: 1.0 })
                .cache()
                .pixels(px),
        )
    }

    // 1. Animated multi-frame GIF stays live and does not populate `node_caches`.
    let cache = ImageCache::new(Arc::new(|| {}));
    let gif = cache.load(two_frame_gif());
    assert_eq!(gif.wait(), Ok([1, 1]));
    let anim_px = gif.pixels().clone();
    assert_eq!(anim_px.cache_signature(), None);
    let mut rt_anim = Runtime::new(anim_px, view, (32.0, 32.0), Env::new(true, 1.0));
    rt_anim.frame(0.0);
    assert!(rt_anim.paint.node_caches.or_init().is_empty(), "animated GIF must stay live");
    assert!(rt_anim.instances.iter().any(|i| i.kind() == Some(Kind::Image)));

    // 2. Released GPU-only `Pixels` awaiting `on_reload` / `restore_gpu_only` stays uncached until ready.
    let gpu_px = Pixels::from_rgba_gpu_only(4, 4, solid(4, 4, [255, 0, 0, 255]));
    let mut tmp = ImageAtlas::default();
    tmp.set_backing(Backing::Gpu);
    let placed = tmp.place(&gpu_px, [4.0, 4.0]).expect("place tmp");
    tmp.drain_page_uploads(placed.page, false, |_, _, _, _, _| {});
    drop(tmp);
    let reloads = Arc::new(AtomicUsize::new(0));
    let reloads_cb = Arc::clone(&reloads);
    gpu_px.on_reload(move |_| {
        reloads_cb.fetch_add(1, Ordering::Relaxed);
    });

    let mut rt = Runtime::new(gpu_px.clone(), view, (32.0, 32.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(reloads.load(Ordering::Relaxed), 1, "on_reload fired for missing GPU-only pixels");
    assert!(
        rt.paint.node_caches.or_init().is_empty(),
        "unready GPU-only Pixels must abort caching until restored",
    );

    gpu_px.restore_gpu_only(4, 4, solid(4, 4, [255, 0, 0, 255]));
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.paint.node_caches.or_init().len(),
        1,
        "restored GPU-only Pixels caches cleanly once ready",
    );
}
#[test]
fn layer_cache_still_pixels_idle_recovery_after_elided_page_invalidation_and_20_distinct() {
    type S = (Pixels, Vec<Pixels>);
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut group = el().key("many").size(32.0, 32.0).cache();
        for p in &s.1 {
            group = group.child(el().size(4.0, 4.0).pixels(p));
        }
        el().size(64.0, 64.0)
            .child(el().key("card").size(24.0, 24.0).cache().pixels(&s.0))
            .child(el().absolute(32.0, 0.0).child(group))
    }
    let Some(gpu) = Gpu::test_headless() else { return };
    let target = Offscreen::new(&gpu.device, 64, 64);
    let mut ren = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let px = Pixels::from_rgba(16, 16, solid(16, 16, [255, 0, 0, 255]));
    let many: Vec<Pixels> = (0..20).map(|i| Pixels::from_rgba(4, 4, solid(4, 4, [i as u8, 80, 160, 255]))).collect();
    let mut rt = Runtime::new((px.clone(), many.clone()), view, (64.0, 64.0), Env::new(true, 1.0));

    // Frame 1 populates both caches; frame 2 elides both (and exercises >16 ActiveCachePixels index).
    let (_, extra1) = step_gpu(&gpu, &mut rt, &mut ren, &target, 0.0, (64, 64));
    assert_eq!(extra1, 2);
    let (out2, extra2) = step_gpu(&gpu, &mut rt, &mut ren, &target, 1.0 / 60.0, (64, 64));
    assert_eq!(extra2, 0);
    assert_eq!(&out2[(12 * 64 + 12) * 4..][..4], &[255, 0, 0, 255]);
    assert_eq!(rt.instances.len(), 4, "both caches elided to [Layer, LayerEnd] pairs");

    // Invalidate whole page 0 while `rt` is idle and already elided; frame 3 must still draw red
    // without flashing blank, and frame 4 must recover and re-rasterize even while idle.
    ren.layers.invalidate_caches_for_image_page(0);
    let (out3, extra3) = step_gpu(&gpu, &mut rt, &mut ren, &target, 1.0 / 60.0, (64, 64));
    assert_eq!(extra3, 0);
    assert_eq!(&out3[(12 * 64 + 12) * 4..][..4], &[255, 0, 0, 255], "must not flash blank on elided invalidation");
    assert!(rt.text.atlas.resident_caches.is_empty(), "evicted from resident_caches for idle recovery");

    let (out4, extra4) = step_gpu(&gpu, &mut rt, &mut ren, &target, 1.0 / 60.0, (64, 64));
    assert_eq!(extra4, 2, "idle recovery re-rasterizes both evicted caches on next frame");
    assert_eq!(&out4[(12 * 64 + 12) * 4..][..4], &[255, 0, 0, 255]);

    // Mutating the 20th pixel in the indexed cache invalidates only that cache.
    many[19].set(4, 4, solid(4, 4, [255, 255, 255, 255]));
    let (_, extra5) = step_gpu(&gpu, &mut rt, &mut ren, &target, 1.0 / 60.0, (64, 64));
    assert_eq!(extra5, 1, "mutating 20th distinct pixel invalidates only its enclosing cache");
}
#[test]
fn layer_cache_still_pixels_idle_recovery_after_resident_truncation_commit() {
    fn view(px: &Pixels, _: &mut Cx<Pixels>) -> El {
        el().size(64.0, 64.0).child(el().key("card").size(24.0, 24.0).cache().pixels(px))
    }
    let Some(gpu) = Gpu::test_headless() else { return };
    let target = Offscreen::new(&gpu.device, 64, 64);
    let mut ren = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let px = Pixels::from_rgba(16, 16, solid(16, 16, [255, 0, 0, 255]));
    let mut rt = Runtime::new(px, view, (64.0, 64.0), Env::new(true, 1.0));

    // Frame 1 populates the cache (`is_resident == false`).
    let (out1, extra1) = step_gpu(&gpu, &mut rt, &mut ren, &target, 0.0, (64, 64));
    assert_eq!(extra1, 1);
    assert_eq!(&out1[(12 * 64 + 12) * 4..][..4], &[255, 0, 0, 255]);

    // Frame 2: unrelated commit (`commit_gen` bumps) with unchanged raster contents enters
    // `RasterPass::Paint` and truncates the resident body back to `[Layer, LayerEnd]`.
    rt.invalidate();
    let (out2, extra2) = step_gpu(&gpu, &mut rt, &mut ren, &target, 1.0 / 60.0, (64, 64));
    assert_eq!(extra2, 0);
    assert_eq!(rt.instances.len(), 2, "resident paint truncated to [Layer, LayerEnd]");
    assert_eq!(&out2[(12 * 64 + 12) * 4..][..4], &[255, 0, 0, 255]);

    // Frame 3: whole-page invalidation while idle & elided borrows the prior red texture once.
    ren.layers.invalidate_caches_for_image_page(0);
    let (out3, extra3) = step_gpu(&gpu, &mut rt, &mut ren, &target, 1.0 / 60.0, (64, 64));
    assert_eq!(extra3, 0);
    assert_eq!(&out3[(12 * 64 + 12) * 4..][..4], &[255, 0, 0, 255], "no blank flash on frame 3");
    assert!(rt.text.atlas.resident_caches.is_empty());

    // Frame 4: completely idle frame must still recover because `elided` tracked truncation.
    let (out4, extra4) = step_gpu(&gpu, &mut rt, &mut ren, &target, 1.0 / 60.0, (64, 64));
    assert_eq!(extra4, 1, "idle recovery must re-rasterize after resident truncation path");
    assert_eq!(&out4[(12 * 64 + 12) * 4..][..4], &[255, 0, 0, 255]);
    assert_eq!(rt.text.atlas.resident_caches.len(), 1);
}
