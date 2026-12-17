use super::*;

#[test]
fn dropped_thumbnails_sharing_page_with_persistent_image_are_reclaimed() {
    let mut atlas = ImageAtlas::default();
    let persistent = Pixels::new();
    persistent.set(64, 64, [10, 20, 30, 255].repeat(64 * 64));
    let persistent_placed = atlas.place(&persistent, [64.0; 2]).unwrap();

    for f in 0..40u8 {
        assert_eq!(atlas.place(&persistent, [64.0; 2]), Some(persistent_placed));
        for t in 0..4u8 {
            let thumb = Pixels::new();
            thumb.set(256, 256, [f, t, 99, 255].repeat(256 * 256));
            assert!(atlas.place(&thumb, [256.0; 2]).is_some());
        }
        atlas.end_frame();
    }

    let bytes_after_frames: usize = atlas.pages.iter().map(|p| p.data().len()).sum();
    assert_eq!(
        atlas.pages.len(),
        1,
        "dropped thumbnails must reuse freed shelves on page 0 instead of spilling (pages={}, slots={}, bytes={bytes_after_frames})",
        atlas.pages.len(),
        atlas.slots.len(),
    );
    assert_eq!(
        atlas.slots.len(),
        5,
        "only the persistent image and the last frame's 4 thumbnails may remain (got {})",
        atlas.slots.len(),
    );
    assert!(bytes_after_frames <= 4 * 1024 * 1024);

    atlas.rest();
    let bytes_after_rest: usize = atlas.pages.iter().map(|p| p.data().len()).sum();
    assert_eq!(atlas.pages.len(), 1);
    assert_eq!(atlas.slots.len(), 1, "rest must forget dropped thumbnails on shared pages");
    assert_eq!(bytes_after_rest, 1024 * IMAGE_PAGE_START_ROWS as usize * 4, "rest shrinks page 0 back to IMAGE_PAGE_START_ROWS (256 KiB)");
    assert_eq!(atlas.place(&persistent, [64.0; 2]), Some(persistent_placed));
    let [x, y, ..] = persistent_placed.rect;
    let off = ((y * atlas.pages[0].width + x) * 4) as usize;
    assert_eq!(&atlas.pages[0].data()[off..off + 4], &[10, 20, 30, 255]);
}

#[test]
fn variable_size_dropped_thumbnails_coalesce_empty_bands_without_growing_pages() {
    let mut atlas = ImageAtlas::default();
    let persistent = Pixels::new();
    persistent.set(64, 64, [11, 22, 33, 255].repeat(64 * 64));
    let pin = atlas.place(&persistent, [64.0; 2]).unwrap();

    let sizes = [(200u32, 200u32), (300, 300), (400, 400), (450, 450), (180, 240), (320, 190)];
    for round in 0..24usize {
        let (w, h) = sizes[round % sizes.len()];
        assert_eq!(atlas.place(&persistent, [64.0; 2]), Some(pin));
        for k in 0..2u8 {
            let thumb = Pixels::new();
            thumb.set(w, h, [round as u8, k, 77, 255].repeat((w * h) as usize));
            assert!(atlas.place(&thumb, [w as f32, h as f32]).is_some());
        }
        atlas.end_frame();
    }

    assert!(atlas.pages.len() <= 2, "variable-size transient bursts stay bounded (pages={})", atlas.pages.len());
    assert_eq!(atlas.slots.len(), 3, "only persistent + last frame's 2 thumbnails remain");
    atlas.rest();
    assert_eq!(atlas.pages.len(), 1);
    assert_eq!(atlas.slots.len(), 1);
    assert_eq!(atlas.pages[0].height, IMAGE_PAGE_START_ROWS);
}

#[test]
fn persistent_icons_across_thumbnail_bursts_do_not_pin_successive_pages() {
    let mut atlas = ImageAtlas::default();
    let mut icons = Vec::new();
    for i in 0..20u8 {
        let icon = Pixels::new();
        icon.set(64, 64, [i, 120, 240, 255].repeat(64 * 64));
        icons.push(icon);
        for ic in &icons {
            assert!(atlas.place(ic, [64.0; 2]).is_some());
        }
        for t in 0..3u8 {
            let thumb = Pixels::new();
            thumb.set(512, 512, [i, t, 42, 255].repeat(512 * 512));
            assert!(atlas.place(&thumb, [512.0; 2]).is_some());
        }
        atlas.end_frame();
    }

    let bytes: usize = atlas.pages.iter().map(|p| p.data().len()).sum();
    assert!(atlas.pages.len() <= 3, "persistent icons must not pin 20 pages (pages={})", atlas.pages.len());
    assert!(bytes <= 12 * 1024 * 1024, "bytes={bytes}");
    assert_eq!(atlas.slots.len(), 23, "20 live icons + 3 last-frame thumbs");

    atlas.rest();
    let rest_bytes: usize = atlas.pages.iter().map(|p| p.data().len()).sum();
    assert_eq!(atlas.pages.len(), 1);
    assert_eq!(atlas.slots.len(), 20);
    assert_eq!(rest_bytes, 1024 * 128 * 4, "all 20 icons pack into 128 rows on page 0");
}

#[test]
fn rest_forgets_unshown_live_slots_and_animation_starts_on_shared_pages() {
    let mut atlas = ImageAtlas::default();
    let persistent = Pixels::new();
    persistent.set(32, 32, [1, 2, 3, 255].repeat(32 * 32));
    let unshown_still = Pixels::new();
    unshown_still.set(64, 64, [4, 5, 6, 255].repeat(64 * 64));

    // Build a 2-frame animated image so starts gets an entry for it.
    let anim = Pixels::new();
    let f0 = crate::mip_chain(16, 16, &[255, 0, 0, 255].repeat(16 * 16)).unwrap().mips;
    let f1 = crate::mip_chain(16, 16, &[0, 255, 0, 255].repeat(16 * 16)).unwrap().mips;
    let motion = crate::animated::Motion::eager(vec![f1], vec![0.1, 0.2], None);
    anim.store_mips(Arc::new(crate::Decoded { mips: f0, blocks: None, motion: Some(Box::new(motion)), intrinsic: None, gamut: crate::ColorGamut::Srgb, opaque: false }));

    // Frame 0: draw all three on page 0.
    let pin = atlas.place(&persistent, [32.0; 2]).unwrap();
    assert_eq!(atlas.place(&unshown_still, [64.0; 2]).unwrap().page, 0);
    assert_eq!(atlas.place_at(&anim, [16.0; 2], Some(1.0)).unwrap().0.page, 0);
    assert!(atlas.starts.contains_key(&anim.id));
    atlas.end_frame();

    // Frame 1: draw only persistent. Page 0 stays touched, so live unshown slots stay cached until rest().
    assert_eq!(atlas.place(&persistent, [32.0; 2]), Some(pin));
    atlas.end_frame();
    assert!(atlas.has_slot(&unshown_still, 0));
    assert!(atlas.has_slot(&anim, 0));

    // rest() forgets images not shown in the last frame, even on shared page 0, and cleans starts.
    atlas.rest();
    assert!(atlas.has_slot(&persistent, 0));
    assert!(!atlas.has_slot(&unshown_still, 0), "rest must drop unshown live slots on shared pages");
    assert!(!atlas.has_slot(&anim, 0), "rest must drop unshown animated slots on shared pages");
    assert!(!atlas.starts.contains_key(&anim.id), "rest must clean starts entries for evicted animations");

    // Returning after eviction uploads again cleanly on that frame.
    atlas.pages[0].dirty = None;
    let back = atlas.place(&unshown_still, [64.0; 2]).unwrap();
    assert_eq!(back.page, 0);
    assert!(atlas.pages[0].dirty.is_some(), "returning image marks dirty rows for upload");
    let [x, y, ..] = back.rect;
    let off = ((y * atlas.pages[0].width + x) * 4) as usize;
    assert_eq!(&atlas.pages[0].data()[off..off + 4], &[4, 5, 6, 255]);
}

