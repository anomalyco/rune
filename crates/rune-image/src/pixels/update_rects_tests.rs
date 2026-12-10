use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::atlas::{Backing, IMAGE_ATLAS_MAX_PAGES, ImageAtlas};
use crate::pixels::Pixels;

fn filled(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
    rgba.repeat((w * h) as usize)
}

fn paint_rect(buf: &mut [u8], width: u32, [rx, ry, rw, rh]: [u32; 4], rgba: [u8; 4]) {
    for y in ry..ry + rh {
        for x in rx..rx + rw {
            let off = ((y * width + x) * 4) as usize;
            buf[off..off + 4].copy_from_slice(&rgba);
        }
    }
}

fn pixel_at(buf: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let off = ((y * width + x) * 4) as usize;
    buf[off..off + 4].try_into().unwrap()
}

fn drain_rects(atlas: &mut ImageAtlas, page: usize, force_full: bool) -> Vec<([u32; 4], Vec<u8>)> {
    let mut out = Vec::new();
    atlas.drain_page_uploads(page, force_full, |x, y, w, h, bytes| {
        out.push(([x, y, w, h], bytes.to_vec()));
    });
    out
}

#[test]
fn update_rects_initial_frame_falls_back_to_full_replace_and_wakes() {
    let px = Pixels::new();
    let wakes = Arc::new(AtomicUsize::new(0));
    let w_clone = Arc::clone(&wakes);
    let wake = rune_core::live::Wake::new(Arc::new(move || { w_clone.fetch_add(1, Ordering::SeqCst); }));
    let _sub = px.source.subscribe(&wake);

    let fb = filled(8, 6, [10, 20, 30, 255]);
    // Even with empty rects, the initial frame falls back to a full replace.
    px.update_rects(8, 6, &fb, &[]);
    assert_eq!(px.size(), (8, 6));
    assert_eq!(px.to_rgba(), Some((8, 6, fb.clone())));
    assert_eq!(wakes.load(Ordering::SeqCst), 1);

    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    let placed = atlas.place(&px, [8.0, 6.0]).unwrap();
    let uploads = drain_rects(&mut atlas, placed.page, false);
    assert_eq!(uploads.len(), 1);
    assert_eq!(uploads[0].0, placed.rect);
    assert_eq!(uploads[0].1, fb);
}

