use super::*;

fn make_px(w: u32, h: u32, rgba: [u8; 4]) -> Pixels {
    let p = Pixels::new();
    p.set(w, h, rgba.repeat((w * h) as usize));
    p
}

#[test]
fn trim_unused_shrinks_4x_oversized_shelf_page_and_respects_hysteresis() {
    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    let pinned = make_px(18, 18, [10, 200, 30, 255]);
    let transients: Vec<Pixels> = (0..12)
        .map(|i| make_px(256, 256, [(i * 19) as u8, 80, 140, 255]))
        .collect();
    atlas.place(&pinned, [18.0; 2]).unwrap();
    for px in &transients {
        atlas.place(px, [256.0; 2]).unwrap();
    }
    atlas.end_frame();
    assert_eq!(atlas.pages[0].height, IMAGE_ATLAS_SIZE, "page grew to 1024 rows (4 MiB)");

    // Active frame shows only the 18x18 pinned slot; trim_unused shrinks 1024 -> 64 (256 KiB).
    atlas.place(&pinned, [18.0; 2]).unwrap();
    atlas.end_frame();
    atlas.clear_page_uploads(0);
    atlas.trim_unused();
    assert_eq!(atlas.pages[0].height, IMAGE_PAGE_START_ROWS);
    assert_eq!(atlas.pages[0].dirty, Some((0, IMAGE_PAGE_START_ROWS)));
    assert!(atlas.pages[0].full_upload);
    assert!(atlas.has_slot(&pinned, 0));

    // 2x oversized (512 rows holding 160 used rows -> target_h 256) holds on the first sparse trim,
    // then shrinks 512 -> 256 on the second consecutive sparse trim.
    let mut hyst = ImageAtlas::default();
    hyst.set_backing(Backing::Gpu);
    let kept = make_px(IMAGE_ATLAS_SIZE, 160, [20, 40, 60, 255]);
    let drop_me = make_px(IMAGE_ATLAS_SIZE, 200, [80, 90, 100, 255]);
    hyst.place(&kept, [IMAGE_ATLAS_SIZE as f32, 160.0]).unwrap();
    hyst.place(&drop_me, [IMAGE_ATLAS_SIZE as f32, 200.0]).unwrap();
    hyst.end_frame();
    assert_eq!(hyst.pages[0].height, 512);
    hyst.place(&kept, [IMAGE_ATLAS_SIZE as f32, 160.0]).unwrap();
    hyst.end_frame();
    hyst.clear_page_uploads(0);
    hyst.trim_unused();
    assert_eq!(hyst.pages[0].height, 512, "2x oversized page holds on first sparse trim");
    assert_eq!(hyst.pages[0].dirty, None);
    hyst.trim_unused();
    assert_eq!(hyst.pages[0].height, 256, "2x oversized page shrinks on second consecutive sparse trim");
    assert_eq!(hyst.pages[0].dirty, Some((0, 256)));
    assert!(hyst.pages[0].full_upload);
}

#[test]
fn trim_unused_skips_gpu_shrink_when_surviving_shown_slot_owner_dropped() {
    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    let transient = make_px(18, 18, [10, 200, 30, 255]);
    let fillers: Vec<Pixels> = (0..12)
        .map(|i| make_px(256, 256, [(i * 19) as u8, 80, 140, 255]))
        .collect();
    atlas.place(&transient, [18.0; 2]).unwrap();
    for px in &fillers {
        atlas.place(px, [256.0; 2]).unwrap();
    }
    atlas.end_frame();
    assert_eq!(atlas.pages[0].height, IMAGE_ATLAS_SIZE);

    // Frame 2 shows only `transient` (zero deferred rects), then drops its `Pixels` owner.
    atlas.place(&transient, [18.0; 2]).unwrap();
    atlas.end_frame();
    assert!(atlas.deferred_prev_frame.is_empty() && atlas.deferred_this_frame.is_empty());
    let transient_id = transient.id;
    drop(transient);
    atlas.clear_page_uploads(0);

    // GPU-backed page cannot re-upload a dropped owner, so trim_unused must NOT shrink it.
    atlas.trim_unused();
    assert!(atlas.slots.contains_key(&(transient_id, 0)), "shown slot stays intact");
    assert_eq!(atlas.pages[0].height, IMAGE_ATLAS_SIZE, "must not drop GPU texture for dropped shown owner");
    assert_eq!(atlas.pages[0].dirty, None);
}

#[test]
fn trim_unused_flags_sparse_high_y_slots_defers_old_rect_and_shrinks_on_next_trim() {
    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    let fillers: Vec<Pixels> = (0..3)
        .map(|i| make_px(IMAGE_ATLAS_SIZE, 256, [i as u8 * 50, 100, 150, 255]))
        .collect();
    let keeper = make_px(32, 32, [220, 40, 80, 255]);
    for f in &fillers {
        atlas.place(f, [IMAGE_ATLAS_SIZE as f32, 256.0]).unwrap();
    }
    let high = atlas.place(&keeper, [32.0; 2]).unwrap();
    assert_eq!(high.page, 0);
    assert_eq!(high.rect[1], 768, "keeper starts in high band above 768");
    assert_eq!(atlas.pages[0].height, IMAGE_ATLAS_SIZE);
    atlas.end_frame();

    // Next frame keeps only `keeper`: fillers evict during trim_unused, leaving a sparse tall page.
    atlas.place(&keeper, [32.0; 2]).unwrap();
    atlas.end_frame();
    atlas.trim_unused();
    assert_eq!(atlas.pages[0].height, IMAGE_ATLAS_SIZE, "cannot shrink before high-y slot packs down");
    assert!(
        atlas.slots.get(&(keeper.id, 0)).unwrap().relocate,
        "sparse high-y live slot must be flagged for downward relocation",
    );

    // Next frame packs `keeper` into row 0, deferring release of the old high-y rect until end_frame
    // so an isolated paint_at_scale before the next live build cannot overwrite live UVs.
    let packed = atlas.place(&keeper, [32.0; 2]).unwrap();
    assert_eq!(packed.page, 0);
    assert_eq!(packed.rect[1], 0, "relocated slot must pack into lowest empty band");
    assert!(!atlas.slots.get(&(keeper.id, 0)).unwrap().relocate);
    assert_eq!(atlas.deferred_prev_frame.len(), 1, "old shown rect stays deferred until end_frame");
    assert_eq!(atlas.pages[0].shelves.used_rows(), 800, "deferred old rect stays reserved before end_frame");

    // end_frame drains deferred_prev_frame and frees the old high-y band.
    atlas.end_frame();
    assert_eq!(atlas.pages[0].shelves.used_rows(), 32);

    // Following active trim shrinks the now-compact page from 1024 -> 64 rows.
    atlas.trim_unused();
    assert_eq!(atlas.pages[0].height, IMAGE_PAGE_START_ROWS);
    assert!(atlas.has_slot(&keeper, 0));
}

