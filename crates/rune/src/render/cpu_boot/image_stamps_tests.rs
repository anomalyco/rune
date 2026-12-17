//! Clean-room unit tests for C1.4: per-page `content_gen` observation and bounded crop-digest
//! caching in `CpuPainter` without clearing GPU `ImagePage::dirty` upload rects.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Mutex;

use bytemuck::Zeroable;
use rune_core::fx::FxHashMap;

use super::image_stamps::{CropKey, ImageStamps, MAX_CACHED_CROPS};
use super::{CpuPainter, Image, Scene, Target};
use crate::pixels::{Backing, ImageAtlas, Pixels};
use crate::render::instance::shader_consts::{IMAGE_FLAG_NEAREST, IMAGE_WRAP_REPEAT};
use crate::render::{Instance, KIND_IMAGE, KIND_RECT, LayerSpec, NO_CLIP, pack_u64_f32};
use crate::text::Atlas;

fn rect_inst(rect: [f32; 4], fill: [f32; 4]) -> Instance {
    Instance {
        rect,
        fill,
        clip: NO_CLIP,
        params: [0.0, KIND_RECT, 0.0, 1.0],
        ..Instance::zeroed()
    }
}

fn image_inst(page: usize, rect: [f32; 4], uv: [f32; 4]) -> Instance {
    Instance {
        rect,
        fill: [1.0; 4],
        uv,
        clip: NO_CLIP,
        params: [page as f32, KIND_IMAGE, 0.0, 1.0],
        ..Instance::zeroed()
    }
}

fn cache_scope(node: u64, sig: u64, bounds: [f32; 4], children: &[Instance]) -> Vec<Instance> {
    let mut open = Instance::begin_layer(bounds, NO_CLIP, LayerSpec::default());
    open.params[3] = 1.0;
    open.radii = pack_u64_f32(node);
    open.uv = pack_u64_f32(sig);
    let mut out = Vec::with_capacity(children.len() + 2);
    out.push(open);
    out.extend_from_slice(children);
    out.push(Instance::end_layer());
    out
}

fn pixel_bgra(buf: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let at = ((y * width + x) * 4) as usize;
    [buf[at], buf[at + 1], buf[at + 2], buf[at + 3]]
}