#[test]
fn update_rects_patches_in_place_and_uploads_only_dirty_subrects_gpu_and_cpu() {
    let (w, h) = (64, 48);
    let mut fb = filled(w, h, [10, 20, 30, 255]);
    let px = Pixels::from_rgba(w, h, fb.clone());
    let ptr_before = px.rgba_arc_ptr().unwrap();

    // Place a neighbor ahead of `px` so `px` starts at a non-zero shelf x offset.
    let neighbor = Pixels::from_rgba(16, 48, filled(16, 48, [99, 88, 77, 255]));
    let mut gpu_atlas = ImageAtlas::default();
    gpu_atlas.set_backing(Backing::Gpu);
    let p_neighbor = gpu_atlas.place(&neighbor, [16.0, 48.0]).unwrap();
    let p_gpu = gpu_atlas.place(&px, [w as f32, h as f32]).unwrap();
    assert_eq!(p_gpu.page, p_neighbor.page);
    assert!(p_gpu.rect[0] >= 16, "px should sit beside neighbor at non-zero x");
    let _ = drain_rects(&mut gpu_atlas, p_gpu.page, false);

    let mut cpu_atlas = ImageAtlas::default();
    let p_cpu = cpu_atlas.place(&px, [w as f32, h as f32]).unwrap();
    cpu_atlas.pages[p_cpu.page].dirty = None;

    let (_, _, held_before) = gpu_atlas
        .place_at_filtered_held(&px, [w as f32, h as f32], None, crate::place::ImageFilter::Linear)
        .unwrap();
    let held_before = held_before.unwrap();
    assert!(gpu_atlas.can_hold(&held_before));

    // Mutate two small regions AND also mutate an unlisted pixel in `fb` to prove only `rects` copy.
    let r1 = [4, 6, 8, 5];
    let r2 = [40, 24, 12, 10];
    paint_rect(&mut fb, w, r1, [200, 40, 20, 255]);
    paint_rect(&mut fb, w, r2, [20, 210, 90, 255]);
    paint_rect(&mut fb, w, [0, 0, 2, 2], [255, 255, 255, 255]); // NOT in `rects`

    px.update_rects(w, h, &fb, &[r1, r2]);
    assert_eq!(px.rgba_arc_ptr(), Some(ptr_before), "unshared update_rects reuses Arc in place");
    assert!(!gpu_atlas.can_hold(&held_before), "atomic generation mirror invalidates Held immediately");

    // Verify stored pixels: r1 and r2 updated, unlisted [0,0] kept original color.
    let (_, _, stored) = px.to_rgba().unwrap();
    assert_eq!(pixel_at(&stored, w, 0, 0), [10, 20, 30, 255]);
    assert_eq!(pixel_at(&stored, w, 5, 7), [200, 40, 20, 255]);
    assert_eq!(pixel_at(&stored, w, 45, 28), [20, 210, 90, 255]);

    // GPU-backed atlas queues ONLY the two dirty sub-rectangles at slot-offset coordinates.
    assert_eq!(gpu_atlas.place(&px, [w as f32, h as f32]), Some(p_gpu));
    assert_eq!(gpu_atlas.pages[p_gpu.page].dirty, Some((p_gpu.rect[1] + 6, p_gpu.rect[1] + 34)));
    let uploads = drain_rects(&mut gpu_atlas, p_gpu.page, false);
    assert_eq!(uploads.len(), 2, "must upload exactly two dirty sub-rectangles");
    assert_eq!(uploads[0].0, [p_gpu.rect[0] + 4, p_gpu.rect[1] + 6, 8, 5]);
    assert_eq!(uploads[0].1, filled(8, 5, [200, 40, 20, 255]));
    assert_eq!(uploads[1].0, [p_gpu.rect[0] + 40, p_gpu.rect[1] + 24, 12, 10]);
    assert_eq!(uploads[1].1, filled(12, 10, [20, 210, 90, 255]));

    // CPU-backed atlas copies ONLY the 5 + 10 = 15 dirty rows, not all 48 rows.
    let mut copied_rows = 0usize;
    cpu_atlas.place_at_with_copy_hook(&px, [w as f32, h as f32], None, |_| copied_rows += 1);
    assert_eq!(copied_rows, 15, "CPU atlas copies only dirty sub-rect rows");
    assert_eq!(cpu_atlas.pages[p_cpu.page].dirty, Some((p_cpu.rect[1] + 6, p_cpu.rect[1] + 34)));
    let page = &cpu_atlas.pages[p_cpu.page];
    assert_eq!(pixel_at(page.data(), page.width, p_cpu.rect[0] + 5, p_cpu.rect[1] + 7), [200, 40, 20, 255]);
    assert_eq!(pixel_at(page.data(), page.width, p_cpu.rect[0] + 45, p_cpu.rect[1] + 28), [20, 210, 90, 255]);
    assert_eq!(pixel_at(page.data(), page.width, p_cpu.rect[0], p_cpu.rect[1]), [10, 20, 30, 255]);
}

#[test]
fn update_rects_clips_bounds_ignores_invalid_src_and_noops_on_empty_rects() {
    let (w, h) = (16, 12);
    let mut fb = filled(w, h, [1, 2, 3, 255]);
    let px = Pixels::from_rgba(w, h, fb.clone());
    let wakes = Arc::new(AtomicUsize::new(0));
    let w_clone = Arc::clone(&wakes);
    let wake = rune_core::live::Wake::new(Arc::new(move || { w_clone.fetch_add(1, Ordering::SeqCst); }));
    let _sub = px.source.subscribe(&wake);

    let sig0 = px.signature();
    // Mismatched src length or overflow is ignored without waking or changing pixels.
    px.update_rects(w, h, &fb[..fb.len() - 4], &[[0, 0, 4, 4]]);
    px.update_rects(u32::MAX, u32::MAX, &fb, &[[0, 0, 1, 1]]);
    assert_eq!(px.signature(), sig0);
    assert_eq!(wakes.load(Ordering::SeqCst), 0);

    // Empty / out-of-bounds / zero-size rects on a same-size frame are a complete no-op.
    px.update_rects(w, h, &fb, &[]);
    px.update_rects(w, h, &fb, &[[w, 0, 4, 4], [0, h, 4, 4], [2, 2, 0, 5], [2, 2, 5, 0], [u32::MAX, u32::MAX, 10, 10]]);
    assert_eq!(px.signature(), sig0);
    assert_eq!(wakes.load(Ordering::SeqCst), 0);

    // Partially out-of-bounds rect (including u32::MAX extent) clips cleanly to frame edges.
    paint_rect(&mut fb, w, [12, 9, 4, 3], [250, 100, 50, 255]);
    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    let placed = atlas.place(&px, [w as f32, h as f32]).unwrap();
    let _ = drain_rects(&mut atlas, placed.page, false);

    px.update_rects(w, h, &fb, &[[12, 9, u32::MAX, 100], [13, 10, 2, 1]]);
    assert_ne!(px.signature(), sig0);
    assert_eq!(wakes.load(Ordering::SeqCst), 1);

    atlas.place(&px, [w as f32, h as f32]).unwrap();
    let uploads = drain_rects(&mut atlas, placed.page, false);
    // The inner rect [13, 10, 2, 1] is contained in the clipped [12, 9, 4, 3] and deduplicated.
    assert_eq!(uploads.len(), 1);
    assert_eq!(uploads[0].0, [placed.rect[0] + 12, placed.rect[1] + 9, 4, 3]);
    assert_eq!(uploads[0].1, filled(4, 3, [250, 100, 50, 255]));

    // Clearing to empty dimensions (0, 0) clears the handle like `set`.
    px.update_rects(0, 0, &[], &[]);
    assert_eq!(px.size(), (0, 0));
    assert_eq!(px.to_rgba(), None);
}