#[test]
fn trim_unused_does_not_flag_unmovable_high_y_slot_for_relocation() {
    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    let low = make_px(400, 512, [40, 80, 120, 255]);
    let f1 = make_px(IMAGE_ATLAS_SIZE, 448, [10, 20, 30, 255]);
    let stuck = make_px(700, 8, [200, 50, 50, 255]);

    atlas.place(&low, [400.0, 512.0]).unwrap();
    atlas.place(&f1, [IMAGE_ATLAS_SIZE as f32, 448.0]).unwrap();
    let p_stuck = atlas.place(&stuck, [700.0, 8.0]).unwrap();
    assert_eq!(p_stuck.rect[1], 960);
    assert_eq!(atlas.pages[0].height, IMAGE_ATLAS_SIZE);
    atlas.end_frame();

    atlas.place(&low, [400.0, 512.0]).unwrap();
    atlas.place(&stuck, [700.0, 8.0]).unwrap();
    atlas.end_frame();

    // Live area = 400*512 + 700*8 = 210_400 < 25% of 968*1024 (991_232).
    // Band 0 covers all of y = 0..512 (height / 2) with only a 624-px free sliver, so `stuck`
    // (700x8) genuinely cannot fit anywhere below y = height / 2.
    atlas.trim_unused();
    assert!(
        !atlas.slots.get(&(stuck.id, 0)).unwrap().relocate,
        "unmovable high-y slot must not be flagged for relocation",
    );
}

#[test]
fn sparse_1024_page_crowded_band0_still_compacts_into_half_height_and_shrinks_to_128() {
    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    let low = make_px(400, 64, [40, 80, 120, 255]);
    let f1 = make_px(IMAGE_ATLAS_SIZE, 320, [10, 20, 30, 255]);
    let f2 = make_px(IMAGE_ATLAS_SIZE, 320, [20, 30, 40, 255]);
    let f3 = make_px(IMAGE_ATLAS_SIZE, 256, [30, 40, 50, 255]);
    let high = make_px(700, 8, [200, 50, 50, 255]);

    let p_low = atlas.place(&low, [400.0, 64.0]).unwrap();
    atlas.place(&f1, [IMAGE_ATLAS_SIZE as f32, 320.0]).unwrap();
    atlas.place(&f2, [IMAGE_ATLAS_SIZE as f32, 320.0]).unwrap();
    atlas.place(&f3, [IMAGE_ATLAS_SIZE as f32, 256.0]).unwrap();
    let p_high = atlas.place(&high, [700.0, 8.0]).unwrap();
    assert_eq!(p_high.rect, [0, 960, 700, 8]);
    assert_eq!(atlas.pages[0].height, IMAGE_ATLAS_SIZE);
    atlas.end_frame();

    atlas.place(&low, [400.0, 64.0]).unwrap();
    atlas.place(&high, [700.0, 8.0]).unwrap();
    atlas.end_frame();

    // Band 0 (0..64) only has 624 px free, but empty band 64..960 sits below height/2 (512),
    // so `high` (700x8) must still relocate downward instead of stranding a 4 MiB page.
    atlas.trim_unused();
    assert!(
        atlas.slots.get(&(high.id, 0)).unwrap().relocate,
        "high-y slot must compact into empty band below height/2 even when band 0 is crowded",
    );

    assert_eq!(atlas.place(&low, [400.0, 64.0]).unwrap(), p_low);
    let moved = atlas.place(&high, [700.0, 8.0]).unwrap();
    assert_eq!(moved.rect, [0, 64, 700, 8]);
    atlas.end_frame();
    assert_eq!(atlas.pages[0].shelves.used_rows(), 72);

    // Next trim immediately shrinks 1024 -> 128 (>= 4x oversized) and does not re-flag `high`.
    atlas.trim_unused();
    assert_eq!(atlas.pages[0].height, 128);
    assert!(!atlas.slots.get(&(high.id, 0)).unwrap().relocate);

    let mut uploads = Vec::new();
    atlas.drain_page_uploads(0, true, |x, y, w, h, bytes| {
        uploads.push(([x, y, w, h], [bytes[0], bytes[1], bytes[2], bytes[3]]));
    });
    assert!(uploads.contains(&(p_low.rect, [40, 80, 120, 255])));
    assert!(uploads.contains(&(moved.rect, [200, 50, 50, 255])));
}

#[test]
fn can_copy_rows_on_grow_clears_after_first_renderer_drains_growth() {
    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    let a = make_px(64, 64, [10, 20, 30, 255]);
    let b = make_px(256, 256, [40, 50, 60, 255]);

    atlas.place(&a, [64.0; 2]).unwrap();
    atlas.end_frame();
    assert!(!atlas.can_copy_rows_on_grow(0), "brand-new page has full_upload=true");
    atlas.drain_page_uploads(0, true, |_, _, _, _, _| {});
    assert!(!atlas.can_copy_rows_on_grow(0), "no growth pending after initial drain");

    // Shelf growth sets resized=true while full_upload stays false: first renderer can GPU-copy.
    atlas.place(&a, [64.0; 2]).unwrap();
    atlas.place(&b, [256.0; 2]).unwrap();
    atlas.end_frame();
    assert_eq!(atlas.pages[0].height, 512);
    assert!(atlas.can_copy_rows_on_grow(0), "first renderer may GPU-copy 0..old_h on growth");

    // Once the first renderer drains the growth writes, resized clears so a second renderer
    // sharing the atlas falls back to force_full=true instead of copying stale rows.
    atlas.drain_page_uploads(0, false, |_, _, _, _, _| {});
    assert!(!atlas.can_copy_rows_on_grow(0), "second renderer must not GPU-copy after drain");
}