#[test]
fn atlas_enforces_page_byte_and_slot_bounds_and_reuploads_evicted_images() {
    // 1. Burst past IMAGE_ATLAS_MAX_PAGES (12) and IMAGE_ATLAS_MAX_BYTES (48 MiB) in one frame,
    //    then keep only the persistent icons while the large images stay live in memory.
    let mut atlas = ImageAtlas::default();
    let count = IMAGE_ATLAS_MAX_PAGES + 4;
    let icons: Vec<Pixels> = (0..count)
        .map(|i| {
            let p = Pixels::new();
            p.set(64, 64, [i as u8, 50, 100, 255].repeat(64 * 64));
            p
        })
        .collect();
    let bigs: Vec<Pixels> = (0..count)
        .map(|i| {
            let p = Pixels::new();
            p.set(900, 900, [i as u8, 200, 10, 255].repeat(900 * 900));
            p
        })
        .collect();

    // Frame 0 draws every icon + big image: nothing currently shown may fail or be blanked.
    for i in 0..count {
        assert!(atlas.place(&icons[i], [64.0; 2]).is_some());
        assert!(atlas.place(&bigs[i], [900.0; 2]).is_some());
    }
    atlas.end_frame();
    assert!(atlas.pages.len() >= count, "burst frame genuinely exceeded IMAGE_ATLAS_MAX_PAGES");

    // Frame 1 draws only the 20 icons (bigs are still alive!). Bound enforcement evicts unshown bigs,
    // shrinks shelf rows, and flags overflow pages >= IMAGE_ATLAS_MAX_PAGES to relocate.
    for ic in &icons {
        assert!(atlas.place(ic, [64.0; 2]).is_some());
    }
    atlas.end_frame();
    let bytes_f1: usize = atlas.pages.iter().map(|p| p.data().len()).sum();
    assert!(bytes_f1 <= IMAGE_ATLAS_MAX_BYTES, "bytes {bytes_f1} > {IMAGE_ATLAS_MAX_BYTES}");

    // Frame 2 relocates overflow icons onto earlier pages and drops pages >= IMAGE_ATLAS_MAX_PAGES.
    for ic in &icons {
        assert!(atlas.place(ic, [64.0; 2]).is_some());
    }
    atlas.end_frame();
    let bytes_f2: usize = atlas.pages.iter().map(|p| p.data().len()).sum();
    assert!(atlas.pages.len() <= IMAGE_ATLAS_MAX_PAGES, "pages {} > {IMAGE_ATLAS_MAX_PAGES}", atlas.pages.len());
    assert!(bytes_f2 <= IMAGE_ATLAS_MAX_BYTES, "bytes {bytes_f2} > {IMAGE_ATLAS_MAX_BYTES}");

    // Drained overflow pages >= IMAGE_ATLAS_MAX_PAGES are emptied before enforce_bounds, so
    // in-bound pages stay resident within UNSHOWN_GRACE_FRAMES while overflow bigs are evicted.
    // An evicted overflow large image returning on frame 3 uploads again with exact pixels.
    let evicted = count - 1;
    assert!(!atlas.has_slot(&bigs[evicted], 0));
    let returned = atlas.place(&bigs[evicted], [900.0; 2]).unwrap();
    assert!(atlas.pages[returned.page].dirty.is_some());
    let [rx, ry, ..] = returned.rect;
    let roff = ((ry * atlas.pages[returned.page].width + rx) * 4) as usize;
    assert_eq!(&atlas.pages[returned.page].data()[roff..roff + 4], &[evicted as u8, 200, 10, 255]);

    // 2. Live-handle streaming across IMAGE_ATLAS_MAX_PAGES (12) pinned shared pages stays within pages & bytes bounds.
    let mut bounded = ImageAtlas::default();
    let pins: Vec<Pixels> = (0..IMAGE_ATLAS_MAX_PAGES)
        .map(|i| {
            let p = Pixels::new();
            p.set(64, 64, [i as u8, 10, 20, 255].repeat(64 * 64));
            p
        })
        .collect();
    let mut live_thumbs = Vec::new();
    for (i, pin) in pins.iter().enumerate() {
        assert!(bounded.place(pin, [64.0; 2]).is_some());
        for t in 0..12u8 {
            let th = Pixels::new();
            th.set(256, 256, [i as u8, t, 88, 255].repeat(256 * 256));
            assert!(bounded.place(&th, [256.0; 2]).is_some());
            live_thumbs.push(th);
        }
    }
    bounded.end_frame();
    // Advance one frame drawing only the pins so the thumbnails become cached (not shown).
    for p in &pins {
        assert!(bounded.place(p, [64.0; 2]).is_some());
    }
    bounded.end_frame();
    // Stream 40 more live thumbnails while keeping all pins active: must stay within bounds.
    for round in 0..10u8 {
        for p in &pins {
            assert!(bounded.place(p, [64.0; 2]).is_some());
        }
        for k in 0..4u8 {
            let th = Pixels::new();
            th.set(256, 256, [200 + round, k, 33, 255].repeat(256 * 256));
            assert!(bounded.place(&th, [256.0; 2]).is_some());
            live_thumbs.push(th);
        }
        bounded.end_frame();
        let b: usize = bounded.pages.iter().map(|p| p.data().len()).sum();
        assert!(bounded.pages.len() <= IMAGE_ATLAS_MAX_PAGES, "round {round}: pages={}", bounded.pages.len());
        assert!(b <= IMAGE_ATLAS_MAX_BYTES, "round {round}: bytes={b}");
    }

    // 3. Slot-count bound (IMAGE_ATLAS_MAX_SLOTS = 3072) with live 16x16 icons held in memory.
    let mut slot_atlas = ImageAtlas::default();
    let anchor = Pixels::new();
    anchor.set(16, 16, [255, 255, 0, 255].repeat(16 * 16));
    let mut kept = Vec::new();
    for frame in 0..40u32 {
        assert!(slot_atlas.place(&anchor, [16.0; 2]).is_some());
        for k in 0..128u32 {
            let ic = Pixels::new();
            ic.set(16, 16, [(frame & 0xff) as u8, (k & 0xff) as u8, 5, 255].repeat(16 * 16));
            assert!(slot_atlas.place(&ic, [16.0; 2]).is_some());
            kept.push(ic);
        }
        slot_atlas.end_frame();
        assert!(slot_atlas.slots.len() <= IMAGE_ATLAS_MAX_SLOTS, "frame {frame}: slots={}", slot_atlas.slots.len());
        assert!(slot_atlas.pages.len() <= IMAGE_ATLAS_MAX_PAGES);
        let b: usize = slot_atlas.pages.iter().map(|p| p.data().len()).sum();
        assert!(b <= IMAGE_ATLAS_MAX_BYTES);
    }
    // An evicted early icon comes back and uploads cleanly.
    assert!(!slot_atlas.has_slot(&kept[0], 0));
    let re = slot_atlas.place(&kept[0], [16.0; 2]).unwrap();
    assert!(slot_atlas.pages[re.page].dirty.is_some());
    let [x, y, ..] = re.rect;
    let off = ((y * slot_atlas.pages[re.page].width + x) * 4) as usize;
    assert_eq!(&slot_atlas.pages[re.page].data()[off..off + 4], &[0, 0, 5, 255]);
}