#[test]
fn update_rects_falls_back_on_resize_mips_and_shared_cow_and_concurrent_reader() {
    let (w, h) = (16, 16);
    let mut fb = filled(w, h, [10, 10, 10, 255]);
    let shared: Arc<[u8]> = Arc::from(fb.clone());
    let px = Pixels::from_shared(w, h, Arc::clone(&shared));

    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    let p0 = atlas.place(&px, [16.0, 16.0]).unwrap();
    let _ = drain_rects(&mut atlas, p0.page, false);

    // 1. Patching a same-size SharedRgba promotes via CoW without mutating the caller's Arc<[u8]>
    // and still uploads only the dirty sub-rect.
    paint_rect(&mut fb, w, [2, 3, 4, 4], [200, 10, 10, 255]);
    px.update_rects(w, h, &fb, &[[2, 3, 4, 4]]);
    assert_eq!(&shared[..4], &[10, 10, 10, 255], "SharedRgba buffer must not be mutated");
    atlas.place(&px, [16.0, 16.0]).unwrap();
    let uploads = drain_rects(&mut atlas, p0.page, false);
    assert_eq!(uploads.len(), 1);
    assert_eq!(uploads[0].0, [p0.rect[0] + 2, p0.rect[1] + 3, 4, 4]);

    // 2. Concurrent `with_rgba` reader keeps seeing the intact pre-patch snapshot while `update_rects`
    // takes the CoW path and publishes the updated frame.
    let mut fb2 = fb.clone();
    paint_rect(&mut fb2, w, [8, 8, 4, 4], [10, 200, 10, 255]);
    let seen_inside = px.with_rgba(|rw, rh, bytes| {
        assert_eq!((rw, rh), (w, h));
        px.update_rects(w, h, &fb2, &[[8, 8, 4, 4]]);
        pixel_at(bytes, w, 9, 9)
    });
    assert_eq!(seen_inside, Some([10, 10, 10, 255]), "with_rgba reader must see old snapshot");
    let (_, _, after) = px.to_rgba().unwrap();
    assert_eq!(pixel_at(&after, w, 9, 9), [10, 200, 10, 255]);

    // 3. Resize falls back to full replace + full-slot upload.
    let fb_big = filled(24, 12, [40, 50, 60, 255]);
    px.update_rects(24, 12, &fb_big, &[[0, 0, 4, 4]]);
    assert_eq!(px.size(), (24, 12));
    assert_eq!(px.to_rgba(), Some((24, 12, fb_big.clone())));
    let p_big = atlas.place(&px, [24.0, 12.0]).unwrap();
    let uploads = drain_rects(&mut atlas, p_big.page, false);
    assert_eq!(uploads.len(), 1);
    assert_eq!(uploads[0].0, p_big.rect);
    assert_eq!(uploads[0].1, fb_big);

    // 4. Replacing decoded Mips (even at the same dimensions) falls back to full replace.
    let cache = crate::ImageCache::new(Arc::new(|| {}));
    cache.rgba_into(&px, 16, 16, filled(16, 16, [5, 5, 5, 255]));
    // Wait for off-thread mip store.
    for _ in 0..200 {
        if px.with_rgba(|_, _, _| ()).is_none() && px.size() == (16, 16) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(px.with_rgba(|_, _, _| ()), None, "px now holds decoded mips");
    let fb_raw = filled(16, 16, [70, 80, 90, 255]);
    px.update_rects(16, 16, &fb_raw, &[[0, 0, 2, 2]]);
    assert_eq!(px.to_rgba(), Some((16, 16, fb_raw)));
}

#[test]
fn update_rects_multi_atlas_lag_blinking_coalesce_and_history_overflow() {
    let (w, h) = (128, 128);
    let mut fb = filled(w, h, [0, 0, 0, 255]);
    let px = Pixels::from_rgba(w, h, fb.clone());

    let mut fast = ImageAtlas::default();
    let mut slow = ImageAtlas::default();
    let mut stalled = ImageAtlas::default();
    for a in [&mut fast, &mut slow, &mut stalled] {
        a.set_backing(Backing::Gpu);
        let p = a.place(&px, [128.0, 128.0]).unwrap();
        let _ = drain_rects(a, p.page, false);
    }

    // Two distinct rects across two updates: `fast` draws after each, `slow` draws after both.
    paint_rect(&mut fb, w, [0, 0, 4, 4], [255, 0, 0, 255]);
    px.update_rects(w, h, &fb, &[[0, 0, 4, 4]]);
    let pf = fast.place(&px, [128.0, 128.0]).unwrap();
    let uf1 = drain_rects(&mut fast, pf.page, false);
    assert_eq!(uf1.len(), 1);
    assert_eq!(uf1[0].0, [pf.rect[0], pf.rect[1], 4, 4]);

    paint_rect(&mut fb, w, [10, 10, 4, 4], [0, 255, 0, 255]);
    px.update_rects(w, h, &fb, &[[10, 10, 4, 4]]);
    fast.place(&px, [128.0, 128.0]).unwrap();
    let uf2 = drain_rects(&mut fast, pf.page, false);
    assert_eq!(uf2.len(), 1);
    assert_eq!(uf2[0].0, [pf.rect[0] + 10, pf.rect[1] + 10, 4, 4]);

    // `slow` catches up with BOTH rects (still partial, not full 128x128).
    let ps = slow.place(&px, [128.0, 128.0]).unwrap();
    let us = drain_rects(&mut slow, ps.page, false);
    assert_eq!(us.len(), 2);
    assert_eq!(us[0].0, [ps.rect[0], ps.rect[1], 4, 4]);
    assert_eq!(us[1].0, [ps.rect[0] + 10, ps.rect[1] + 10, 4, 4]);

    // Blinking cursor: 100 repeated updates to the same 4x4 rect must NOT overflow DirtyHistory.
    for i in 0..100u8 {
        paint_rect(&mut fb, w, [20, 20, 4, 4], [i, 0, 255 - i, 255]);
        px.update_rects(w, h, &fb, &[[20, 20, 4, 4]]);
    }
    slow.place(&px, [128.0, 128.0]).unwrap();
    let u_blink = drain_rects(&mut slow, ps.page, false);
    assert_eq!(u_blink.len(), 1, "repeated updates to same rect coalesce to one upload");
    assert_eq!(u_blink[0].0, [ps.rect[0] + 20, ps.rect[1] + 20, 4, 4]);

    // Now overflow DirtyHistory (> 64 distinct rects): `fast` catches up after each, `stalled`
    // falls back cleanly to a single full-slot upload.
    for i in 0..70u32 {
        let rx = (i % 16) * 8;
        let ry = (i / 16) * 8;
        paint_rect(&mut fb, w, [rx, ry, 2, 2], [i as u8, 128, 64, 255]);
        px.update_rects(w, h, &fb, &[[rx, ry, 2, 2]]);
    }
    let pst = stalled.place(&px, [128.0, 128.0]).unwrap();
    let ust = drain_rects(&mut stalled, pst.page, false);
    assert_eq!(ust.len(), 1);
    assert_eq!(ust[0].0, pst.rect, "overflowing dirty log falls back to full-slot upload");
    assert_eq!(ust[0].1, fb);
}

#[test]
fn update_rects_standalone_page_and_relocation_and_pending_interactions() {
    // Standalone (>1024 wide) remote-desktop framebuffer uploads only the changed 16x16 cursor.
    let (w, h) = (1280, 32);
    let mut fb = filled(w, h, [12, 34, 56, 255]);
    let px = Pixels::from_rgba(w, h, fb.clone());
    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    let p = atlas.place(&px, [w as f32, h as f32]).unwrap();
    assert_eq!(p.rect, [0, 0, w, h]);
    let _ = drain_rects(&mut atlas, p.page, false);

    paint_rect(&mut fb, w, [1100, 8, 16, 16], [240, 220, 10, 255]);
    px.update_rects(w, h, &fb, &[[1100, 8, 16, 16]]);
    atlas.place(&px, [w as f32, h as f32]).unwrap();
    let u = drain_rects(&mut atlas, p.page, false);
    assert_eq!(u.len(), 1);
    assert_eq!(u[0].0, [1100, 8, 16, 16]);
    assert_eq!(u[0].1.len(), 16 * 16 * 4);

    // Queued full-slot write followed by queued patch BEFORE drain_page_uploads preserves order
    // (both in drain_page_uploads and read_page_rgba), and a subsequent full `set` supersedes both.
    let mut fb2 = filled(w, h, [1, 1, 1, 255]);
    px.set(w, h, fb2.clone());
    atlas.place(&px, [w as f32, h as f32]).unwrap();
    paint_rect(&mut fb2, w, [4, 4, 8, 8], [250, 0, 250, 255]);
    px.update_rects(w, h, &fb2, &[[4, 4, 8, 8]]);
    atlas.place(&px, [w as f32, h as f32]).unwrap();
    let read = atlas.read_page_rgba(p.page);
    assert_eq!(pixel_at(&read, w, 6, 6), [250, 0, 250, 255]);
    assert_eq!(pixel_at(&read, w, 0, 0), [1, 1, 1, 255]);
    let u2 = drain_rects(&mut atlas, p.page, false);
    assert_eq!(u2.len(), 2, "full-slot write then sub-rect patch both drain in order");
    assert_eq!(u2[0].0, [0, 0, w, h]);
    assert_eq!(u2[1].0, [4, 4, 8, 8]);

    // Pending sub-rect patch superseded by a full `set` before drain uploads only once.
    paint_rect(&mut fb2, w, [20, 4, 8, 8], [9, 9, 9, 255]);
    px.update_rects(w, h, &fb2, &[[20, 4, 8, 8]]);
    atlas.place(&px, [w as f32, h as f32]).unwrap();
    let fb3 = filled(w, h, [77, 88, 99, 255]);
    px.set(w, h, fb3.clone());
    atlas.place(&px, [w as f32, h as f32]).unwrap();
    let u3 = drain_rects(&mut atlas, p.page, false);
    assert_eq!(u3.len(), 1, "full set drops superseded sub-rect patch");
    assert_eq!(u3[0].0, [0, 0, w, h]);
    assert_eq!(u3[0].1, fb3);

    // Slot relocation from an overflow page (> IMAGE_ATLAS_MAX_PAGES) falls back to full upload.
    let mut ov = ImageAtlas::default();
    ov.set_backing(Backing::Gpu);
    let fillers: Vec<Pixels> = (0..IMAGE_ATLAS_MAX_PAGES)
        .map(|i| Pixels::from_rgba(900, 900, filled(900, 900, [i as u8, 0, 0, 255])))
        .collect();
    let mut mover_fb = filled(900, 900, [10, 20, 30, 255]);
    let mover = Pixels::from_rgba(900, 900, mover_fb.clone());
    for f in &fillers { ov.place(f, [900.0, 900.0]).unwrap(); }
    let pm0 = ov.place(&mover, [900.0, 900.0]).unwrap();
    assert_eq!(pm0.page, IMAGE_ATLAS_MAX_PAGES);
    ov.end_frame();
    for i in 0..ov.pages.len() { let _ = drain_rects(&mut ov, i, false); }

    // Drop fillers[0] so page 0 becomes free and `mover` gets marked `relocate = true`.
    for f in &fillers[1..] { ov.place(f, [900.0, 900.0]).unwrap(); }
    ov.place(&mover, [900.0, 900.0]).unwrap();
    ov.end_frame();

    // Now partial-update `mover` on the exact frame it relocates: must upload the full 900x900 slot.
    paint_rect(&mut mover_fb, 900, [10, 10, 8, 8], [250, 240, 230, 255]);
    mover.update_rects(900, 900, &mover_fb, &[[10, 10, 8, 8]]);
    let pm1 = ov.place(&mover, [900.0, 900.0]).unwrap();
    assert!(pm1.page < IMAGE_ATLAS_MAX_PAGES, "mover relocated onto freed page");
    let um = drain_rects(&mut ov, pm1.page, false);
    assert_eq!(um.len(), 1);
    assert_eq!(um[0].0, pm1.rect, "relocated slot must fall back to full upload");
    assert_eq!(um[0].1.len(), 900 * 900 * 4);
}