#[test]
fn shelf_shrink_state_machine_transitions_and_growth_reset() {
    use crate::shelf::{ShelfShrinkEffect, ShelfShrinkEvent, ShelfShrinkState};
    use rune_core::machine::Effects;

    let mut st = ShelfShrinkState::default();
    assert_eq!(st, ShelfShrinkState::Active);

    // >= 4x oversized shrinks immediately and stays Active.
    assert_eq!(
        st.step(ShelfShrinkEvent::Trim { used_rows: 32, height: 256, target_h: 64 }),
        Effects::one(ShelfShrinkEffect::ShrinkToFit),
    );
    assert_eq!(st, ShelfShrinkState::Active);

    // >= 2x oversized (256 -> 128) needs 2 consecutive sparse trims.
    assert_eq!(
        st.step(ShelfShrinkEvent::Trim { used_rows: 96, height: 256, target_h: 128 }),
        Effects::none(),
    );
    assert_eq!(st, ShelfShrinkState::SparseOnce);

    // Dense allocation resets SparseOnce -> Active so the next sparse trim arms SparseOnce again.
    assert_eq!(st.step(ShelfShrinkEvent::Dense), Effects::none());
    assert_eq!(st, ShelfShrinkState::Active);
    assert_eq!(
        st.step(ShelfShrinkEvent::Trim { used_rows: 96, height: 256, target_h: 128 }),
        Effects::none(),
    );
    assert_eq!(st, ShelfShrinkState::SparseOnce);
    assert_eq!(
        st.step(ShelfShrinkEvent::Trim { used_rows: 96, height: 256, target_h: 128 }),
        Effects::one(ShelfShrinkEffect::ShrinkToFit),
    );
    assert_eq!(st, ShelfShrinkState::Active);

    // Explicit Reset and non-oversized trims reset SparseOnce -> Active; floor height never shrinks.
    let _ = st.step(ShelfShrinkEvent::Trim { used_rows: 64, height: 128, target_h: 64 });
    assert_eq!(st, ShelfShrinkState::SparseOnce);
    assert_eq!(st.step(ShelfShrinkEvent::Reset), Effects::none());
    assert_eq!(st, ShelfShrinkState::Active);
    let _ = st.step(ShelfShrinkEvent::Trim { used_rows: 64, height: 128, target_h: 64 });
    assert_eq!(st, ShelfShrinkState::SparseOnce);
    assert_eq!(
        st.step(ShelfShrinkEvent::Trim { used_rows: 96, height: 128, target_h: 128 }),
        Effects::none(),
    );
    assert_eq!(st, ShelfShrinkState::Active);
    assert_eq!(
        st.step(ShelfShrinkEvent::Trim { used_rows: 16, height: IMAGE_PAGE_START_ROWS, target_h: IMAGE_PAGE_START_ROWS }),
        Effects::none(),
    );
}

#[test]
fn sparse_256_page_high_band_221_to_253_relocates_and_shrinks_256_128_64_preserving_pixels() {
    use crate::shelf::ShelfShrinkState;

    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    let low = make_px(400, 64, [10, 20, 30, 255]);
    let spacer = make_px(IMAGE_ATLAS_SIZE, 157, [90, 90, 90, 255]);
    let high = make_px(640, 32, [220, 40, 80, 255]);

    let p_low = atlas.place(&low, [400.0, 64.0]).unwrap();
    atlas.place(&spacer, [IMAGE_ATLAS_SIZE as f32, 157.0]).unwrap();
    let p_high = atlas.place(&high, [640.0, 32.0]).unwrap();
    atlas.end_frame();
    assert_eq!(p_low.rect, [0, 0, 400, 64]);
    assert_eq!(p_high.rect, [0, 221, 640, 32]);
    assert_eq!(atlas.pages[0].height, 256);
    assert_eq!(atlas.pages[0].shelves.used_rows(), 253);

    // Frame 1 keeps only `low` + `high` (< 25% live area); Trim #1 evicts `spacer` and flags `high`.
    atlas.place(&low, [400.0, 64.0]).unwrap();
    atlas.place(&high, [640.0, 32.0]).unwrap();
    atlas.end_frame();
    atlas.drain_page_uploads(0, true, |_, _, _, _, _| {});
    atlas.trim_unused();
    assert_eq!(atlas.pages[0].height, 256);
    assert!(!atlas.slots.get(&(low.id, 0)).unwrap().relocate);
    assert!(
        atlas.slots.get(&(high.id, 0)).unwrap().relocate,
        "256-row page with < 25% live area must flag high band y=221..253 for relocation",
    );

    // Frame 2 packs `high` down to y = 64..96 while deferring the old band until end_frame.
    assert_eq!(atlas.place(&low, [400.0, 64.0]).unwrap(), p_low);
    let p_high_moved = atlas.place(&high, [640.0, 32.0]).unwrap();
    assert_eq!(p_high_moved.rect, [0, 64, 640, 32]);
    assert_eq!(atlas.deferred_prev_frame.len(), 1);
    atlas.end_frame();
    assert_eq!(atlas.pages[0].shelves.used_rows(), 96);

    // First sparse trim at 256 rows arms SparseOnce without shrinking yet.
    atlas.trim_unused();
    assert_eq!(atlas.pages[0].height, 256);
    assert_eq!(atlas.pages[0].shrink_state, ShelfShrinkState::SparseOnce);

    // A transient burst above height/2 resets SparseOnce -> Active so oscillating loads do not thrash.
    let burst = make_px(IMAGE_ATLAS_SIZE, 80, [1, 2, 3, 255]);
    atlas.place(&low, [400.0, 64.0]).unwrap();
    atlas.place(&high, [640.0, 32.0]).unwrap();
    atlas.place(&burst, [IMAGE_ATLAS_SIZE as f32, 80.0]).unwrap();
    assert_eq!(atlas.pages[0].shrink_state, ShelfShrinkState::Active);
    atlas.end_frame();

    // Update `low` without draining uploads so an in-flight full-slot PendingWrite crosses the 256 -> 128 shrink.
    low.set(400, 64, [11, 22, 33, 255].repeat(400 * 64));
    assert_eq!(atlas.place(&low, [400.0, 64.0]).unwrap(), p_low);
    assert_eq!(atlas.place(&high, [640.0, 32.0]).unwrap(), p_high_moved);
    atlas.end_frame();

    // Two consecutive sparse trims shrink 256 -> 128 and keep in-flight uploads and UVs intact.
    atlas.trim_unused();
    assert_eq!(atlas.pages[0].height, 256);
    assert_eq!(atlas.pages[0].shrink_state, ShelfShrinkState::SparseOnce);
    atlas.trim_unused();
    assert_eq!(atlas.pages[0].height, 128);
    assert_eq!(atlas.pages[0].shrink_state, ShelfShrinkState::Active);
    assert!(atlas.pages[0].full_upload);

    let mut uploads_128 = Vec::new();
    atlas.drain_page_uploads(0, true, |x, y, w, h, bytes| {
        uploads_128.push(([x, y, w, h], [bytes[0], bytes[1], bytes[2], bytes[3]]));
    });
    assert!(uploads_128.contains(&(p_low.rect, [11, 22, 33, 255])));
    assert!(uploads_128.contains(&(p_high_moved.rect, [220, 40, 80, 255])));

    // Dropping `high` from the visible set lets two consecutive sparse trims shrink 128 -> 64.
    assert_eq!(atlas.place(&low, [400.0, 64.0]).unwrap(), p_low);
    atlas.end_frame();
    atlas.trim_unused();
    assert_eq!(atlas.pages[0].height, 128);
    assert_eq!(atlas.pages[0].shrink_state, ShelfShrinkState::SparseOnce);
    atlas.trim_unused();
    assert_eq!(atlas.pages[0].height, IMAGE_PAGE_START_ROWS);
    assert_eq!(atlas.pages[0].shrink_state, ShelfShrinkState::Active);

    let mut uploads_64 = Vec::new();
    atlas.drain_page_uploads(0, true, |x, y, w, h, bytes| {
        uploads_64.push(([x, y, w, h], [bytes[0], bytes[1], bytes[2], bytes[3]]));
    });
    assert_eq!(uploads_64, vec![(p_low.rect, [11, 22, 33, 255])]);
    let rgba = atlas.read_page_rgba(0);
    assert_eq!(rgba.len(), IMAGE_ATLAS_SIZE as usize * IMAGE_PAGE_START_ROWS as usize * 4);
    assert_eq!(&rgba[..4], &[11, 22, 33, 255]);
}