#[test]
fn image_cache_counts_and_eviction_do_not_retain_dropped_images() {
    let cache = crate::ImageCache::new(Arc::new(|| {}));
    let persistent = cache.rgba(32, 32, [10, 20, 30, 255].repeat(32 * 32));
    persistent.wait().unwrap();
    let transient = cache.rgba(64, 64, [200, 100, 50, 255].repeat(64 * 64));
    transient.wait().unwrap();
    let transient_id = transient.id();

    let mut atlas = ImageAtlas::default();
    let pin = atlas.place(persistent.pixels(), [32.0; 2]).unwrap();
    let tr = atlas.place(transient.pixels(), [64.0; 2]).unwrap();
    assert_eq!(tr.page, 0);
    atlas.end_frame();

    // Dropping the transient Image must immediately drop the cache's strong State.
    drop(transient);
    assert!(cache.entries.lock().unwrap().get(&transient_id).and_then(std::sync::Weak::upgrade).is_none());

    // Next frame draws only persistent: dead transient slot is evicted from shared page 0.
    assert_eq!(atlas.place(persistent.pixels(), [32.0; 2]), Some(pin));
    atlas.end_frame();
    assert_eq!(atlas.slots.len(), 1);

    // A live cached image evicted by rest() still deduplicates in ImageCache and re-uploads cleanly.
    let returning = cache.rgba(64, 64, [50, 150, 250, 255].repeat(64 * 64));
    returning.wait().unwrap();
    let dup = cache.rgba(64, 64, [50, 150, 250, 255].repeat(64 * 64));
    assert_eq!(returning.id(), dup.id());
    assert_eq!(returning.pixels().signature().0, dup.pixels().signature().0);
    atlas.place(persistent.pixels(), [32.0; 2]).unwrap();
    atlas.place(returning.pixels(), [64.0; 2]).unwrap();
    atlas.end_frame();
    atlas.place(persistent.pixels(), [32.0; 2]).unwrap();
    atlas.end_frame();
    atlas.rest();
    assert!(!atlas.has_slot(returning.pixels(), 0));
    atlas.pages[0].dirty = None;
    let again = atlas.place(returning.pixels(), [64.0; 2]).unwrap();
    assert!(atlas.pages[again.page].dirty.is_some());
}

#[test]
fn mid_frame_resize_keeps_first_draw_and_reclaims_old_rect_next_frame() {
    let mut atlas = ImageAtlas::default();
    let px = Pixels::new();
    px.set(512, 512, [11, 22, 33, 255].repeat(512 * 512));
    let first = atlas.place(&px, [512.0; 2]).unwrap();
    assert_eq!(first.page, 0);
    px.set(600, 600, [44, 55, 66, 255].repeat(600 * 600));
    let second = atlas.place(&px, [600.0; 2]).unwrap();
    assert_ne!(second.page, first.page);

    // End of frame 0: page 0 stays pinned by deferred_this_frame so frame 0's first draw reads intact pixels.
    atlas.end_frame();
    let [fx, fy, ..] = first.rect;
    let foff = ((fy * atlas.pages[0].width + fx) * 4) as usize;
    assert!(!atlas.pages[0].data().is_empty());
    assert_eq!(&atlas.pages[0].data()[foff..foff + 4], &[11, 22, 33, 255]);

    // End of frame 1 (drawing only the resized image): deferred rect expires and page 0 empties.
    assert_eq!(atlas.place(&px, [600.0; 2]), Some(second));
    atlas.end_frame();
    assert!(atlas.pages[0].data().is_empty(), "page 0 freed once deferred mid-frame resize rect expires");
}

