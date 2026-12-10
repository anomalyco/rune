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

    // < 4x oversized (512 rows holding 160 used rows -> target_h 256) stays put with no dirty flag.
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
    assert_eq!(hyst.pages[0].height, 512, "2x oversized page must not shrink under 4x hysteresis");
    assert_eq!(hyst.pages[0].dirty, None);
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
    let low = make_px(1000, 256, [40, 80, 120, 255]);
    let f1 = make_px(IMAGE_ATLAS_SIZE, 256, [10, 20, 30, 255]);
    let f2 = make_px(IMAGE_ATLAS_SIZE, 256, [20, 30, 40, 255]);
    let f3 = make_px(IMAGE_ATLAS_SIZE, 192, [30, 40, 50, 255]);
    let stuck = make_px(64, 64, [200, 50, 50, 255]);

    atlas.place(&low, [1000.0, 256.0]).unwrap();
    atlas.place(&f1, [IMAGE_ATLAS_SIZE as f32, 256.0]).unwrap();
    atlas.place(&f2, [IMAGE_ATLAS_SIZE as f32, 256.0]).unwrap();
    atlas.place(&f3, [IMAGE_ATLAS_SIZE as f32, 192.0]).unwrap();
    let p_stuck = atlas.place(&stuck, [64.0; 2]).unwrap();
    assert_eq!(p_stuck.rect[1], 960);
    assert_eq!(atlas.pages[0].height, IMAGE_ATLAS_SIZE);
    atlas.end_frame();

    atlas.place(&low, [1000.0, 256.0]).unwrap();
    atlas.place(&stuck, [64.0; 2]).unwrap();
    atlas.end_frame();

    // Live area = 1000*256 + 64*64 = 260_096 < 25% of 1024*1024 (262_144), and Band 0 has a 24-px
    // free sliver below y=256, but `stuck` (64x64) cannot fit in 24 px so it must NOT be flagged.
    atlas.trim_unused();
    assert!(
        !atlas.slots.get(&(stuck.id, 0)).unwrap().relocate,
        "unmovable high-y slot must not be flagged for relocation",
    );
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