#[test]
fn page0_unshown_grace_keeps_slots_below_600_frames_and_evicts_at_600_with_clean_reuse() {
    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    let pinned = make_px(32, 32, [10, 20, 30, 255]);
    let offscreen = make_px(64, 64, [200, 50, 100, 255]);
    let flicker = make_px(32, 32, [40, 80, 120, 255]);

    atlas.place(&pinned, [32.0; 2]).unwrap();
    atlas.place(&offscreen, [64.0; 2]).unwrap();
    atlas.place(&flicker, [32.0; 2]).unwrap();
    atlas.end_frame();
    assert_eq!(atlas.pages[0].shelves.used_rows(), 96);

    // 599 unshown frames keep cached page-0 `offscreen` resident; redrawing `flicker` resets its grace.
    for unshown in 1..UNSHOWN_GRACE_FRAMES {
        atlas.place(&pinned, [32.0; 2]).unwrap();
        if unshown == UNSHOWN_GRACE_FRAMES / 2 {
            atlas.place(&flicker, [32.0; 2]).unwrap();
        }
        atlas.end_frame();
    }
    assert!(atlas.has_slot(&pinned, 0));
    assert!(atlas.has_slot(&offscreen, 0), "page-0 slot must survive < 600 unshown frames");
    assert!(atlas.has_slot(&flicker, 0));

    // Frame 600 evicts `offscreen` even while its `Pixels` handle stays alive and page 0 stays touched.
    atlas.place(&pinned, [32.0; 2]).unwrap();
    atlas.end_frame();
    assert!(!atlas.has_slot(&offscreen, 0), "page-0 slot must evict at 600 unshown frames");
    assert!(atlas.has_slot(&pinned, 0));
    assert!(atlas.has_slot(&flicker, 0), "redrawn slot receives a fresh 600-frame grace window");
    assert_eq!(atlas.pages[0].shelves.used_rows(), 32);

    // Reusing the evicted `Pixels` re-places and stages exact pixels cleanly on demand.
    atlas.clear_page_uploads(0);
    let re = atlas.place(&offscreen, [64.0; 2]).unwrap();
    assert_eq!(re.page, 0);
    assert!(atlas.has_slot(&offscreen, 0));
    assert!(atlas.pages[0].dirty.is_some());
    let mut reuploaded = Vec::new();
    atlas.drain_page_uploads(0, false, |x, y, w, h, bytes| {
        reuploaded.push(([x, y, w, h], [bytes[0], bytes[1], bytes[2], bytes[3]]));
    });
    assert_eq!(reuploaded, vec![(re.rect, [200, 50, 100, 255])]);

    // An untouched shelf page 0 also honors the 600-frame grace and empties completely at frame 600.
    let mut idle = ImageAtlas::default();
    idle.set_backing(Backing::Gpu);
    let solo = make_px(32, 32, [7, 8, 9, 255]);
    idle.place(&solo, [32.0; 2]).unwrap();
    idle.end_frame();
    for _ in 1..UNSHOWN_GRACE_FRAMES {
        idle.end_frame();
    }
    assert!(idle.has_slot(&solo, 0));
    idle.end_frame();
    assert!(!idle.has_slot(&solo, 0));
    assert!(idle.pages.is_empty());
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn image_caches_gauge_stays_exact_across_relocation_and_shelf_shrink() {
    let assert_gauge_exact = |atlas: &ImageAtlas, phase: &str| {
        if procwatch::gauges_enabled() {
            assert_eq!(
                atlas.gauge_bytes(),
                atlas.heap_bytes(),
                "rune.image.caches lease mismatch at {phase}",
            );
            assert!(crate::IMAGE_CACHES_GAUGE.get() >= atlas.gauge_bytes() as i64);
        }
    };

    for backing in [Backing::Cpu, Backing::Gpu] {
        let mut atlas = ImageAtlas::default();
        atlas.set_backing(backing);
        let low = make_px(400, 64, [10, 20, 30, 255]);
        let spacer = make_px(IMAGE_ATLAS_SIZE, 157, [90, 90, 90, 255]);
        let high = make_px(640, 32, [220, 40, 80, 255]);

        atlas.place(&low, [400.0, 64.0]).unwrap();
        atlas.place(&spacer, [IMAGE_ATLAS_SIZE as f32, 157.0]).unwrap();
        atlas.place(&high, [640.0, 32.0]).unwrap();
        atlas.end_frame();
        assert_eq!(atlas.pages[0].height, 256);
        assert_gauge_exact(&atlas, "initial 256-row page");

        atlas.place(&low, [400.0, 64.0]).unwrap();
        atlas.place(&high, [640.0, 32.0]).unwrap();
        atlas.end_frame();
        atlas.trim_unused();
        assert!(atlas.slots.get(&(high.id, 0)).unwrap().relocate);
        assert_gauge_exact(&atlas, "after trim_unused flags relocation");

        atlas.place(&low, [400.0, 64.0]).unwrap();
        atlas.place(&high, [640.0, 32.0]).unwrap();
        atlas.end_frame();
        assert_eq!(atlas.pages[0].shelves.used_rows(), 96);
        assert_gauge_exact(&atlas, "after downward relocation");

        let before_256_to_128 = atlas.gauge_bytes();
        atlas.trim_unused();
        assert_eq!(atlas.pages[0].height, 256);
        assert_gauge_exact(&atlas, "after 1st sparse trim at 256");

        atlas.trim_unused();
        assert_eq!(atlas.pages[0].height, 128);
        assert_gauge_exact(&atlas, "after 256 -> 128 shrink");
        if backing == Backing::Cpu && procwatch::gauges_enabled() {
            assert!(
                before_256_to_128.saturating_sub(atlas.gauge_bytes()) >= IMAGE_ATLAS_SIZE as usize * 128 * 4,
                "Cpu backing shrink 256 -> 128 must release >= 512 KiB from rune.image.caches",
            );
        }

        atlas.place(&low, [400.0, 64.0]).unwrap();
        atlas.end_frame();
        let before_128_to_64 = atlas.gauge_bytes();
        atlas.trim_unused();
        assert_eq!(atlas.pages[0].height, 128);
        assert_gauge_exact(&atlas, "after 1st sparse trim at 128");

        atlas.trim_unused();
        assert_eq!(atlas.pages[0].height, IMAGE_PAGE_START_ROWS);
        assert_gauge_exact(&atlas, "after 128 -> 64 shrink");
        if backing == Backing::Cpu && procwatch::gauges_enabled() {
            assert!(
                before_128_to_64.saturating_sub(atlas.gauge_bytes()) >= IMAGE_ATLAS_SIZE as usize * 64 * 4,
                "Cpu backing shrink 128 -> 64 must release >= 256 KiB from rune.image.caches",
            );
        }

        atlas.drain_page_uploads(0, true, |_, _, _, _, _| {});
        assert_gauge_exact(&atlas, "after drain_page_uploads");

        atlas.clear();
        assert_eq!(atlas.gauge_bytes(), 0);
    }
}

#[test]
fn trim_unused_defers_gpu_2x_shrink_while_incremental_update_rects_patch_is_pending() {
    use crate::shelf::ShelfShrinkState;

    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    let low = make_px(IMAGE_ATLAS_SIZE, 100, [10, 20, 30, 255]);
    let burst = make_px(IMAGE_ATLAS_SIZE, 100, [80, 80, 80, 255]);

    atlas.place(&low, [IMAGE_ATLAS_SIZE as f32, 100.0]).unwrap();
    atlas.place(&burst, [IMAGE_ATLAS_SIZE as f32, 100.0]).unwrap();
    atlas.end_frame();
    assert_eq!(atlas.pages[0].height, 256);
    atlas.drain_page_uploads(0, true, |_, _, _, _, _| {});

    // Evict `burst` and arm SparseOnce at 256 rows (used_rows = 100 <= 128).
    atlas.place(&low, [IMAGE_ATLAS_SIZE as f32, 100.0]).unwrap();
    atlas.end_frame();
    atlas.trim_unused();
    assert_eq!(atlas.pages[0].height, 256);
    assert_eq!(atlas.pages[0].shrink_state, ShelfShrinkState::SparseOnce);

    // Queue an incremental update_rects patch on `low` without draining uploads.
    let patched_rgba = [99, 88, 77, 255].repeat(IMAGE_ATLAS_SIZE as usize * 100);
    low.update_rects(IMAGE_ATLAS_SIZE, 100, &patched_rgba, &[[0, 0, 8, 8]]);
    atlas.place(&low, [IMAGE_ATLAS_SIZE as f32, 100.0]).unwrap();
    atlas.end_frame();
    assert!(atlas.pages[0].has_pending_patch());

    // Trim must defer the 2x GPU shrink while an incremental patch depends on the existing texture.
    atlas.trim_unused();
    assert_eq!(atlas.pages[0].height, 256, "GPU shrink must defer while incremental patch is queued");
    assert_eq!(atlas.pages[0].shrink_state, ShelfShrinkState::SparseOnce);
    assert!(!atlas.pages[0].full_upload);

    // Draining uploads delivers the queued patch intact, and the following trim shrinks 256 -> 128.
    let mut patches = Vec::new();
    atlas.drain_page_uploads(0, false, |x, y, w, h, bytes| {
        patches.push(([x, y, w, h], [bytes[0], bytes[1], bytes[2], bytes[3]]));
    });
    assert_eq!(patches, vec![([0, 0, 8, 8], [99, 88, 77, 255])]);
    assert!(!atlas.pages[0].has_pending_patch());

    atlas.trim_unused();
    assert_eq!(atlas.pages[0].height, 128, "deferred 2x GPU shrink completes once patches drain");
    assert_eq!(atlas.pages[0].shrink_state, ShelfShrinkState::Active);
}

#[test]
fn page0_held_slot_refreshed_via_hold_all_survives_past_600_frames() {
    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    let kept = make_px(32, 32, [15, 25, 35, 255]);
    let idle = make_px(32, 32, [90, 80, 70, 255]);

    let (_, _, held_kept) = atlas
        .place_at_filtered_held(&kept, [32.0; 2], None, ImageFilter::Linear)
        .unwrap();
    let held_kept = held_kept.expect("still image yields Held token");
    atlas.place(&idle, [32.0; 2]).unwrap();
    atlas.end_frame();

    // Refresh `kept` solely through `hold_all` (PaintKeep replay) across >= 600 frames.
    for _ in 0..=UNSHOWN_GRACE_FRAMES {
        assert!(atlas.hold_all(&[held_kept]), "held page-0 slot must stay valid on PaintKeep replay");
        atlas.end_frame();
    }
    assert!(atlas.has_slot(&kept, 0), "hold_all must refresh last_frame and survive >= 600 frames");
    assert!(atlas.can_hold(&held_kept));
    assert!(!atlas.has_slot(&idle, 0), "unheld sibling on page 0 must evict at 600 unshown frames");
}

#[test]
fn rest_compacts_crossfade_later_shelf_and_shrinks_page_preserving_pixels() {
    for backing in [Backing::Gpu, Backing::Cpu] {
        let mut atlas = ImageAtlas::default();
        atlas.set_backing(backing);
        let img_a = make_px(640, 360, [220, 40, 50, 255]);
        let img_b = make_px(640, 360, [30, 210, 60, 255]);
        let img_c = make_px(640, 360, [40, 90, 230, 255]);

        // Frame 1: initial 640x360 image lands on shelf 0 (height 512).
        let p_a = atlas.place(&img_a, [640.0, 360.0]).unwrap();
        assert_eq!(p_a.rect, [0, 0, 640, 360]);
        atlas.end_frame();
        assert_eq!(atlas.pages[0].height, 512);

        // Frame 2 (crossfade A -> B): B lands on shelf 1, doubling page height 512 -> 1024.
        assert_eq!(atlas.place(&img_a, [640.0, 360.0]).unwrap(), p_a);
        let p_b = atlas.place(&img_b, [640.0, 360.0]).unwrap();
        assert_eq!(p_b.rect, [0, 360, 640, 360]);
        atlas.end_frame();
        assert_eq!(atlas.pages[0].height, IMAGE_ATLAS_SIZE);
        assert_eq!(atlas.pages[0].shelves.used_rows(), 720);

        // Frame 3 (crossfade done): only B is drawn, sitting on shelf 1 above A's shelf 0.
        // Update B without draining uploads so an in-flight pending write also crosses compaction.
        img_b.set(640, 360, [35, 215, 65, 255].repeat(640 * 360));
        assert_eq!(atlas.place(&img_b, [640.0, 360.0]).unwrap(), p_b);
        atlas.end_frame();

        let gen_before = atlas.layout_gen();
        let moved = atlas.rest_with_moves();
        assert_eq!(
            moved,
            vec![RelocatedSlot { old_page: 0, new_page: 0, old: [0, 360, 640, 360], new: [0, 0, 640, 360] }],
            "{backing:?}: rest must slide shelf 1 to y = 0",
        );
        assert_eq!(atlas.layout_gen(), gen_before + 1);
        assert!(!atlas.has_slot(&img_a, 0));
        assert!(atlas.has_slot(&img_b, 0));
        assert_eq!(atlas.pages[0].height, 512, "{backing:?}: page must shrink back 1024 -> 512");
        assert_eq!(atlas.pages[0].shelves.used_rows(), 360);
        assert!(atlas.pages[0].full_upload);
        assert_eq!(atlas.pages[0].dirty, Some((0, 512)));
        if backing == Backing::Cpu {
            assert_eq!(atlas.pages[0].data().len(), IMAGE_ATLAS_SIZE as usize * 512 * 4);
            assert_eq!(&atlas.pages[0].data()[..4], &[35, 215, 65, 255]);
        }

        let rgba = atlas.read_page_rgba(0);
        assert_eq!(rgba.len(), IMAGE_ATLAS_SIZE as usize * 512 * 4);
        assert_eq!(&rgba[..4], &[35, 215, 65, 255]);
        let mut uploads = Vec::new();
        atlas.drain_page_uploads(0, true, |x, y, w, h, bytes| {
            uploads.push(([x, y, w, h], [bytes[0], bytes[1], bytes[2], bytes[3]]));
        });
        assert!(!uploads.is_empty());
        assert!(uploads.iter().all(|&(r, px)| r[1] + r[3] <= 512 && px == [35, 215, 65, 255]));

        // Subsequent crossfade B -> C grows 512 -> 1024 and compacts cleanly back to 512 at rest.
        let p_b_now = atlas.place(&img_b, [640.0, 360.0]).unwrap();
        assert_eq!(p_b_now.rect, [0, 0, 640, 360]);
        let p_c = atlas.place(&img_c, [640.0, 360.0]).unwrap();
        assert_eq!(p_c.rect, [0, 360, 640, 360]);
        atlas.end_frame();
        assert_eq!(atlas.pages[0].height, IMAGE_ATLAS_SIZE);

        assert_eq!(atlas.place(&img_c, [640.0, 360.0]).unwrap(), p_c);
        atlas.end_frame();
        atlas.rest();
        assert_eq!(atlas.pages[0].height, 512);
        assert_eq!(atlas.place(&img_c, [640.0, 360.0]).unwrap().rect, [0, 0, 640, 360]);
        assert_eq!(&atlas.read_page_rgba(0)[..4], &[40, 90, 230, 255]);
    }
}

#[test]
fn rest_repacks_fragmented_shelves_and_skips_when_height_cannot_shrink() {
    // 1. Pinned upper band stays unmoved when vertical band compaction already reaches target_h.
    let mut band_atlas = ImageAtlas::default();
    let icon = make_px(32, 32, [10, 20, 30, 255]);
    let old_bg = make_px(640, 360, [200, 10, 10, 255]);
    let new_bg = make_px(640, 360, [10, 200, 10, 255]);
    let p_icon = band_atlas.place(&icon, [32.0, 32.0]).unwrap();
    band_atlas.place(&old_bg, [640.0, 360.0]).unwrap();
    let p_new = band_atlas.place(&new_bg, [640.0, 360.0]).unwrap();
    assert_eq!(p_new.rect, [0, 392, 640, 360]);
    band_atlas.end_frame();
    assert_eq!(band_atlas.pages[0].height, IMAGE_ATLAS_SIZE);

    band_atlas.place(&icon, [32.0, 32.0]).unwrap();
    band_atlas.place(&new_bg, [640.0, 360.0]).unwrap();
    band_atlas.end_frame();
    let moved = band_atlas.rest_with_moves();
    assert_eq!(moved, vec![RelocatedSlot { old_page: 0, new_page: 0, old: [0, 392, 640, 360], new: [0, 32, 640, 360] }]);
    assert_eq!(band_atlas.pages[0].height, 512);
    assert_eq!(band_atlas.place(&icon, [32.0, 32.0]).unwrap(), p_icon);

    // 2. Fragmented bands with a small sibling on band 0 coalesce via height-sorted repacking.
    let mut frag = ImageAtlas::default();
    let a = make_px(640, 360, [200, 40, 40, 255]);
    let thumb = make_px(200, 200, [40, 40, 200, 255]);
    let b = make_px(640, 360, [40, 200, 40, 255]);
    frag.place(&a, [640.0, 360.0]).unwrap();
    let p_thumb = frag.place(&thumb, [200.0, 200.0]).unwrap();
    assert_eq!(p_thumb.rect, [640, 0, 200, 200]);
    let p_b = frag.place(&b, [640.0, 360.0]).unwrap();
    assert_eq!(p_b.rect, [0, 360, 640, 360]);
    frag.end_frame();
    assert_eq!(frag.pages[0].height, IMAGE_ATLAS_SIZE);

    frag.place(&thumb, [200.0, 200.0]).unwrap();
    frag.place(&b, [640.0, 360.0]).unwrap();
    frag.end_frame();
    let moved = frag.rest_with_moves();
    assert!(!moved.is_empty());
    assert_eq!(frag.pages[0].height, 512);
    assert_eq!(frag.pages[0].shelves.used_rows(), 360);
    let rgba = frag.read_page_rgba(0);
    let b_now = frag.place(&b, [640.0, 360.0]).unwrap().rect;
    let t_now = frag.place(&thumb, [200.0, 200.0]).unwrap().rect;
    let stride = IMAGE_ATLAS_SIZE as usize * 4;
    let b_off = b_now[1] as usize * stride + b_now[0] as usize * 4;
    let t_off = t_now[1] as usize * stride + t_now[0] as usize * 4;
    assert_eq!(&rgba[b_off..b_off + 4], &[40, 200, 40, 255]);
    assert_eq!(&rgba[t_off..t_off + 4], &[40, 40, 200, 255]);

    // 3. A start-height (64-row) page never relocates slots when height cannot shrink further.
    let mut min_page = ImageAtlas::default();
    let s1 = make_px(640, 24, [1, 2, 3, 255]);
    let s2 = make_px(640, 24, [4, 5, 6, 255]);
    min_page.place(&s1, [640.0, 24.0]).unwrap();
    let p_s2 = min_page.place(&s2, [640.0, 24.0]).unwrap();
    assert_eq!(p_s2.rect, [0, 24, 640, 24]);
    min_page.end_frame();
    min_page.place(&s2, [640.0, 24.0]).unwrap();
    min_page.end_frame();
    assert!(min_page.rest_with_moves().is_empty());
    assert_eq!(min_page.layout_gen(), 0);
    assert_eq!(min_page.pages[0].height, IMAGE_PAGE_START_ROWS);
    assert_eq!(min_page.place(&s2, [640.0, 24.0]).unwrap(), p_s2);
}

#[test]
fn trim_unused_relocates_crossfade_later_shelf_without_thrashing_during_active_fade() {
    use crate::shelf::ShelfShrinkState;

    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    let img_a = make_px(640, 360, [220, 40, 50, 255]);
    let img_b = make_px(640, 360, [30, 210, 60, 255]);

    atlas.place(&img_a, [640.0, 360.0]).unwrap();
    let p_b = atlas.place(&img_b, [640.0, 360.0]).unwrap();
    assert_eq!(p_b.rect, [0, 360, 640, 360]);
    atlas.end_frame();
    assert_eq!(atlas.pages[0].height, IMAGE_ATLAS_SIZE);

    // Active crossfade shows both A and B: trim_unused must NOT relocate or shrink.
    atlas.trim_unused();
    assert_eq!(atlas.pages[0].height, IMAGE_ATLAS_SIZE);
    assert!(!atlas.slots.get(&(img_b.id, 0)).unwrap().relocate);

    // Crossfade finishes (only B shown): trim_unused evicts A and flags B to pack down.
    atlas.place(&img_b, [640.0, 360.0]).unwrap();
    atlas.end_frame();
    atlas.trim_unused();
    assert!(!atlas.has_slot(&img_a, 0));
    assert!(atlas.slots.get(&(img_b.id, 0)).unwrap().relocate);
    assert_eq!(atlas.pages[0].height, IMAGE_ATLAS_SIZE);

    // Next frame moves B to row 0 (deferring old rect until end_frame); two sparse trims shrink 1024 -> 512.
    let moved = atlas.place(&img_b, [640.0, 360.0]).unwrap();
    assert_eq!(moved.rect, [0, 0, 640, 360]);
    atlas.end_frame();
    assert_eq!(atlas.pages[0].shelves.used_rows(), 360);

    atlas.trim_unused();
    assert_eq!(atlas.pages[0].height, IMAGE_ATLAS_SIZE);
    assert_eq!(atlas.pages[0].shrink_state, ShelfShrinkState::SparseOnce);
    atlas.trim_unused();
    assert_eq!(atlas.pages[0].height, 512);
    assert_eq!(atlas.pages[0].shrink_state, ShelfShrinkState::Active);
}

#[test]
fn multipage_unshown_grace_keeps_live_slots_across_pages_and_releases_on_rest_and_bounds() {
    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    let icon0 = make_px(64, 64, [10, 20, 30, 255]);
    let attach1 = make_px(IMAGE_ATLAS_SIZE + 16, 64, [200, 40, 80, 255]);
    let attach2 = make_px(IMAGE_ATLAS_SIZE + 16, 64, [40, 200, 80, 255]);

    let p0 = atlas.place(&icon0, [64.0; 2]).unwrap();
    let p1 = atlas.place(&attach1, [(IMAGE_ATLAS_SIZE + 16) as f32, 64.0]).unwrap();
    let p2 = atlas.place(&attach2, [(IMAGE_ATLAS_SIZE + 16) as f32, 64.0]).unwrap();
    assert_eq!((p0.page, p1.page, p2.page), (0, 1, 2));
    atlas.end_frame();
    let mut dirty = Vec::new();
    atlas.take_dirty_pages(&mut dirty);
    for idx in dirty {
        atlas.drain_page_uploads(idx, false, |_, _, _, _, _| {});
    }

    // Switching away from tabs holding page-1 and page-2 attachments keeps live slots warm across
    // pages `0..IMAGE_ATLAS_MAX_PAGES` for `UNSHOWN_GRACE_FRAMES - 1` unshown frames.
    for unshown in 1..UNSHOWN_GRACE_FRAMES {
        assert_eq!(atlas.place(&icon0, [64.0; 2]), Some(p0));
        if unshown == UNSHOWN_GRACE_FRAMES / 2 {
            assert_eq!(
                atlas.place(&attach1, [(IMAGE_ATLAS_SIZE + 16) as f32, 64.0]),
                Some(p1),
                "returning to page-1 attachment within grace must reuse slot with zero re-upload",
            );
            assert_eq!(atlas.dirty_images(), DirtyImages::None);
        }
        atlas.end_frame();
    }
    assert!(atlas.has_slot(&attach1, 0), "refreshed page-1 slot survives grace window");
    assert!(atlas.has_slot(&attach2, 0), "page-2 live slot survives < 600 unshown frames");
    assert_eq!(atlas.pages.len(), 3);

    // Frame 600 evicts untouched `attach2` cleanly without forcing `DirtyImages::Whole`.
    assert_eq!(atlas.place(&icon0, [64.0; 2]), Some(p0));
    atlas.end_frame();
    assert!(!atlas.has_slot(&attach2, 0), "page-2 slot evicts at 600 unshown frames");
    assert!(atlas.has_slot(&attach1, 0), "redrawn page-1 slot keeps its fresh grace window");
    assert_eq!(atlas.dirty_images(), DirtyImages::None);

    // `rest()` releases unshown live slots across all pages immediately.
    atlas.rest();
    assert!(!atlas.has_slot(&attach1, 0), "rest() must evict unshown page-1 live slot immediately");
    assert_eq!(atlas.pages.len(), 1);
    assert!(atlas.has_slot(&icon0, 0));

    // Bounds enforcement still strictly caps active pages and bytes despite multi-page grace.
    let mut bounded = ImageAtlas::default();
    bounded.set_backing(Backing::Gpu);
    let imgs: Vec<Pixels> = (0..IMAGE_ATLAS_MAX_PAGES + 2)
        .map(|i| make_px(900, 900, [i as u8, 90, 180, 255]))
        .collect();
    for px in &imgs {
        assert!(bounded.place(px, [900.0; 2]).is_some());
    }
    bounded.end_frame();
    for px in &imgs[..2] {
        assert!(bounded.place(px, [900.0; 2]).is_some());
    }
    bounded.end_frame();
    assert!(bounded.active_pages() <= IMAGE_ATLAS_MAX_PAGES);
    assert!(bounded.total_bytes() <= IMAGE_ATLAS_MAX_BYTES);
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn budgeted_unmanaged_multipage_grace_keeps_page1_live_and_releases_on_rest() {
    struct ResetGuard {
        _scope: crate::gpu_upload::test_scope::ScopeGuard,
    }
    impl Drop for ResetGuard {
        fn drop(&mut self) {
            crate::reset_residency_for_test();
        }
    }

    let _guard = ResetGuard { _scope: crate::gpu_upload::test_scope::enter() };
    crate::reset_residency_for_test();
    crate::ImageCache::set_gpu_budget(Some(crate::GpuBudget {
        resident: 64 * 1024 * 1024,
        volatile: 0,
    }));

    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    assert!(atlas.gpu_budget_active());

    let p0_px = make_px(64, 64, [15, 25, 35, 255]);
    let p1_px = make_px(IMAGE_ATLAS_SIZE + 16, 64, [215, 45, 95, 255]);
    let p0 = atlas.place(&p0_px, [64.0; 2]).unwrap();
    let p1 = atlas.place(&p1_px, [(IMAGE_ATLAS_SIZE + 16) as f32, 64.0]).unwrap();
    assert_eq!((p0.page, p1.page), (0, 1));
    atlas.end_frame();

    for _ in 0..8 {
        assert_eq!(atlas.place(&p0_px, [64.0; 2]), Some(p0));
        atlas.end_frame();
    }
    assert!(
        atlas.has_slot(&p1_px, 0),
        "budgeted unmanaged page-1 live slot must stay resident during grace window",
    );

    atlas.rest();
    assert!(
        !atlas.has_slot(&p1_px, 0),
        "budgeted rest() must immediately evict unshown unmanaged page-1 slot",
    );
    assert_eq!(atlas.pages.len(), 1);
}

#[test]
fn slot_exposure_evicts_offscreen_reloadable_at_rest_and_keeps_non_reloadable() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let mut atlas = ImageAtlas::default();
    let on_screen = Pixels::from_rgba_gpu_only(64, 64, [10, 20, 30, 255].repeat(64 * 64));
    let off_reload = Pixels::from_rgba_gpu_only(64, 64, [40, 50, 60, 255].repeat(64 * 64));
    let off_plain = make_px(64, 64, [70, 80, 90, 255]);
    let reloads = Arc::new(AtomicUsize::new(0));
    let r_cb = Arc::clone(&reloads);
    off_reload.on_reload(move |_| { r_cb.fetch_add(1, Ordering::SeqCst); });

    atlas.place(&on_screen, [64.0; 2]).unwrap();
    atlas.place_offscreen(&off_reload, [64.0; 2]).unwrap();
    atlas.place_offscreen(&off_plain, [64.0; 2]).unwrap();
    atlas.end_frame();
    // Active frames keep both off-screen overscan and on-screen slots warm.
    assert!(atlas.has_slot(&on_screen, 0) && atlas.has_slot(&off_reload, 0) && atlas.has_slot(&off_plain, 0));

    // At rest: off-screen reloadable RgbaGpuOnly evicts cleanly (no eager reload storm),
    // while on-screen and non-reloadable user Pixels stay resident.
    atlas.rest();
    assert!(atlas.has_slot(&on_screen, 0), "on-screen slot must remain resident");
    assert!(!atlas.has_slot(&off_reload, 0), "off-screen reloadable RgbaGpuOnly must evict at rest");
    assert!(atlas.has_slot(&off_plain, 0), "non-reloadable user Pixels must never evict at rest");
    assert_eq!(reloads.load(Ordering::SeqCst), 0, "off-screen rest eviction must not trigger eager reload");
}

#[test]
fn cross_page_rest_compaction_moves_page2_onto_page0_and_truncates_trailing_pages() {
    for backing in [Backing::Cpu, Backing::Gpu] {
        let mut atlas = ImageAtlas::default();
        atlas.set_backing(backing);
        // Page 0: A (row 0..512, dropped) + B (row 512..1024, kept -> slides intra-page 512->0).
        // Page 1: 4 dropped tiles. Page 2: C (kept -> moves cross-page 2->0 beside B).
        let p0_drop_top = make_px(1024, 512, [1, 2, 3, 255]);
        let p0_keep_b = make_px(512, 512, [11, 22, 33, 255]);
        let p0_drop_r = make_px(512, 512, [4, 5, 6, 255]);
        let p1_drop: Vec<Pixels> = (0..4).map(|i| make_px(512, 512, [i as u8, 3, 4, 255])).collect();
        let p2_keep_c = make_px(512, 512, [200, 100, 50, 255]);

        assert_eq!(atlas.place(&p0_drop_top, [1024.0, 512.0]).unwrap().page, 0);
        let b_orig = atlas.place(&p0_keep_b, [512.0; 2]).unwrap();
        assert_eq!((b_orig.page, b_orig.rect), (0, [0, 512, 512, 512]));
        assert_eq!(atlas.place(&p0_drop_r, [512.0; 2]).unwrap().page, 0);
        for p in &p1_drop { assert_eq!(atlas.place(p, [512.0; 2]).unwrap().page, 1); }
        let c_orig = atlas.place(&p2_keep_c, [512.0; 2]).unwrap();
        assert_eq!(c_orig.page, 2);
        atlas.end_frame();
        assert_eq!(atlas.pages.len(), 3);
        // Drain initial GPU uploads before dropping unused tiles so compaction must enqueue fresh non-disjoint writes.
        for idx in 0..3 { atlas.drain_page_uploads(idx, false, |_, _, _, _, _| {}); }

        atlas.place(&p0_keep_b, [512.0; 2]).unwrap();
        atlas.place(&p2_keep_c, [512.0; 2]).unwrap();
        atlas.end_frame();

        let moved = atlas.rest_with_moves();
        assert_eq!(atlas.pages.len(), 1, "{backing:?}: pages 1 & 2 must empty and truncate");
        let mv_b = moved.iter().find(|m| m.old_page == 0 && m.new_page == 0).expect("B slides intra-page");
        let mv_c = moved.iter().find(|m| m.old_page == 2 && m.new_page == 0).expect("C moves page 2 -> 0");
        assert_eq!((mv_b.old, mv_c.old), (b_orig.rect, c_orig.rect));
        if backing == Backing::Gpu {
            assert!(!atlas.page_writes_all_disjoint(0), "compacted GPU writes must set disjoint = false");
            for target in [mv_b.new, mv_c.new] {
                assert!(
                    atlas.pages[0].pending.iter().any(|p| p.slot_x == target[0] && p.slot_y == target[1] && !p.disjoint),
                    "relocated rect {target:?} must be queued with disjoint = false",
                );
            }
        }
        let b_now = atlas.place(&p0_keep_b, [512.0; 2]).unwrap();
        let c_now = atlas.place(&p2_keep_c, [512.0; 2]).unwrap();
        assert_eq!((b_now.page, b_now.rect, c_now.page, c_now.rect), (0, mv_b.new, 0, mv_c.new));
        let rgba = atlas.read_page_rgba(0);
        let stride = IMAGE_ATLAS_SIZE as usize * 4;
        assert_eq!(&rgba[b_now.rect[1] as usize * stride + b_now.rect[0] as usize * 4..][..4], &[11, 22, 33, 255]);
        assert_eq!(&rgba[c_now.rect[1] as usize * stride + c_now.rect[0] as usize * 4..][..4], &[200, 100, 50, 255]);
    }
    // Released RgbaGpuOnly slot with NO on_reload callback must stay pinned (never relocated or dropped).
    let mut gpu_pin = ImageAtlas::default();
    gpu_pin.set_backing(Backing::Gpu);
    let p0_drop = make_px(1024, 1024, [1, 1, 1, 255]);
    let no_cb = Pixels::from_rgba_gpu_only(256, 256, [9, 8, 7, 255].repeat(256 * 256));
    assert_eq!(gpu_pin.place(&p0_drop, [1024.0; 2]).unwrap().page, 0);
    let orig = gpu_pin.place(&no_cb, [256.0; 2]).unwrap();
    assert_eq!(orig.page, 1);
    gpu_pin.end_frame();
    for idx in 0..2 { gpu_pin.drain_page_uploads(idx, false, |_, _, _, _, _| {}); }
    assert!(no_cb.with_rgba(|_, _, _| ()).is_none());
    gpu_pin.place(&no_cb, [256.0; 2]).unwrap();
    gpu_pin.end_frame();
    assert!(gpu_pin.rest_with_moves().is_empty(), "non-reloadable released GPU-only slot must not relocate");
    assert_eq!(gpu_pin.place(&no_cb, [256.0; 2]).unwrap(), orig);
}