#[test]
fn steady_overflow_scene_keeps_pages_resident_without_per_frame_copies_and_reclaims_after_shrink() {
    for &(w, h, label) in &[(900u32, 900u32, "900x900 shelf"), (1200u32, 1200u32, "1200x1200 standalone")] {
        let overflow = (IMAGE_ATLAS_MAX_PAGES / 2).clamp(1, 4);
        let count = IMAGE_ATLAS_MAX_PAGES + overflow;
        let imgs: Vec<Pixels> = (0..count)
            .map(|i| {
                let p = Pixels::new();
                p.set(w, h, [i as u8, 80, 160, 255].repeat((w * h) as usize));
                p
            })
            .collect();

        let mut atlas = ImageAtlas::default();
        let mut prev_placed: Vec<Placed> = imgs.iter().map(|p| atlas.place(p, [w as f32, h as f32]).unwrap()).collect();
        atlas.end_frame();
        assert_eq!(atlas.pages.len(), count, "{label}: initial frame allocates {count} pages");
        for page in &mut atlas.pages {
            page.dirty = None;
        }

        // Steady state: all 20 images remain shown across 5 consecutive frames.
        for frame in 1..=5usize {
            let copies_before = atlas.copies;
            let mut moved = 0usize;
            let mut rows_copied = 0usize;
            for (i, img) in imgs.iter().enumerate() {
                let placed = atlas.place_at_with_copy_hook(img, [w as f32, h as f32], None, |_| {
                    rows_copied += 1;
                }).unwrap().0;
                if placed != prev_placed[i] {
                    moved += 1;
                    prev_placed[i] = placed;
                }
            }
            let dirty_pages = atlas.pages.iter().filter(|p| p.dirty.is_some()).count();
            let bytes_copied = rows_copied * (w as usize) * 4;
            let copies_delta = atlas.copies - copies_before;
            assert_eq!(atlas.pages.len(), count, "{label} frame {frame}: page count stays stable");
            assert_eq!(moved, 0, "{label} frame {frame}: no steady-state overflow slot may move");
            assert_eq!(copies_delta, 0, "{label} frame {frame}: steady-state overflow must not re-copy slots on CPU");
            assert_eq!(bytes_copied, 0, "{label} frame {frame}: steady-state overflow must copy 0 bytes");
            assert_eq!(dirty_pages, 0, "{label} frame {frame}: steady-state overflow must leave every page.dirty == None");
            atlas.end_frame();
        }

        // Shrink visible set to IMAGE_ATLAS_MAX_PAGES (keep head pages + all overflow images).
        let keep_head = IMAGE_ATLAS_MAX_PAGES - overflow;
        let kept: Vec<usize> = (0..keep_head).chain(IMAGE_ATLAS_MAX_PAGES..count).collect();
        for &i in &kept {
            assert!(atlas.place(&imgs[i], [w as f32, h as f32]).is_some());
        }
        atlas.end_frame();
        // Next frame relocates the 4 overflow images into the freed pages < IMAGE_ATLAS_MAX_PAGES.
        for &i in &kept {
            assert!(atlas.place(&imgs[i], [w as f32, h as f32]).is_some());
        }
        atlas.end_frame();
        assert!(
            atlas.pages.len() <= IMAGE_ATLAS_MAX_PAGES,
            "{label}: after shrink, pages {} must drop to <= {IMAGE_ATLAS_MAX_PAGES}",
            atlas.pages.len(),
        );
        assert_eq!(
            atlas.pages.iter().filter(|p| !p.data().is_empty()).count(),
            kept.len(),
            "{label}: only the {} kept pages stay allocated",
            kept.len(),
        );
        for &i in &kept {
            let p = atlas.place(&imgs[i], [w as f32, h as f32]).unwrap();
            let [x, y, ..] = p.rect;
            let off = ((y * atlas.pages[p.page].width + x) * 4) as usize;
            assert_eq!(&atlas.pages[p.page].data()[off..off + 4], &[i as u8, 80, 160, 255]);
        }
    }
}

#[test]
fn gpu_backing_holds_zero_cpu_page_bytes_and_uploads_dirty_rects_and_full_rebuilds() {
    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    assert_eq!(atlas.backing(), Backing::Gpu);

    // 1. Place raw RGBA, mip-backed, animated, and standalone (> 1024) images on GPU backing.
    let raw = Pixels::new();
    raw.set(64, 64, [10, 20, 30, 255].repeat(64 * 64));
    let neighbor = Pixels::new();
    neighbor.set(64, 64, [40, 50, 60, 255].repeat(64 * 64));
    let cache = crate::ImageCache::new(Arc::new(|| {}));
    let mip_img = cache.rgba(64, 64, [200, 100, 50, 255].repeat(64 * 64));
    mip_img.wait().unwrap();
    let anim = Pixels::new();
    let f0 = crate::mip_chain(16, 16, &[255, 0, 0, 255].repeat(16 * 16)).unwrap().mips;
    let f1 = crate::mip_chain(16, 16, &[0, 255, 0, 255].repeat(16 * 16)).unwrap().mips;
    let motion = crate::animated::Motion::eager(vec![f1], vec![0.1, 0.2], None);
    anim.store_mips(Arc::new(crate::Decoded { mips: f0, blocks: None, motion: Some(Box::new(motion)), intrinsic: None, gamut: crate::ColorGamut::Srgb, opaque: false }));
    let tall = Pixels::new();
    tall.set(256, 200, [70, 80, 90, 255].repeat(256 * 200));
    let standalone = Pixels::new();
    standalone.set(1025, 32, [11, 22, 33, 255].repeat(1025 * 32));

    let p_raw = atlas.place(&raw, [64.0; 2]).unwrap();
    let p_neighbor = atlas.place(&neighbor, [64.0; 2]).unwrap();
    let p_mip = atlas.place(mip_img.pixels(), [32.0; 2]).unwrap();
    let (p_anim, _) = atlas.place_at(&anim, [16.0; 2], Some(0.0)).unwrap();
    let p_tall = atlas.place(&tall, [256.0, 200.0]).unwrap();
    let p_big = atlas.place(&standalone, [1025.0, 32.0]).unwrap();
    atlas.end_frame();

    assert_eq!(atlas.pages.len(), 2);
    assert!(atlas.pages[0].is_active() && atlas.pages[1].is_active());
    assert_eq!(atlas.pages[0].height, 384, "shelf page 0 grew in 128-row steps to hold 200-row band");
    assert_eq!(atlas.cpu_bytes(), 0, "GPU backing must allocate zero ImagePage::data bytes");
    assert!(atlas.pages.iter().all(|p| p.data().is_empty() && p.data_capacity() == 0));

    // Initial drain uploads all placed rects on both pages and clears dirty/pending state.
    let mut initial_rects = Vec::new();
    atlas.drain_page_uploads(0, true, |x, y, w, h, bytes| {
        initial_rects.push(([x, y, w, h], [bytes[0], bytes[1], bytes[2], bytes[3]]));
    });
    assert!(initial_rects.contains(&(p_raw.rect, [10, 20, 30, 255])));
    assert!(initial_rects.contains(&(p_neighbor.rect, [40, 50, 60, 255])));
    assert!(initial_rects.iter().any(|(r, _)| *r == p_mip.rect));
    assert!(initial_rects.contains(&(p_anim.rect, [255, 0, 0, 255])));
    assert!(initial_rects.contains(&(p_tall.rect, [70, 80, 90, 255])));
    assert_eq!(atlas.pages[0].dirty, None);

    let mut big_rects = Vec::new();
    atlas.drain_page_uploads(1, true, |x, y, w, h, bytes| {
        big_rects.push(([x, y, w, h], [bytes[0], bytes[1], bytes[2], bytes[3]]));
    });
    assert_eq!(big_rects, vec![(p_big.rect, [11, 22, 33, 255])]);

    // 2. Incremental update: update raw + advance animation to frame 1. Only those two rects upload.
    raw.set(64, 64, [99, 88, 77, 255].repeat(64 * 64));
    assert_eq!(atlas.place(&raw, [64.0; 2]), Some(p_raw));
    assert_eq!(atlas.place(&neighbor, [64.0; 2]), Some(p_neighbor));
    assert_eq!(atlas.place(mip_img.pixels(), [32.0; 2]), Some(p_mip));
    assert_eq!(atlas.place_at(&anim, [16.0; 2], Some(0.15)).unwrap().0, p_anim);
    atlas.end_frame();
    let mut incr = Vec::new();
    atlas.drain_page_uploads(0, false, |x, y, w, h, bytes| {
        incr.push(([x, y, w, h], [bytes[0], bytes[1], bytes[2], bytes[3]]));
    });
    assert_eq!(incr.len(), 2, "incremental frame uploads only the 2 changed rects: {incr:?}");
    assert!(incr.contains(&(p_raw.rect, [99, 88, 77, 255])));
    assert!(incr.contains(&(p_anim.rect, [0, 255, 0, 255])));

    // 3. rest() evicts unshown tall image and shrinks page 0 from 512 -> 128 without allocating data.
    atlas.rest();
    assert_eq!(atlas.pages.len(), 1, "unshown standalone page 1 truncated at rest");
    assert_eq!(atlas.pages[0].height, 128, "shelf page 0 shrank back to 128 rows");
    assert_eq!(atlas.cpu_bytes(), 0);
    assert!(atlas.pages[0].dirty.is_some());

    // 4. Full rebuild (shrink / invalidate / lost device) uploads every surviving live slot from Pixels.
    atlas.invalidate();
    let mut rebuilt = Vec::new();
    atlas.drain_page_uploads(0, false, |x, y, w, h, bytes| {
        rebuilt.push(([x, y, w, h], [bytes[0], bytes[1], bytes[2], bytes[3]]));
    });
    assert_eq!(rebuilt.len(), 4, "all 4 surviving live slots re-upload after invalidate");
    assert!(rebuilt.contains(&(p_raw.rect, [99, 88, 77, 255])));
    assert!(rebuilt.contains(&(p_neighbor.rect, [40, 50, 60, 255])));
    assert!(rebuilt.iter().any(|(r, _)| *r == p_mip.rect));
    assert!(rebuilt.contains(&(p_anim.rect, [0, 255, 0, 255])));

    // 5. read_page_rgba and Backing::Cpu materialization reconstruct exact pixels, and Backing::Gpu drops them again.
    let reconstructed = atlas.read_page_rgba(0);
    let raw_off = ((p_raw.rect[1] * atlas.pages[0].width + p_raw.rect[0]) * 4) as usize;
    assert_eq!(&reconstructed[raw_off..raw_off + 4], &[99, 88, 77, 255]);
    atlas.set_backing(Backing::Cpu);
    assert_eq!(atlas.cpu_bytes(), 1024 * 128 * 4);
    assert_eq!(&atlas.pages[0].data()[raw_off..raw_off + 4], &[99, 88, 77, 255]);
    atlas.set_backing(Backing::Gpu);
    assert_eq!(atlas.cpu_bytes(), 0);
    assert_eq!(atlas.pages[0].data_capacity(), 0);

    // 6. Bounds enforcement (IMAGE_ATLAS_MAX_PAGES) still works in Backing::Gpu when data is empty.
    let mut bounded = ImageAtlas::default();
    bounded.set_backing(Backing::Gpu);
    let bigs: Vec<Pixels> = (0..IMAGE_ATLAS_MAX_PAGES + 4)
        .map(|i| {
            let p = Pixels::new();
            p.set(900, 900, [i as u8, 10, 20, 255].repeat(900 * 900));
            p
        })
        .collect();
    for p in &bigs {
        assert!(bounded.place(p, [900.0; 2]).is_some());
    }
    bounded.end_frame();
    assert_eq!(bounded.cpu_bytes(), 0);
    assert!(bounded.pages.len() >= IMAGE_ATLAS_MAX_PAGES + 4);
    // Keep only 4 visible: enforce_bounds must evict unshown pages even though cpu_bytes() == 0.
    for _ in 0..2 {
        for p in &bigs[..4] {
            assert!(bounded.place(p, [900.0; 2]).is_some());
        }
        bounded.end_frame();
    }
    assert!(bounded.pages.len() <= IMAGE_ATLAS_MAX_PAGES);
    assert_eq!(bounded.cpu_bytes(), 0);
}