#[test]
fn unchanged_image_keeps_recolour_eligible_zero_bytes_hashed_and_preserves_gpu_dirty() {
    let atlas = Atlas::new();
    let mut images = ImageAtlas::default();
    let (w, h) = (256u32, 128u32);
    let clear = [0.0, 0.0, 0.0, 1.0];
    let mut buf = vec![0u8; (w * h * 4) as usize];
    let mut painter = CpuPainter::new(1);

    let red = [255u8, 0, 0, 255].repeat(64 * 64);
    let px = Pixels::from_rgba(64, 64, red);
    let slot = images.place(&px, [64.0, 64.0]).expect("place 64x64 image");
    assert!(images.pages[slot.page].dirty.is_some(), "new CPU page starts dirty for GPU upload");
    assert_ne!(images.pages[slot.page].page_id(), 0);
    assert!(images.pages[slot.page].content_gen() >= 2);

    let img = image_inst(slot.page, [0.0, 0.0, 64.0, 64.0], slot.rect.map(|v| v as f32));
    let mut instances = vec![img, rect_inst([130.0, 2.0, 16.0, 16.0], [1.0, 1.0, 1.0, 1.0])];

    // Frame 1 (cold): hashes the 64x64 image crop once.
    let p1 = painter
        .paint(&Scene::new(&instances, &atlas, &images, (w, h), clear), &mut Target::new(&mut buf, w, h))
        .expect("frame 1 paints");
    assert!(p1.dirty_tiles > 0);
    assert_eq!(painter.image_stamp_stats().bytes_hashed, 64 * 64 * 4);
    assert_eq!(pixel_bgra(&buf, w, 10, 10), [0, 0, 255, 255]); // RGBA red -> BGRA red

    // Frame 2 (unchanged idle): recoloured() memcmp fast path -> 0 bytes hashed, 0 dirty tiles.
    painter.reset_image_stamp_stats();
    let p2 = painter
        .paint(&Scene::new(&instances, &atlas, &images, (w, h), clear), &mut Target::new(&mut buf, w, h))
        .expect("frame 2 paints");
    assert_eq!(p2.dirty_tiles, 0, "unchanged scene with CPU-dirty image must paint 0 tiles");
    assert!(p2.rects.is_empty());
    let s2 = painter.image_stamp_stats();
    assert_eq!(s2.bytes_hashed, 0, "idle frame must hash 0 image bytes");
    assert_eq!(s2.cache_misses, 0);

    // Frame 3 (sibling rect recolour, e.g. caret blink): recoloured() skips unchanged image.
    painter.reset_image_stamp_stats();
    instances[1].fill = [0.2, 0.8, 0.4, 1.0];
    let p3 = painter
        .paint(&Scene::new(&instances, &atlas, &images, (w, h), clear), &mut Target::new(&mut buf, w, h))
        .expect("frame 3 paints");
    assert_eq!(p3.dirty_tiles, 1, "only the sibling rect tile should repaint");
    assert_eq!(painter.image_stamp_stats().bytes_hashed, 0, "recolour path must hash 0 image bytes");

    // Frame 4 (structural edit: append a new rect -> bails out of recoloured() into general path).
    painter.reset_image_stamp_stats();
    instances.push(rect_inst([194.0, 2.0, 16.0, 16.0], [0.0, 0.5, 1.0, 1.0]));
    let p4 = painter
        .paint(&Scene::new(&instances, &atlas, &images, (w, h), clear), &mut Target::new(&mut buf, w, h))
        .expect("frame 4 paints");
    assert_eq!(p4.dirty_tiles, 1, "only the newly added rect tile should repaint");
    let s4 = painter.image_stamp_stats();
    assert_eq!(s4.bytes_hashed, 0, "general damage path must reuse cached crop digest");
    assert!(s4.cache_hits >= 1);
    assert_eq!(s4.cache_misses, 0);

    // Frame 5 (image opacity fade via recoloured()): hits cached crop digest with 0 bytes hashed.
    painter.reset_image_stamp_stats();
    instances[0].fill[3] = 0.5;
    let p5 = painter
        .paint(&Scene::new(&instances, &atlas, &images, (w, h), clear), &mut Target::new(&mut buf, w, h))
        .expect("frame 5 paints");
    assert!(p5.dirty_tiles > 0);
    assert_eq!(painter.image_stamp_stats().bytes_hashed, 0, "image tint/opacity recolour must hash 0 bytes");

    // Critical CPU->GPU handover invariant: ImagePage::dirty remains intact and drains all pixels.
    assert!(images.pages[slot.page].dirty.is_some(), "CPU draws must never clear ImagePage::dirty");
    assert!(!images.dirty_images().is_none(), "GPU dirty_images() must stay pending for handover");
    let mut uploaded_rects = Vec::new();
    let mut uploaded_red_pixel = None;
    images.drain_page_uploads(slot.page, false, |x, y, rw, rh, bytes| {
        uploaded_rects.push((x, y, rw, rh));
        if slot.rect[0] >= x
            && slot.rect[0] < x + rw
            && slot.rect[1] >= y
            && slot.rect[1] < y + rh
        {
            let lx = (slot.rect[0] - x) as usize;
            let ly = (slot.rect[1] - y) as usize;
            let at = (ly * rw as usize + lx) * 4;
            uploaded_red_pixel = Some([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
        }
    });
    assert!(!uploaded_rects.is_empty(), "first GPU upload after CPU draws must upload image page");
    assert_eq!(uploaded_red_pixel, Some([255, 0, 0, 255]));
}

#[test]
fn same_slot_same_uv_new_content_advances_content_gen_and_repaints() {
    let atlas = Atlas::new();
    let mut images = ImageAtlas::default();
    let (w, h) = (128u32, 64u32);
    let clear = [0.0, 0.0, 0.0, 1.0];
    let mut buf = vec![0u8; (w * h * 4) as usize];
    let mut painter = CpuPainter::new(1);

    let px = Pixels::from_rgba(16, 16, [255u8, 0, 0, 255].repeat(16 * 16));
    let slot = images.place(&px, [16.0, 16.0]).expect("place red");
    let page_id = images.pages[slot.page].page_id();
    let gen1 = images.pages[slot.page].content_gen();
    let instances = [image_inst(slot.page, [8.0, 8.0, 16.0, 16.0], slot.rect.map(|v| v as f32))];

    painter
        .paint(&Scene::new(&instances, &atlas, &images, (w, h), clear), &mut Target::new(&mut buf, w, h))
        .expect("frame 1");
    assert_eq!(pixel_bgra(&buf, w, 12, 12), [0, 0, 255, 255]); // BGRA red

    // Same-slot, same-UV in-place full rewrite (green).
    px.set(16, 16, [0u8, 255, 0, 255].repeat(16 * 16));
    let slot2 = images.place(&px, [16.0, 16.0]).expect("replace in place");
    assert_eq!((slot2.page, slot2.rect), (slot.page, slot.rect));
    assert_eq!(images.pages[slot.page].page_id(), page_id);
    let gen2 = images.pages[slot.page].content_gen();
    assert!(gen2 > gen1, "in-place slot write must advance content_gen");

    painter.reset_image_stamp_stats();
    let p2 = painter
        .paint(&Scene::new(&instances, &atlas, &images, (w, h), clear), &mut Target::new(&mut buf, w, h))
        .expect("frame 2");
    assert!(p2.dirty_tiles > 0, "new content in same slot/UV must dirty its tiles");
    assert_eq!(painter.image_stamp_stats().bytes_hashed, 16 * 16 * 4);
    assert_eq!(pixel_bgra(&buf, w, 12, 12), [0, 255, 0, 255]); // BGRA green

    // Subsequent steady frame observes gen2 and hashes 0 bytes.
    painter.reset_image_stamp_stats();
    let p3 = painter
        .paint(&Scene::new(&instances, &atlas, &images, (w, h), clear), &mut Target::new(&mut buf, w, h))
        .expect("frame 3");
    assert_eq!(p3.dirty_tiles, 0);
    assert_eq!(painter.image_stamp_stats().bytes_hashed, 0);

    // Partial sub-rect update via `update_rects` + `try_refresh_shown_in_place`.
    images.end_frame();
    let mut patched = [0u8, 255, 0, 255].repeat(16 * 16);
    for y in 0..8 {
        for x in 0..8 {
            let at = (y * 16 + x) * 4;
            patched[at..at + 4].copy_from_slice(&[0, 0, 255, 255]); // RGBA blue
        }
    }
    px.update_rects(16, 16, &patched, &[[0, 0, 8, 8]]);
    let refreshed = images.try_refresh_shown_in_place().expect("in-place refresh succeeds");
    assert_eq!(refreshed.len(), 1);
    assert!(images.pages[slot.page].content_gen() > gen2);

    let p4 = painter
        .paint(&Scene::new(&instances, &atlas, &images, (w, h), clear), &mut Target::new(&mut buf, w, h))
        .expect("frame 4");
    assert!(p4.dirty_tiles > 0);
    assert_eq!(pixel_bgra(&buf, w, 10, 10), [255, 0, 0, 255]); // BGRA blue in patched quadrant
    assert_eq!(pixel_bgra(&buf, w, 20, 20), [0, 255, 0, 255]); // BGRA green untouched

    painter.reset_image_stamp_stats();
    let p5 = painter
        .paint(&Scene::new(&instances, &atlas, &images, (w, h), clear), &mut Target::new(&mut buf, w, h))
        .expect("frame 5");
    assert_eq!(p5.dirty_tiles, 0);
    assert_eq!(painter.image_stamp_stats().bytes_hashed, 0);
}

#[test]
fn mutating_sibling_slot_on_shared_page_keeps_unchanged_image_and_layer_cache_clean() {
    let atlas = Atlas::new();
    let mut images = ImageAtlas::default();
    let (w, h) = (256u32, 64u32);
    let clear = [0.0, 0.0, 0.0, 1.0];
    let mut buf = vec![0u8; (w * h * 4) as usize];
    let mut painter = CpuPainter::new(1);

    let px_a = Pixels::from_rgba(16, 16, [255u8, 0, 0, 255].repeat(16 * 16));
    let px_b = Pixels::from_rgba(16, 16, [0u8, 0, 255, 255].repeat(16 * 16));
    let slot_a = images.place(&px_a, [16.0, 16.0]).expect("place A");
    let slot_b = images.place(&px_b, [16.0, 16.0]).expect("place B");
    assert_eq!(slot_a.page, slot_b.page, "both 16x16 images share shelf page 0");

    let img_a = image_inst(slot_a.page, [4.0, 4.0, 16.0, 16.0], slot_a.rect.map(|v| v as f32));
    let img_b = image_inst(slot_b.page, [132.0, 4.0, 16.0, 16.0], slot_b.rect.map(|v| v as f32));
    let mut instances = cache_scope(7, 100, [4.0, 4.0, 16.0, 16.0], &[img_a]);
    instances.push(img_b);

    // Frame 1: caches layer A and paints both images.
    painter
        .paint(&Scene::new(&instances, &atlas, &images, (w, h), clear), &mut Target::new(&mut buf, w, h))
        .expect("frame 1");
    assert_eq!(painter.layer_cache_stats().misses, 1);
    assert_eq!(pixel_bgra(&buf, w, 10, 10), [0, 0, 255, 255]); // A = BGRA red
    assert_eq!(pixel_bgra(&buf, w, 138, 10), [255, 0, 0, 255]); // B = BGRA blue

    // Frame 2: general scene path (add rect) -> LayerCache hits with 0 image bytes hashed.
    painter.reset_image_stamp_stats();
    instances.push(rect_inst([200.0, 4.0, 16.0, 16.0], [1.0, 1.0, 1.0, 1.0]));
    painter
        .paint(&Scene::new(&instances, &atlas, &images, (w, h), clear), &mut Target::new(&mut buf, w, h))
        .expect("frame 2");
    assert_eq!(painter.layer_cache_stats().hits, 1);
    assert_eq!(painter.layer_cache_stats().misses, 1);
    assert_eq!(painter.image_stamp_stats().bytes_hashed, 0);

    // Frame 3: mutate ONLY image B on the shared page -> B repaints, A's LayerCache stays valid.
    px_b.set(16, 16, [255u8, 255, 0, 255].repeat(16 * 16)); // RGBA yellow
    let slot_b2 = images.place(&px_b, [16.0, 16.0]).expect("update B");
    assert_eq!((slot_b2.page, slot_b2.rect), (slot_b.page, slot_b.rect));
    let p3 = painter
        .paint(&Scene::new(&instances, &atlas, &images, (w, h), clear), &mut Target::new(&mut buf, w, h))
        .expect("frame 3");
    assert_eq!(p3.dirty_tiles, 1, "only image B's tile should repaint when B mutates");
    assert_eq!(painter.layer_cache_stats().misses, 1, "unchanged cached layer A must stay valid");
    assert_eq!(pixel_bgra(&buf, w, 138, 10), [0, 255, 255, 255]); // BGRA yellow
    assert_eq!(pixel_bgra(&buf, w, 10, 10), [0, 0, 255, 255]); // A still BGRA red

    // Frame 4: mutate image A inside cached layer -> LayerCache invalidates and repaints cyan.
    px_a.set(16, 16, [0u8, 255, 255, 255].repeat(16 * 16)); // RGBA cyan
    let slot_a2 = images.place(&px_a, [16.0, 16.0]).expect("update A");
    assert_eq!((slot_a2.page, slot_a2.rect), (slot_a.page, slot_a.rect));
    let p4 = painter
        .paint(&Scene::new(&instances, &atlas, &images, (w, h), clear), &mut Target::new(&mut buf, w, h))
        .expect("frame 4");
    assert!(p4.dirty_tiles > 0);
    assert_eq!(painter.layer_cache_stats().misses, 2, "mutated image A must invalidate LayerCache");
    assert_eq!(pixel_bgra(&buf, w, 10, 10), [255, 255, 0, 255]); // BGRA cyan
}

#[test]
fn sub_texel_crop_recreated_page_and_untracked_page_never_false_unchanged() {
    let atlas = Atlas::new();
    let mut images = ImageAtlas::default();
    let (w, h) = (64u32, 32u32);
    let clear = [0.0, 0.0, 0.0, 1.0];
    let mut buf = vec![0u8; (w * h * 4) as usize];
    let mut painter = CpuPainter::new(1);

    // 1. Sub-texel crop (0 < uv.w < 1, 0 < uv.h < 1) samples texel `lo` (4 bytes).
    let px = Pixels::from_rgba(4, 4, [255u8, 0, 0, 255].repeat(16));
    let slot = images.place(&px, [4.0, 4.0]).expect("place 4x4");
    let old_page_id = images.pages[slot.page].page_id();
    let sub_uv = [slot.rect[0] as f32, slot.rect[1] as f32, 0.5, 0.5];
    let instances = [image_inst(slot.page, [4.0, 4.0, 16.0, 16.0], sub_uv)];

    painter
        .paint(&Scene::new(&instances, &atlas, &images, (w, h), clear), &mut Target::new(&mut buf, w, h))
        .expect("sub-texel frame 1");
    assert_eq!(painter.image_stamp_stats().bytes_hashed, 4, "sub-texel crop must hash the 1 sampled texel");
    assert_eq!(pixel_bgra(&buf, w, 10, 10), [0, 0, 255, 255]);

    painter.reset_image_stamp_stats();
    let p2 = painter
        .paint(&Scene::new(&instances, &atlas, &images, (w, h), clear), &mut Target::new(&mut buf, w, h))
        .expect("sub-texel frame 2");
    assert_eq!(p2.dirty_tiles, 0);
    assert_eq!(painter.image_stamp_stats().bytes_hashed, 0);

    px.set(4, 4, [0u8, 0, 255, 255].repeat(16));
    let slot_updated = images.place(&px, [4.0, 4.0]).expect("update sub-texel");
    assert_eq!((slot_updated.page, slot_updated.rect), (slot.page, slot.rect));
    let p3 = painter
        .paint(&Scene::new(&instances, &atlas, &images, (w, h), clear), &mut Target::new(&mut buf, w, h))
        .expect("sub-texel frame 3");
    assert!(p3.dirty_tiles > 0, "mutating texel lo under a sub-texel crop must repaint");
    assert_eq!(pixel_bgra(&buf, w, 10, 10), [255, 0, 0, 255]);

    // 2. Clearing and recreating the atlas at the exact same (page=0, rect=[0,0,4,4]) changes page_id.
    assert!(images.clear());
    let fresh = Pixels::from_rgba(4, 4, [0u8, 255, 0, 255].repeat(16));
    let slot_fresh = images.place(&fresh, [4.0, 4.0]).expect("place fresh after clear");
    assert_eq!((slot_fresh.page, slot_fresh.rect), (slot.page, slot.rect));
    assert_ne!(images.pages[slot_fresh.page].page_id(), old_page_id);
    let p4 = painter
        .paint(&Scene::new(&instances, &atlas, &images, (w, h), clear), &mut Target::new(&mut buf, w, h))
        .expect("recreated page frame");
    assert!(p4.dirty_tiles > 0, "recreated page at same index/UV must repaint");
    assert_eq!(pixel_bgra(&buf, w, 10, 10), [0, 255, 0, 255]);

    // 3. Untracked / wrapped synthetic page (page_id == 0, content_gen == 0) never caches or skips.
    let synth_inst = [image_inst(0, [4.0, 4.0, 16.0, 16.0], [0.0, 0.0, 4.0, 4.0])];
    let red_bytes = [255u8, 0, 0, 255].repeat(16);
    let blue_bytes = [0u8, 0, 255, 255].repeat(16);
    let empty_images = ImageAtlas::default();
    let mut s_red = Scene::new(&synth_inst, &atlas, &empty_images, (w, h), clear);
    s_red.images = [Image::untracked(4, Cow::Borrowed(&red_bytes))].into_iter().collect();
    painter.paint(&s_red, &mut Target::new(&mut buf, w, h)).expect("untracked red");
    assert_eq!(pixel_bgra(&buf, w, 10, 10), [0, 0, 255, 255]);
    assert_eq!(painter.image_stamp_stats().cached_entries, 0, "untracked pages must not populate cache");

    let mut s_blue = Scene::new(&synth_inst, &atlas, &empty_images, (w, h), clear);
    s_blue.images = [Image::untracked(4, Cow::Borrowed(&blue_bytes))].into_iter().collect();
    let p_blue = painter.paint(&s_blue, &mut Target::new(&mut buf, w, h)).expect("untracked blue");
    assert!(p_blue.dirty_tiles > 0, "untracked/wrapped page must detect changed pixels");
    assert_eq!(pixel_bgra(&buf, w, 10, 10), [255, 0, 0, 255]);
    assert_eq!(painter.image_stamp_stats().cached_entries, 0);
}

#[test]
fn cache_capacity_stays_bounded_and_prunes_superseded_epochs() {
    let atlas = Atlas::new();
    let mut images = ImageAtlas::default();
    let px = Pixels::from_rgba(64, 64, [120u8, 80, 40, 255].repeat(64 * 64));
    let slot = images.place(&px, [64.0, 64.0]).expect("place");
    let mut stamps = ImageStamps::default();
    let scene = Scene::new(&[], &atlas, &images, (64, 64), [0.0; 4]);

    let total = MAX_CACHED_CROPS + 64;
    for k in 0..total {
        let x = slot.rect[0] as f32 + (k % 60) as f32;
        let y = slot.rect[1] as f32 + ((k / 60) % 60) as f32;
        let w = 1.0 + (k % 4) as f32;
        let inst = image_inst(slot.page, [0.0, 0.0, 16.0, 16.0], [x, y, w, 1.0]);
        assert_ne!(stamps.hash_image(&scene, &inst, 0), 0);
        assert!(stamps.stats().cached_entries <= MAX_CACHED_CROPS);
    }
    assert_eq!(stamps.stats().cached_entries, MAX_CACHED_CROPS);
    stamps.observe_scene(&scene);
    assert_eq!(stamps.stats().cached_entries, MAX_CACHED_CROPS);

    // Advancing content_gen prunes all entries from the superseded epoch on observe_scene.
    px.set(64, 64, [10u8, 20, 30, 255].repeat(64 * 64));
    let slot_updated = images.place(&px, [64.0, 64.0]).expect("update");
    assert_eq!((slot_updated.page, slot_updated.rect), (slot.page, slot.rect));
    let scene2 = Scene::new(&[], &atlas, &images, (64, 64), [0.0; 4]);
    stamps.observe_scene(&scene2);
    assert_eq!(stamps.stats().cached_entries, 0, "superseded epoch entries must be pruned");
}

#[test]
fn parallel_damage_hashes_hits_stamps_with_zero_bytes_hashed_on_steady_frame() {
    let atlas = Atlas::new();
    let mut images = ImageAtlas::default();
    let (w, h) = (256u32, 128u32);
    let clear = [0.0, 0.0, 0.0, 1.0];
    let mut buf = vec![0u8; (w * h * 4) as usize];
    let mut painter = CpuPainter::new(2);

    let px = Pixels::from_rgba(32, 32, [40u8, 200, 120, 255].repeat(32 * 32));
    let slot = images.place(&px, [32.0, 32.0]).expect("place 32x32");

    // > PARALLEL_HASH_MIN (2048) instances so damage::hashes takes its multi-threaded path.
    let mut instances = Vec::with_capacity(2102);
    instances.push(image_inst(slot.page, [0.0, 0.0, 32.0, 32.0], slot.rect.map(|v| v as f32)));
    for k in 0..2100usize {
        let x = 64.0 + (k % 120) as f32;
        let y = (k / 120) as f32;
        instances.push(rect_inst([x, y, 2.0, 2.0], [0.5, 0.5, 0.5, 1.0]));
    }

    painter
        .paint(&Scene::new(&instances, &atlas, &images, (w, h), clear), &mut Target::new(&mut buf, w, h))
        .expect("parallel cold frame");
    assert_eq!(painter.image_stamp_stats().bytes_hashed, 32 * 32 * 4);

    // Append 1 rect to bail out of recoloured() and run parallel damage::hashes again.
    painter.reset_image_stamp_stats();
    instances.push(rect_inst([200.0, 66.0, 16.0, 16.0], [1.0, 0.0, 0.0, 1.0]));
    let p2 = painter
        .paint(&Scene::new(&instances, &atlas, &images, (w, h), clear), &mut Target::new(&mut buf, w, h))
        .expect("parallel steady frame");
    assert_eq!(p2.dirty_tiles, 1);
    let s2 = painter.image_stamp_stats();
    assert_eq!(s2.bytes_hashed, 0, "parallel damage::hashes must hit cached crop digest lock-free");
    assert!(s2.cache_hits >= 1);
    assert_eq!(s2.cache_misses, 0);
}

#[test]
fn hash_image_with_sampling_distinguishes_wrapped_border_origin_and_period() {
    let atlas = Atlas::new();
    let mut images = ImageAtlas::default();
    let (w, h) = (64u32, 64u32);
    let clear = [0.0, 0.0, 0.0, 1.0];
    let mut buf = vec![0u8; (w * h * 4) as usize];
    let mut painter = CpuPainter::new(1);

    // 2x2 tile: column 0 = RGBA red, column 1 = RGBA blue.
    let tile_rgba = vec![
        255, 0, 0, 255, 0, 0, 255, 255,
        255, 0, 0, 255, 0, 0, 255, 255,
    ];
    let px = Pixels::from_rgba(2, 2, tile_rgba);
    let slot = images.place(&px, [2.0, 2.0]).expect("place 2x2 tile");

    let mut base = image_inst(slot.page, [4.0, 4.0, 16.0, 16.0], slot.rect.map(|v| v as f32));
    base.params[2] = IMAGE_FLAG_NEAREST as f32;
    base.params[3] = IMAGE_WRAP_REPEAT as f32;
    base.border = [4.0, 4.0, 8.0, 8.0];

    let scene = Scene::new(&[], &atlas, &images, (w, h), clear);
    let mut stamps = ImageStamps::default();
    let h_base = stamps.hash_image_with_sampling(&scene, &base, 0);
    for (label, border) in [
        ("origin x", [0.0, 4.0, 8.0, 8.0]),
        ("origin y", [4.0, 0.0, 8.0, 8.0]),
        ("period w", [4.0, 4.0, 6.0, 8.0]),
        ("period h", [4.0, 4.0, 8.0, 6.0]),
    ] {
        let mut variant = base;
        variant.border = border;
        assert_ne!(
            stamps.hash_image_with_sampling(&scene, &variant, 0),
            h_base,
            "wrapped {label} change must produce a distinct sampling hash"
        );
    }

    // LayerCache validation must invalidate when wrapped border origin or period changes.
    let f1 = cache_scope(11, 200, [4.0, 4.0, 16.0, 16.0], &[base]);
    painter
        .paint(&Scene::new(&f1, &atlas, &images, (w, h), clear), &mut Target::new(&mut buf, w, h))
        .expect("wrapped frame 1");
    assert_eq!(painter.layer_cache_stats().misses, 1);
    assert_eq!(pixel_bgra(&buf, w, 6, 6), [0, 0, 255, 255]); // texel 0 -> BGRA red

    let mut shifted_origin = base;
    shifted_origin.border = [0.0, 4.0, 8.0, 8.0];
    let f2 = cache_scope(11, 200, [4.0, 4.0, 16.0, 16.0], &[shifted_origin]);
    painter
        .paint(&Scene::new(&f2, &atlas, &images, (w, h), clear), &mut Target::new(&mut buf, w, h))
        .expect("wrapped frame 2");
    assert_eq!(painter.layer_cache_stats().misses, 2, "wrapped border origin change must invalidate LayerCache");
    assert_eq!(pixel_bgra(&buf, w, 6, 6), [255, 0, 0, 255]); // texel 1 -> BGRA blue

    let mut changed_period = shifted_origin;
    changed_period.border = [0.0, 4.0, 6.0, 8.0];
    let f3 = cache_scope(11, 200, [4.0, 4.0, 16.0, 16.0], &[changed_period]);
    painter
        .paint(&Scene::new(&f3, &atlas, &images, (w, h), clear), &mut Target::new(&mut buf, w, h))
        .expect("wrapped frame 3");
    assert_eq!(painter.layer_cache_stats().misses, 3, "wrapped border period change must invalidate LayerCache");
    assert_eq!(pixel_bgra(&buf, w, 6, 6), [0, 0, 255, 255]); // texel 0 -> BGRA red
}

#[test]
fn gpu_backed_read_page_rgba_bypasses_stamp_cache_and_detects_live_pixel_updates() {
    let atlas = Atlas::new();
    let mut images = ImageAtlas::default();
    let (w, h) = (96u32, 48u32);
    let clear = [0.0, 0.0, 0.0, 1.0];
    let mut buf = vec![0u8; (w * h * 4) as usize];
    let mut painter = CpuPainter::new(1);

    let px = Pixels::from_rgba(16, 16, [255u8, 0, 0, 255].repeat(16 * 16));
    let slot = images.place(&px, [16.0, 16.0]).expect("place live image");
    images.set_backing(Backing::Gpu);
    assert!(images.pages[slot.page].data().is_empty());
    assert!(images.pages[slot.page].is_active());
    let gen_before = images.pages[slot.page].content_gen();

    let uv = slot.rect.map(|v| v as f32);
    let direct = image_inst(slot.page, [4.0, 4.0, 16.0, 16.0], uv);
    let layered = image_inst(slot.page, [36.0, 4.0, 16.0, 16.0], uv);
    let mut instances = vec![direct];
    instances.extend(cache_scope(12, 300, [36.0, 4.0, 16.0, 16.0], &[layered]));

    painter
        .paint(&Scene::new(&instances, &atlas, &images, (w, h), clear), &mut Target::new(&mut buf, w, h))
        .expect("gpu-backed frame 1");
    assert_eq!(pixel_bgra(&buf, w, 10, 10), [0, 0, 255, 255]); // BGRA red
    assert_eq!(pixel_bgra(&buf, w, 42, 10), [0, 0, 255, 255]); // BGRA red
    assert_eq!(painter.layer_cache_stats().misses, 1);
    assert_eq!(painter.image_stamp_stats().cached_entries, 0, "read_page_rgba pages must not populate stamp cache");

    // Mutate the live Pixels source directly without touching ImageAtlas (content_gen stays equal).
    px.set(16, 16, [0u8, 0, 255, 255].repeat(16 * 16));
    assert_eq!(images.pages[slot.page].content_gen(), gen_before);

    let p2 = painter
        .paint(&Scene::new(&instances, &atlas, &images, (w, h), clear), &mut Target::new(&mut buf, w, h))
        .expect("gpu-backed frame 2");
    assert!(p2.dirty_tiles > 0, "live pixel mutation behind read_page_rgba must repaint");
    assert_eq!(pixel_bgra(&buf, w, 10, 10), [255, 0, 0, 255]); // BGRA blue
    assert_eq!(pixel_bgra(&buf, w, 42, 10), [255, 0, 0, 255]); // BGRA blue
    assert_eq!(painter.layer_cache_stats().misses, 2, "live pixel mutation must invalidate LayerCache");
    assert_eq!(painter.image_stamp_stats().cached_entries, 0);
}

#[test]
fn parallel_miss_map_is_capped_and_soft_trim_and_give_back_drop_stale_crops() {
    let atlas = Atlas::new();
    let mut images = ImageAtlas::default();
    let (w, h) = (128u32, 64u32);
    let clear = [0.0, 0.0, 0.0, 1.0];
    let mut buf = vec![0u8; (w * h * 4) as usize];

    // 1. Per-frame parallel miss accumulation map never grows past MAX_CACHED_CROPS.
    let burst_px = Pixels::from_rgba(64, 64, [90u8, 140, 210, 255].repeat(64 * 64));
    let burst_slot = images.place(&burst_px, [64.0, 64.0]).expect("place burst image");
    let burst_scene = Scene::new(&[], &atlas, &images, (w, h), clear);
    let stamps = ImageStamps::default();
    let misses: Mutex<FxHashMap<CropKey, u64>> = Mutex::new(FxHashMap::default());
    for k in 0..(MAX_CACHED_CROPS + 64) {
        let x = burst_slot.rect[0] as f32 + (k % 60) as f32;
        let y = burst_slot.rect[1] as f32 + ((k / 60) % 60) as f32;
        let cw = 1.0 + (k % 4) as f32;
        let inst = image_inst(burst_slot.page, [0.0, 0.0, 16.0, 16.0], [x, y, cw, 1.0]);
        assert_ne!(stamps.hash_image_shared(&burst_scene, &inst, 0, &misses), 0);
    }
    assert_eq!(
        misses.lock().unwrap().len(),
        MAX_CACHED_CROPS,
        "per-frame miss map must be capped at MAX_CACHED_CROPS before absorb_misses"
    );

    // 2. trim_unused() keeps unshown crops during grace then evicts; give_back(false) trims immediately.
    let px_a = Pixels::from_rgba(16, 16, [255u8, 0, 0, 255].repeat(16 * 16));
    let px_b = Pixels::from_rgba(16, 16, [0u8, 255, 0, 255].repeat(16 * 16));
    let slot_a = images.place(&px_a, [16.0, 16.0]).expect("place A");
    let slot_b = images.place(&px_b, [16.0, 16.0]).expect("place B");
    let img_a = image_inst(slot_a.page, [4.0, 4.0, 16.0, 16.0], slot_a.rect.map(|v| v as f32));
    let img_b = image_inst(slot_b.page, [36.0, 4.0, 16.0, 16.0], slot_b.rect.map(|v| v as f32));

    let mut painter = CpuPainter::new(1);
    let mut resident = HashMap::new();
    let both = [img_a, img_b];
    painter
        .paint(&Scene::new(&both, &atlas, &images, (w, h), clear), &mut Target::new(&mut buf, w, h))
        .expect("frame 1");
    assert_eq!(painter.image_stamp_stats().cached_entries, 2);

    // 3 frames touching only B (moving rect forces general path): A stays warm during grace.
    for step in 0..3u32 {
        let frame = [img_b, rect_inst([64.0 + step as f32, 4.0, 8.0, 8.0], [1.0; 4])];
        painter
            .paint(&Scene::new(&frame, &atlas, &images, (w, h), clear), &mut Target::new(&mut buf, w, h))
            .expect("grace frame");
        painter.trim_unused(&mut resident);
        assert_eq!(painter.image_stamp_stats().cached_entries, 2, "step {step}: A stays within trim grace");
    }
    // 4th untouched frame: trim_unused() drops stale crop A while keeping active crop B.
    let frame4 = [img_b, rect_inst([70.0, 4.0, 8.0, 8.0], [1.0; 4])];
    painter
        .paint(&Scene::new(&frame4, &atlas, &images, (w, h), clear), &mut Target::new(&mut buf, w, h))
        .expect("frame 5");
    painter.trim_unused(&mut resident);
    assert_eq!(painter.image_stamp_stats().cached_entries, 1, "trim_unused must evict stale crop A");

    // Re-populate both, then paint only B and soft-rest via give_back(false).
    painter
        .paint(&Scene::new(&both, &atlas, &images, (w, h), clear), &mut Target::new(&mut buf, w, h))
        .expect("repopulate both");
    assert_eq!(painter.image_stamp_stats().cached_entries, 2);
    let only_b = [img_b];
    painter
        .paint(&Scene::new(&only_b, &atlas, &images, (w, h), clear), &mut Target::new(&mut buf, w, h))
        .expect("only B");
    assert!(!painter.give_back(false, &mut resident));
    assert_eq!(painter.image_stamp_stats().cached_entries, 1, "give_back(false) drops unshown crop immediately");

    // Wake-up identical frame after give_back(false) still hits zero-rehash observed fast path.
    painter.reset_image_stamp_stats();
    let wake = painter
        .paint(&Scene::new(&only_b, &atlas, &images, (w, h), clear), &mut Target::new(&mut buf, w, h))
        .expect("wake after soft rest");
    assert_eq!(wake.dirty_tiles, 0);
    assert_eq!(painter.image_stamp_stats().bytes_hashed, 0);

    // Full rest via give_back(true) releases all retained crop digests.
    assert!(!painter.give_back(true, &mut resident));
    assert_eq!(painter.image_stamp_stats().cached_entries, 0);
}

#[test]
fn direct_data_mut_auto_bumps_content_gen_and_invalidates_cached_cpu_crop() {
    let atlas = Atlas::new();
    let mut images = ImageAtlas::default();
    let (w, h) = (64u32, 64u32);
    let clear = [0.0, 0.0, 0.0, 1.0];
    let mut buf = vec![0u8; (w * h * 4) as usize];
    let mut painter = CpuPainter::new(1);

    let px = Pixels::from_rgba(16, 16, [255u8, 0, 0, 255].repeat(16 * 16));
    let slot = images.place(&px, [16.0, 16.0]).expect("place 16x16 red");
    let instances = [image_inst(slot.page, [8.0, 8.0, 16.0, 16.0], slot.rect.map(|v| v as f32))];

    painter
        .paint(&Scene::new(&instances, &atlas, &images, (w, h), clear), &mut Target::new(&mut buf, w, h))
        .expect("initial paint");
    assert_eq!(pixel_bgra(&buf, w, 12, 12), [0, 0, 255, 255]); // BGRA red

    // Direct in-place texel mutation via `data_mut()` must automatically advance `content_gen`.
    let gen_before = images.pages[slot.page].content_gen();
    let page_w = images.pages[slot.page].width;
    let [sx, sy, sw, sh] = slot.rect;
    {
        let data = images.pages[slot.page].data_mut();
        for y in sy..sy + sh {
            for x in sx..sx + sw {
                let at = ((y * page_w + x) * 4) as usize;
                data[at..at + 4].copy_from_slice(&[0, 255, 0, 255]); // RGBA green
            }
        }
    }
    assert!(images.pages[slot.page].content_gen() > gen_before);

    painter.reset_image_stamp_stats();
    let p2 = painter
        .paint(&Scene::new(&instances, &atlas, &images, (w, h), clear), &mut Target::new(&mut buf, w, h))
        .expect("repaint after data_mut");
    assert!(p2.dirty_tiles > 0, "data_mut texel edit must dirty painted tiles");
    assert_eq!(painter.image_stamp_stats().bytes_hashed, 16 * 16 * 4);
    assert_eq!(pixel_bgra(&buf, w, 12, 12), [0, 255, 0, 255]); // BGRA green
}

#[test]
fn cpu_painter_gpu_only_pixels_retains_on_cpu_backing_and_recovers_after_gpu_release() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (w, h) = (32u32, 32u32);
    let clear = [0.0, 0.0, 0.0, 1.0];
    let atlas = Atlas::new();

    // 1. Default Backing::Cpu (CpuPainter / handover): paints exact pixels and keeps CPU bytes.
    let cpu_px = Pixels::from_rgba_gpu_only(16, 16, [200, 40, 60, 255].repeat(16 * 16));
    let mut cpu_images = ImageAtlas::default();
    let cpu_slot = cpu_images.place(&cpu_px, [16.0, 16.0]).expect("place in CPU backing");
    let cpu_insts = [image_inst(cpu_slot.page, [0.0, 0.0, 16.0, 16.0], cpu_slot.rect.map(|v| v as f32))];
    let mut painter = CpuPainter::new(1);
    let mut buf = vec![0u8; (w * h * 4) as usize];
    painter
        .paint(&Scene::new(&cpu_insts, &atlas, &cpu_images, (w, h), clear).srgb_blend(true), &mut Target::new(&mut buf, w, h))
        .expect("CPU backing paint");
    let px_bgra = pixel_bgra(&buf, w, 8, 8);
    assert!(px_bgra[2] > 180 && px_bgra[0] > 40, "CPU backing paints exact pixels: {px_bgra:?}");
    assert!(cpu_px.with_rgba(|_, _, _| ()).is_some(), "Backing::Cpu retains GPU-only CPU bytes");
    assert!(!cpu_px.needs_reload());

    // 2. Backing::Gpu after upload release: CpuPainter read_page_rgba() triggers reload and recovers.
    let gpu_px = Pixels::from_rgba_gpu_only(16, 16, [200, 40, 60, 255].repeat(16 * 16));
    let reloads = Arc::new(AtomicUsize::new(0));
    let reloads_cb = Arc::clone(&reloads);
    gpu_px.on_reload(move |_| {
        reloads_cb.fetch_add(1, Ordering::SeqCst);
    });
    let mut gpu_images = ImageAtlas::default();
    gpu_images.set_backing(Backing::Gpu);
    let gpu_slot = gpu_images.place(&gpu_px, [16.0, 16.0]).expect("place in GPU backing");
    gpu_images.drain_page_uploads(gpu_slot.page, false, |_, _, _, _, _| {});
    assert!(gpu_px.with_rgba(|_, _, _| ()).is_none());

    let gpu_insts = [image_inst(gpu_slot.page, [0.0, 0.0, 16.0, 16.0], gpu_slot.rect.map(|v| v as f32))];
    let mut gpu_painter = CpuPainter::new(1);
    let mut gpu_buf = vec![0u8; (w * h * 4) as usize];
    gpu_painter
        .paint(&Scene::new(&gpu_insts, &atlas, &gpu_images, (w, h), clear).srgb_blend(true), &mut Target::new(&mut gpu_buf, w, h))
        .expect("frame 1 fallback paint");
    assert_eq!(pixel_bgra(&gpu_buf, w, 8, 8), [0, 0, 0, 255], "draws transparent before resupply");
    assert!(gpu_px.needs_reload(), "read_page_rgba fallback must latch needs_reload");
    assert_eq!(reloads.load(Ordering::SeqCst), 1);

    gpu_px.set_gpu_only(16, 16, [200, 40, 60, 255].repeat(16 * 16));
    assert!(!gpu_px.needs_reload());
    let p2 = gpu_painter
        .paint(&Scene::new(&gpu_insts, &atlas, &gpu_images, (w, h), clear).srgb_blend(true), &mut Target::new(&mut gpu_buf, w, h))
        .expect("frame 2 recovered paint");
    assert!(p2.dirty_tiles > 0);
    let recovered = pixel_bgra(&gpu_buf, w, 8, 8);
    assert!(recovered[2] > 180 && recovered[0] > 40, "re-supplied pixel must paint: {recovered:?}");
}