#[test]
fn held_confirms_unchanged_still_and_rejects_updates_eviction_relocate_and_animations() {
    let mut atlas = ImageAtlas::default();
    let a = Pixels::new();
    a.set(16, 16, [10, 20, 30, 255].repeat(16 * 16));
    let b = Pixels::new();
    b.set(16, 16, [40, 50, 60, 255].repeat(16 * 16));

    let (pa, next_a, held_a) = atlas.place_at_filtered_held(&a, [16.0; 2], Some(0.0), ImageFilter::Linear).unwrap();
    let (_, _, held_b) = atlas.place_at_filtered_held(&b, [16.0; 2], Some(0.0), ImageFilter::Linear).unwrap();
    assert_eq!(next_a, None);
    let held_a = held_a.expect("still image yields Held");
    let held_b = held_b.expect("still image yields Held");
    atlas.end_frame();

    // Holding marks slot & page touched so end_frame + rest retain it without re-placing.
    assert!(atlas.can_hold(&held_a));
    assert!(atlas.hold(&held_a));
    atlas.end_frame();
    atlas.rest();
    assert!(atlas.has_slot(&a, 0), "held slot survives rest()");
    assert!(!atlas.has_slot(&b, 0), "unheld slot is evicted by rest()");
    assert!(!atlas.hold(&held_b), "evicted slot fails hold()");

    // Mismatched texture side limit fails hold().
    let wrong_limit = Held { limit: held_a.limit.saturating_sub(1), ..held_a };
    assert!(!atlas.can_hold(&wrong_limit));

    // Slot flagged for relocation fails hold().
    atlas.slots.get_mut(&(a.id, 0)).unwrap().relocate = true;
    assert!(!atlas.can_hold(&held_a));
    atlas.slots.get_mut(&(a.id, 0)).unwrap().relocate = false;
    assert!(atlas.can_hold(&held_a));

    // hold_all is atomic: when b fails, a must not be marked touched.
    assert!(!atlas.hold_all(&[held_a, held_b]));
    assert!(!atlas.slots.get(&(a.id, 0)).unwrap().exposure.is_touched(), "failed hold_all must not touch earlier slots");
    let (_, _, held_b2) = atlas.place_at_filtered_held(&b, [16.0; 2], Some(0.0), ImageFilter::Linear).unwrap();
    let held_b2 = held_b2.unwrap();
    assert!(atlas.hold_all(&[held_a, held_b2]));
    assert!(atlas.slots.get(&(a.id, 0)).unwrap().exposure.is_touched());
    atlas.end_frame();

    // Same-size pixel update, resize, clear, drop and atlas.clear all invalidate Held.
    a.set(16, 16, [99, 88, 77, 255].repeat(16 * 16));
    assert!(!atlas.hold(&held_a), "same-size Pixels::set invalidates Held");
    let (pa2, _, held_a2) = atlas.place_at_filtered_held(&a, [16.0; 2], Some(0.0), ImageFilter::Linear).unwrap();
    assert_eq!(pa2, pa);
    let held_a2 = held_a2.unwrap();
    a.set(32, 16, [1, 2, 3, 255].repeat(32 * 16));
    assert!(!atlas.hold(&held_a2), "resized Pixels::set invalidates Held");
    let (_, _, held_a3) = atlas.place_at_filtered_held(&a, [32.0, 16.0], Some(0.0), ImageFilter::Linear).unwrap();
    let held_a3 = held_a3.unwrap();
    a.set(0, 0, Vec::new());
    assert!(!atlas.hold(&held_a3), "clearing Pixels invalidates Held");

    // Dropped Pixels handle fails hold().
    let transient = Pixels::new();
    transient.set(8, 8, [7, 8, 9, 255].repeat(64));
    let (_, _, held_t) = atlas.place_at_filtered_held(&transient, [8.0; 2], Some(0.0), ImageFilter::Linear).unwrap();
    let held_t = held_t.unwrap();
    drop(transient);
    assert!(!atlas.hold(&held_t), "dropped Pixels invalidates Held");

    // atlas.clear() invalidates Held.
    assert!(atlas.can_hold(&held_b2));
    atlas.clear();
    assert!(!atlas.hold(&held_b2), "clear() invalidates Held");

    // Animated image yields None for Held.
    let anim = Pixels::new();
    let f0 = crate::mip_chain(16, 16, &[255, 0, 0, 255].repeat(16 * 16)).unwrap().mips;
    let f1 = crate::mip_chain(16, 16, &[0, 255, 0, 255].repeat(16 * 16)).unwrap().mips;
    let motion = crate::animated::Motion::eager(vec![f1], vec![0.1, 0.2], None);
    anim.store_mips(Arc::new(crate::Decoded { mips: f0, blocks: None, motion: Some(Box::new(motion)), intrinsic: None, gamut: crate::ColorGamut::Srgb, opaque: false }));
    let (_, next_anim, held_anim) = atlas.place_at_filtered_held(&anim, [16.0; 2], Some(0.0), ImageFilter::Linear).unwrap();
    assert!(next_anim.is_some());
    assert_eq!(held_anim, None, "animated image must not return Held");
}

#[test]
fn rest_evicts_unshown_live_slots_shrinks_shelf_and_reclaims_sparse_table_capacity() {
    let make = |rgba: [u8; 4]| {
        let p = Pixels::new();
        p.set(32, 32, rgba.repeat(32 * 32));
        p
    };
    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    let pinned = make([10, 200, 30, 255]);
    let mut unshown = Vec::new();
    for i in 0..300u32 {
        unshown.push(make([(i & 0xff) as u8, 80, 140, 255]));
    }
    let pin_placed = atlas.place(&pinned, [32.0; 2]).unwrap();
    for px in &unshown {
        atlas.place(px, [32.0; 2]).unwrap();
    }
    atlas.end_frame();
    assert_eq!(atlas.cpu_bytes(), 0, "Backing::Gpu holds no CPU page buffers");
    let peak_cap = atlas.slots.capacity();
    assert!(peak_cap >= 301);
    assert!(atlas.pages[0].height > IMAGE_PAGE_START_ROWS);

    // Subsequent frame shows only `pinned`, while `unshown` handles stay alive in app cache.
    assert_eq!(atlas.place(&pinned, [32.0; 2]), Some(pin_placed));
    atlas.end_frame();
    // Active end_frame keeps live unshown slots on touched page 0.
    assert!(atlas.slots.len() > 1);

    // Rest/active soft trim evicts unshown live slots, shrinks page 0 rows, and shrinks slot table.
    atlas.rest();
    assert_eq!(atlas.slots.len(), 1);
    assert!(atlas.has_slot(&pinned, 0));
    assert_eq!(atlas.pages.len(), 1);
    assert_eq!(atlas.pages[0].height, IMAGE_PAGE_START_ROWS);
    assert!(atlas.slots.capacity() < peak_cap, "sparse slot table must shrink: {} vs {peak_cap}", atlas.slots.capacity());
    assert_eq!(atlas.cpu_bytes(), 0);
    drop(unshown);
}

#[test]
fn trim_unused_evicts_unshown_keeps_dropped_shown_deferred_and_row_height() {
    let make = |rgba: [u8; 4]| {
        let p = Pixels::new();
        p.set(32, 32, rgba.repeat(32 * 32));
        p
    };
    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    let transient_shown = make([10, 200, 30, 255]);
    let mut unshown = Vec::new();
    for i in 0..300u32 {
        unshown.push(make([(i & 0xff) as u8, 80, 140, 255]));
    }
    atlas.place(&transient_shown, [32.0; 2]).unwrap();
    for px in &unshown {
        atlas.place(px, [32.0; 2]).unwrap();
    }
    atlas.end_frame();
    let peak_cap = atlas.slots.capacity();
    let height_before = atlas.pages[0].height;
    assert!(height_before > IMAGE_PAGE_START_ROWS);

    // Next frame shows only `transient_shown` (plus a mid-frame resized image to populate deferred_prev_frame).
    let resizer = make([5, 5, 5, 255]);
    atlas.place(&transient_shown, [32.0; 2]).unwrap();
    atlas.place(&resizer, [32.0; 2]).unwrap();
    resizer.set(64, 64, [6, 6, 6, 255].repeat(64 * 64));
    atlas.place(&resizer, [64.0; 2]).unwrap();
    atlas.end_frame();
    assert!(!atlas.deferred_prev_frame.is_empty());

    // Drop transient owner before trim_unused: shown slot must stay intact until next ordinary paint.
    let transient_id = transient_shown.id;
    drop(transient_shown);
    atlas.pages[0].dirty = None;
    atlas.trim_unused();

    assert!(atlas.slots.contains_key(&(transient_id, 0)), "shown slot stays intact even after transient Pixels drop");
    assert!(atlas.has_slot(&resizer, 0));
    assert_eq!(atlas.slots.len(), 2, "unshown live slots evicted");
    assert!(!atlas.deferred_prev_frame.is_empty(), "deferred_prev_frame preserved across active trim");
    assert_eq!(atlas.pages[0].height, height_before, "active trim preserves shelf height while deferred rects hold page");
    assert_eq!(atlas.pages[0].dirty, None, "non-shrunk page triggers no full re-upload");
    assert!(atlas.slots.capacity() < peak_cap, "sparse slot table shrinks");
    drop(unshown);
}

#[test]
fn static_rgba_fast_path_skips_frame_lock_and_probes_once() {
    let mut atlas = ImageAtlas::default();
    let owned = Pixels::new();
    owned.set(24, 24, [12, 34, 56, 255].repeat(24 * 24));
    let shared = Pixels::from_shared(16, 16, std::sync::Arc::from([90, 80, 70, 255].repeat(16 * 16)));

    let first_owned = atlas.place(&owned, [24.0, 24.0]).expect("initial place");
    let first_shared = atlas.place(&shared, [16.0, 16.0]).expect("initial shared place");
    assert_eq!(atlas.frame_locks, 2);
    let copies_after_first = atlas.copies;

    // Repeated draws in the same frame and across end_frame take the unlocked single-probe path,
    // independent of drawn size (static RGBA has no mip chain).
    for (frame, drawn) in [[24.0, 24.0], [12.0, 12.0], [48.0, 48.0]].into_iter().enumerate() {
        if frame > 0 {
            atlas.end_frame();
        }
        let locks = atlas.frame_locks;
        let probes = atlas.slots.probes();
        let got = atlas.place(&owned, drawn).expect("fast-path hit");
        assert_eq!(got, first_owned);
        assert_eq!(atlas.frame_locks, locks, "fast path must not lock Pixels::frame");
        assert_eq!(atlas.slots.probes(), probes + 1, "fast path must probe slots once");
        assert_eq!(atlas.last_lock_hold, std::time::Duration::ZERO);
        assert_eq!(atlas.copies, copies_after_first, "fast path must not re-copy pixels");

        let probes_s = atlas.slots.probes();
        let (got_s, next_s, held_s) = atlas
            .place_at_filtered_held(&shared, [8.0, 8.0], None, ImageFilter::Linear)
            .expect("shared fast-path hit");
        assert_eq!(got_s, first_shared);
        assert_eq!(next_s, None);
        assert_eq!(atlas.frame_locks, locks, "shared fast path must not lock Pixels::frame");
        assert_eq!(atlas.slots.probes(), probes_s + 1, "shared fast path must probe slots once");
        assert!(atlas.can_hold(&held_s.expect("held token")));
    }

    // Fast path touched both slots this frame, so end_frame + rest retain them.
    atlas.end_frame();
    atlas.rest();
    assert!(atlas.has_slot(&owned, 0), "touched fast-path slot must survive rest()");
    assert!(atlas.has_slot(&shared, 0), "touched shared fast-path slot must survive rest()");
}

#[test]
fn static_rgba_fast_path_invalidates_on_eviction_mutation_resize_gamut_and_relocate() {
    for backing in [Backing::Cpu, Backing::Gpu] {
        let mut atlas = ImageAtlas::default();
        atlas.set_backing(backing);
        let px = Pixels::new();
        px.set(16, 16, [1, 2, 3, 255].repeat(16 * 16));

        let p0 = atlas.place(&px, [16.0, 16.0]).expect("initial");
        assert_eq!(p0.gamut, crate::ColorGamut::Srgb);
        assert_eq!(atlas.frame_locks, 1);

        // Drain initial uploads and confirm fast-path replay queues no new writes in Gpu mode.
        let mut drained = 0usize;
        atlas.drain_page_uploads(p0.page, false, |_, _, _, _, _| drained += 1);
        assert!(drained > 0);
        atlas.end_frame();
        let p0_hit = atlas.place(&px, [16.0, 16.0]).expect("hit");
        assert_eq!(p0_hit, p0);
        assert_eq!(atlas.frame_locks, 1);
        let mut replay_uploads = 0usize;
        atlas.drain_page_uploads(p0.page, false, |_, _, _, _, _| replay_uploads += 1);
        assert_eq!(replay_uploads, 0, "backing {backing:?}: fast-path hit must queue zero uploads");

        // 1. Same-size Pixels::set bumps generation -> locks once, re-uploads, then resumes fast path.
        let copies = atlas.copies;
        px.set(16, 16, [9, 8, 7, 255].repeat(16 * 16));
        let p1 = atlas.place(&px, [16.0, 16.0]).expect("after set");
        assert_eq!(atlas.frame_locks, 2);
        assert_eq!(atlas.copies, copies + 1);
        assert_eq!(atlas.place(&px, [16.0, 16.0]).unwrap(), p1);
        assert_eq!(atlas.frame_locks, 2);

        // 2. Partial update_rects bumps generation -> locks once and re-uploads dirty rect.
        let copies = atlas.copies;
        px.update_rects(16, 16, &[4, 5, 6, 255].repeat(16 * 16), &[[0, 0, 4, 4]]);
        let p2 = atlas.place(&px, [16.0, 16.0]).expect("after update_rects");
        assert_eq!(atlas.frame_locks, 3);
        assert_eq!(atlas.copies, copies + 1);
        assert_eq!(atlas.place(&px, [16.0, 16.0]).unwrap(), p2);
        assert_eq!(atlas.frame_locks, 3);

        // 3. Gamut change bumps generation -> updates stored gamut and fast path returns DisplayP3.
        px.set_gamut(16, 16, [7, 7, 7, 255].repeat(16 * 16), crate::ColorGamut::DisplayP3);
        let p3 = atlas.place(&px, [16.0, 16.0]).expect("after gamut change");
        assert_eq!(p3.gamut, crate::ColorGamut::DisplayP3);
        assert_eq!(atlas.frame_locks, 4);
        let p3_hit = atlas.place(&px, [16.0, 16.0]).expect("gamut fast-path hit");
        assert_eq!(p3_hit.gamut, crate::ColorGamut::DisplayP3);
        assert_eq!(atlas.frame_locks, 4);

        // 4. Resize bumps generation -> allocates new dimensions and never returns stale 16x16 rect.
        px.set(32, 20, [5, 5, 5, 255].repeat(32 * 20));
        let p4 = atlas.place(&px, [32.0, 20.0]).expect("after resize");
        assert_eq!([p4.rect[2], p4.rect[3]], [32, 20]);
        assert_eq!(p4.gamut, crate::ColorGamut::Srgb);
        assert_eq!(atlas.frame_locks, 5);
        assert_eq!(atlas.place(&px, [32.0, 20.0]).unwrap(), p4);
        assert_eq!(atlas.frame_locks, 5);

        // 5. Pending overflow relocation bypasses fast path so slot can move/clear flag.
        atlas.end_frame();
        atlas.slots.get_mut(&(px.id, 0)).unwrap().relocate = true;
        let _ = atlas.place(&px, [32.0, 20.0]).expect("after relocate");
        assert_eq!(atlas.frame_locks, 6);
        assert!(!atlas.slots.get(&(px.id, 0)).unwrap().relocate);

        // 6. Eviction via rest() after an unshown frame forces clean re-upload.
        atlas.end_frame();
        atlas.end_frame();
        atlas.rest();
        assert!(!atlas.has_slot(&px, 0));
        let copies = atlas.copies;
        let _ = atlas.place(&px, [32.0, 20.0]).expect("after eviction");
        assert_eq!(atlas.frame_locks, 7);
        assert_eq!(atlas.copies, copies + 1);

        // 7. Atlas clear() forces clean re-upload.
        atlas.clear();
        let copies = atlas.copies;
        let _ = atlas.place(&px, [32.0, 20.0]).expect("after clear");
        assert_eq!(atlas.frame_locks, 8);
        assert_eq!(atlas.copies, copies + 1);

        // 8. Transitioning Rgba -> Mips bumps generation and disables static_rgba fast path.
        let mips = crate::mip_chain(32, 32, &[11, 22, 33, 255].repeat(32 * 32)).unwrap().mips;
        px.store_mips(Arc::new(crate::Decoded { mips, blocks: None, motion: None, intrinsic: None, gamut: crate::ColorGamut::Srgb, opaque: false }));
        let p_mip = atlas.place(&px, [32.0, 32.0]).expect("after store_mips");
        assert!(p_mip.premultiplied, "Mips placement must report premultiplied=true");
        assert_eq!(atlas.frame_locks, 9);
        let p_mip_small = atlas.place(&px, [8.0, 8.0]).expect("downsampled mip");
        assert_eq!([p_mip_small.rect[2], p_mip_small.rect[3]], [8, 8], "Mips must still select downsampled mip level");
        assert_eq!(atlas.frame_locks, 10);

        // 9. Clearing Pixels to empty bumps generation -> returns None (never stale rect).
        px.set(0, 0, Vec::new());
        assert_eq!(atlas.place(&px, [32.0, 32.0]), None);
        assert_eq!(atlas.frame_locks, 11);
    }
}

#[test]
fn shelf_working_set_stays_resident_without_eviction_and_rest_reclaims_cold_pages() {
    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    let tiles: Vec<Pixels> = (0..128usize)
        .map(|i| {
            let p = Pixels::new();
            p.set(256, 256, [(i & 0xff) as u8, 64, 192, 255].repeat(256 * 256));
            p
        })
        .collect();

    // Forward scroll across 128 256x256 tiles (32 MiB across 8 pages): zero mid-scroll evictions.
    let mut placed = Vec::with_capacity(tiles.len());
    for chunk in tiles.chunks(16) {
        for px in chunk {
            placed.push(atlas.place(px, [256.0; 2]).expect("tile fits in shelf atlas"));
        }
        atlas.end_frame();
    }
    assert_eq!(atlas.active_pages(), 8);
    assert!(atlas.active_pages() <= IMAGE_ATLAS_MAX_PAGES);
    assert_eq!(atlas.total_bytes(), 32 * 1024 * 1024);
    assert!(atlas.total_bytes() <= IMAGE_ATLAS_MAX_BYTES);
    assert!(tiles.iter().all(|px| atlas.has_slot(px, 0)), "all 128 tiles stay resident during scroll");

    // Simulate GPU upload clearing dirty flags, then scroll back across the full working set:
    // every tile reuses its exact placement with zero evictions and zero page dirtying.
    for page in &mut atlas.pages {
        page.dirty = None;
    }
    for step in (0..8usize).rev() {
        let start = step * 16;
        for (offset, px) in tiles[start..start + 16].iter().enumerate() {
            let got = atlas.place(px, [256.0; 2]).expect("warm tile stays placed");
            assert_eq!(got, placed[start + offset], "tile {} must not relocate mid-scroll", start + offset);
        }
        atlas.end_frame();
        assert!(
            atlas.pages.iter().all(|p| p.dirty.is_none()),
            "reverse scroll step {step} must dirty 0 pages",
        );
    }

    // Idle rest after stopping on a 16-tile viewport evicts all 112 cold tiles and reclaims pages.
    atlas.rest();
    assert!(tiles[..16].iter().all(|px| atlas.has_slot(px, 0)), "visible tiles survive rest()");
    assert!(tiles[16..].iter().all(|px| !atlas.has_slot(px, 0)), "cold tiles evict immediately on rest()");
    assert!(atlas.active_pages() <= 2, "rest() must shrink active pages to <= 2, got {}", atlas.active_pages());
    assert!(atlas.total_bytes() <= 8 * 1024 * 1024, "rest() must reclaim cold page bytes, got {}", atlas.total_bytes());
}

#[test]
fn second_and_subsequent_shelf_pages_start_full_while_page_zero_starts_small() {
    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);

    // Page 0 starts compact at `IMAGE_PAGE_START_ROWS` (64 rows = 256 KiB) for small apps.
    let icon = Pixels::new();
    icon.set(64, 64, [12, 34, 56, 255].repeat(64 * 64));
    let first = atlas.place(&icon, [64.0; 2]).unwrap();
    assert_eq!(first.page, 0);
    assert_eq!(atlas.pages[0].height, IMAGE_PAGE_START_ROWS);

    // On a heavy image atlas where page 0 is full (`4 x 512x512` = 1024x1024), a small 64x64
    // spill onto page 1 allocates directly at `IMAGE_ATLAS_SIZE` rows (1024), not 64 rows.
    let mut heavy = ImageAtlas::default();
    heavy.set_backing(Backing::Gpu);
    let fillers: Vec<Pixels> = (0..4u8)
        .map(|i| {
            let p = Pixels::new();
            p.set(512, 512, [i, 80, 160, 255].repeat(512 * 512));
            p
        })
        .collect();
    for p in &fillers {
        assert_eq!(heavy.place(p, [512.0; 2]).unwrap().page, 0);
    }
    let spill = Pixels::new();
    spill.set(64, 64, [90, 120, 150, 255].repeat(64 * 64));
    let placed_spill = heavy.place(&spill, [64.0; 2]).unwrap();
    assert_eq!(placed_spill.page, 1);
    assert_eq!(
        heavy.pages[1].height,
        IMAGE_ATLAS_SIZE,
        "2nd+ shelf page must start directly at IMAGE_ATLAS_SIZE rows to avoid realloc spikes",
    );

    // Rest drops unshown trailing pages and shrinks page 0 down to its remaining live rows.
    heavy.end_frame();
    let _ = heavy.place(&fillers[0], [512.0; 2]).unwrap();
    heavy.end_frame();
    heavy.rest();
    assert_eq!(heavy.pages.len(), 1);
    assert_eq!(heavy.pages[0].height, 512);
}

#[test]
fn idle_rest_shrinks_reloadable_shelf_pages_to_tight_64_row_fit() {
    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    let kept = Pixels::new();
    kept.set(640, 140, [30, 140, 210, 255].repeat(640 * 140));
    let drop_me = Pixels::new();
    drop_me.set(640, 420, [200, 60, 40, 255].repeat(640 * 420));

    let p_kept = atlas.place(&kept, [640.0, 140.0]).unwrap();
    let _ = atlas.place(&drop_me, [640.0, 420.0]).unwrap();
    atlas.end_frame();
    // 140 + 420 = 560 used rows -> 128-row quantized active height 640.
    assert_eq!(atlas.pages[0].height, 640);

    // Frame 2 keeps only the 140-row image; idle rest shrinks to tight 64-row fit (192, not 256).
    assert_eq!(atlas.place(&kept, [640.0, 140.0]).unwrap(), p_kept);
    atlas.end_frame();
    atlas.rest();
    assert_eq!(atlas.pages[0].height, 192, "idle rest must shrink 140 live rows to tight 192");
    assert!(atlas.pages[0].full_upload);
    assert_eq!(atlas.pages[0].dirty, Some((0, 192)));

    let mut uploads = Vec::new();
    atlas.drain_page_uploads(0, true, |x, y, w, h, bytes| {
        uploads.push(([x, y, w, h], [bytes[0], bytes[1], bytes[2], bytes[3]]));
    });
    assert_eq!(uploads, vec![(p_kept.rect, [30, 140, 210, 255])]);
}
