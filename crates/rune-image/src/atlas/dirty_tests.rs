//! Unit tests for page-scoped [`DirtyImages`] reporting on active new/grown pages vs whole-frame
//! invalidation on page eviction, drop, reset, or full atlas invalidation.

use super::{DirtyAtlasRect, DirtyImages};
use crate::atlas::{Backing, IMAGE_ATLAS_SIZE, ImageAtlas};
use crate::pixels::Pixels;

fn make_px(w: u32, h: u32, rgba: [u8; 4]) -> Pixels {
    let p = Pixels::new();
    p.set(w, h, rgba.repeat((w * h) as usize));
    p
}

fn drain_dirty(atlas: &mut ImageAtlas) {
    let mut dirty = Vec::new();
    atlas.take_dirty_pages(&mut dirty);
    for p in dirty {
        atlas.drain_page_uploads(p, false, |_, _, _, _, _| {});
    }
}

#[test]
fn new_and_grown_active_pages_emit_page_scoped_dirty_rects() {
    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);

    // 1. Brand-new active page (`full_upload == true`) emits a page-scoped DirtyAtlasRect on page 0.
    let first = make_px(64, 64, [255, 0, 0, 255]);
    let p0 = atlas.place(&first, [64.0, 64.0]).expect("place first");
    assert_eq!(p0.page, 0);
    let w0 = atlas.pages[0].width;
    let h0 = atlas.pages[0].height;
    assert_eq!(
        atlas.dirty_images(),
        DirtyImages::Rects(vec![DirtyAtlasRect {
            page: 0,
            rect: [0, 0, w0, h0],
            slot: [0, 0, w0, h0],
        }]),
        "brand-new active page must emit a page-scoped DirtyAtlasRect, not DirtyImages::Whole",
    );
    drain_dirty(&mut atlas);
    assert_eq!(atlas.dirty_images(), DirtyImages::None);

    // 2. Growing active page 0 (`resized == true`) conservatively emits a page-scoped
    //    DirtyAtlasRect covering `[0, 0, w0, h0_grown]` (not `DirtyImages::Whole`) so quads on
    //    other pages remain untouched while fallback full-page GPU reconstruction stays sound.
    let tall = make_px(IMAGE_ATLAS_SIZE, 256, [0, 255, 0, 255]);
    let p0_grow = atlas.place(&tall, [IMAGE_ATLAS_SIZE as f32, 256.0]).expect("grow page 0");
    assert_eq!(p0_grow.page, 0);
    assert!(atlas.pages[0].height > h0, "page 0 should have grown");
    assert!(atlas.pages[0].resized);
    let h0_grown = atlas.pages[0].height;
    assert_eq!(
        atlas.dirty_images(),
        DirtyImages::Rects(vec![DirtyAtlasRect {
            page: 0,
            rect: [0, 0, w0, h0_grown],
            slot: [0, 0, w0, h0_grown],
        }]),
        "grown active page must emit a page-scoped DirtyAtlasRect, not DirtyImages::Whole",
    );
    drain_dirty(&mut atlas);
    assert_eq!(atlas.dirty_images(), DirtyImages::None);

    // 3. Creating a second active page (page 1) only dirties page 1 and leaves page 0 untouched.
    let big = make_px(IMAGE_ATLAS_SIZE + 16, 128, [0, 0, 255, 255]);
    let p1 = atlas.place(&big, [(IMAGE_ATLAS_SIZE + 16) as f32, 128.0]).expect("place on page 1");
    assert_eq!(p1.page, 1);
    let (w1, h1) = (atlas.pages[1].width, atlas.pages[1].height);
    assert_eq!(
        atlas.dirty_images(),
        DirtyImages::Rects(vec![DirtyAtlasRect {
            page: 1,
            rect: [0, 0, w1, h1],
            slot: [0, 0, w1, h1],
        }]),
        "newly allocated page 1 must only invalidate quads sampling page 1",
    );
    atlas.end_frame();
    drain_dirty(&mut atlas);
    assert_eq!(atlas.dirty_images(), DirtyImages::None);

    // 4. Retiring an empty page (`live_slots == 0`) does NOT force `DirtyImages::Whole`: no live
    //    quad samples the dropped page and `Damage::plan` already diffs unmounted quads.
    drop(big);
    atlas.place(&first, [64.0, 64.0]).expect("keep page 0 live");
    atlas.place(&tall, [IMAGE_ATLAS_SIZE as f32, 256.0]).expect("keep page 0 live");
    atlas.end_frame();
    assert_eq!(atlas.pages.len(), 1);
    assert_eq!(
        atlas.dirty_images(),
        DirtyImages::None,
        "retiring an empty page must not force DirtyImages::Whole",
    );
    drain_dirty(&mut atlas);
    assert_eq!(atlas.dirty_images(), DirtyImages::None);

    // 5. Full `invalidate()` and `clear()` still return `DirtyImages::Whole`.
    atlas.invalidate();
    assert_eq!(atlas.dirty_images(), DirtyImages::Whole);
    drain_dirty(&mut atlas);
    assert_eq!(atlas.dirty_images(), DirtyImages::None);

    assert!(atlas.clear());
    assert_eq!(atlas.dirty_images(), DirtyImages::Whole);
    drain_dirty(&mut atlas);
    assert_eq!(atlas.dirty_images(), DirtyImages::None);
}

#[test]
fn empty_atlas_invalidate_stays_none_and_clear_resets_after_drain() {
    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    assert_eq!(atlas.dirty_images(), DirtyImages::None);

    // Invalidating or clearing an already-empty atlas must never trap empty views on `Whole`.
    atlas.invalidate();
    assert_eq!(atlas.dirty_images(), DirtyImages::None);
    assert!(!atlas.clear());
    assert_eq!(atlas.dirty_images(), DirtyImages::None);

    // Clearing a non-empty atlas reports `Whole` once, then clears back to `None` once drained.
    let px = make_px(32, 32, [40, 120, 200, 255]);
    let _ = atlas.place(&px, [32.0, 32.0]).expect("place");
    drain_dirty(&mut atlas);
    assert!(atlas.clear());
    assert_eq!(atlas.dirty_images(), DirtyImages::Whole);
    drain_dirty(&mut atlas);
    assert_eq!(atlas.dirty_images(), DirtyImages::None);
}

#[test]
fn pre_uploaded_standalone_and_block_replacements_emit_page_scoped_dirty_rects() {
    use crate::ColorGamut;
    use crate::blocks::{BlockFormat, BlockPageMeta};

    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);

    // 1. Pre-uploaded standalone RGBA8 page: creation and in-place replacement (same page/size/UV,
    //    `page.dirty == None`) must both emit a page-scoped `DirtyAtlasRect`.
    let px_standalone = make_px(256, 128, [20, 180, 90, 255]);
    let (placed1, _, _) = atlas
        .place_standalone_image(
            &px_standalone,
            [256, 128],
            1,
            0,
            256,
            128,
            4096,
            1,
            10,
            ColorGamut::Srgb,
            true,
            None,
            true,
        )
        .expect("place pre-uploaded standalone gen 1");
    let sp = placed1.page;
    assert!(atlas.pages[sp].dirty.is_none());
    assert_eq!(
        atlas.dirty_images(),
        DirtyImages::Rects(vec![DirtyAtlasRect {
            page: sp,
            rect: [0, 0, 256, 128],
            slot: [0, 0, 256, 128],
        }]),
        "initial pre-uploaded standalone page must emit a page-scoped DirtyAtlasRect",
    );
    atlas.mark_standalone_page_uploaded(sp);
    drain_dirty(&mut atlas);
    assert_eq!(atlas.dirty_images(), DirtyImages::None);

    let (placed2, _, _) = atlas
        .place_standalone_image(
            &px_standalone,
            [256, 128],
            1,
            0,
            256,
            128,
            4096,
            2,
            11,
            ColorGamut::Srgb,
            true,
            None,
            true,
        )
        .expect("replace pre-uploaded standalone gen 2");
    assert_eq!(placed2.page, sp, "in-place replacement reuses same page index");
    assert!(atlas.pages[sp].dirty.is_none());
    assert_eq!(
        atlas.dirty_images(),
        DirtyImages::Rects(vec![DirtyAtlasRect {
            page: sp,
            rect: [0, 0, 256, 128],
            slot: [0, 0, 256, 128],
        }]),
        "in-place pre-uploaded standalone replacement must emit a page-scoped DirtyAtlasRect",
    );
    atlas.mark_standalone_page_uploaded(sp);
    drain_dirty(&mut atlas);
    assert_eq!(atlas.dirty_images(), DirtyImages::None);

    // 2. Pre-uploaded block-compressed head page: in-place replacement with `page.dirty == None`
    //    must likewise emit a page-scoped `DirtyAtlasRect`.
    let px_block = make_px(256, 128, [200, 50, 120, 255]);
    let block_meta = |generation: u64, gpu_alloc_id: u64| BlockPageMeta {
        source_id: px_block.id,
        base_size: [256, 128],
        mip_level: 0,
        mip_count: 1,
        format: BlockFormat::Bc7,
        srgb: true,
        premultiplied: true,
        gamut: ColorGamut::Srgb,
        level_bytes: 32_768,
        total_block_bytes: 32_768,
        generation,
        gpu_alloc_id,
        max_alloc: 64 * 1024 * 1024,
    };
    let (bp1, _, _) = atlas
        .place_budgeted_block_head_slot(
            &px_block,
            0,
            256,
            128,
            4096,
            1,
            block_meta(1, 20),
            ColorGamut::Srgb,
            None,
            true,
        )
        .expect("place pre-uploaded block gen 1");
    let bp = bp1.page;
    assert_eq!(
        atlas.dirty_images(),
        DirtyImages::Rects(vec![DirtyAtlasRect {
            page: bp,
            rect: [0, 0, 256, 128],
            slot: [0, 0, 256, 128],
        }]),
        "initial pre-uploaded block page must emit a page-scoped DirtyAtlasRect",
    );
    atlas.mark_block_page_uploaded(bp);
    drain_dirty(&mut atlas);
    assert_eq!(atlas.dirty_images(), DirtyImages::None);

    let (bp2, _, _) = atlas
        .place_budgeted_block_head_slot(
            &px_block,
            0,
            256,
            128,
            4096,
            2,
            block_meta(2, 21),
            ColorGamut::Srgb,
            None,
            true,
        )
        .expect("replace pre-uploaded block gen 2");
    assert_eq!(bp2.page, bp, "in-place block replacement reuses same page index");
    assert!(atlas.pages[bp].dirty.is_none());
    assert_eq!(
        atlas.dirty_images(),
        DirtyImages::Rects(vec![DirtyAtlasRect {
            page: bp,
            rect: [0, 0, 256, 128],
            slot: [0, 0, 256, 128],
        }]),
        "in-place pre-uploaded block replacement must emit a page-scoped DirtyAtlasRect",
    );
    atlas.mark_block_page_uploaded(bp);
    drain_dirty(&mut atlas);
    assert_eq!(atlas.dirty_images(), DirtyImages::None);
}

#[test]
fn empty_middle_page_retirement_and_growth_fallbacks_preserve_partial_damage() {
    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);

    let p0_px = make_px(64, 64, [255, 0, 0, 255]);
    let p1_px = make_px(IMAGE_ATLAS_SIZE + 16, 64, [0, 255, 0, 255]);
    let p2_px = make_px(IMAGE_ATLAS_SIZE + 16, 64, [0, 0, 255, 255]);
    assert_eq!(atlas.place(&p0_px, [64.0, 64.0]).unwrap().page, 0);
    assert_eq!(atlas.place(&p1_px, [(IMAGE_ATLAS_SIZE + 16) as f32, 64.0]).unwrap().page, 1);
    assert_eq!(atlas.place(&p2_px, [(IMAGE_ATLAS_SIZE + 16) as f32, 64.0]).unwrap().page, 2);
    atlas.end_frame();
    drain_dirty(&mut atlas);
    assert_eq!(atlas.dirty_images(), DirtyImages::None);

    // Dropping middle page 1 leaves pages.len() == 3 with page 1 inactive and queued for GPU
    // unbind, yet `dirty_images()` stays `DirtyImages::None` (never forcing `Whole`).
    drop(p1_px);
    atlas.place(&p0_px, [64.0, 64.0]).unwrap();
    atlas.place(&p2_px, [(IMAGE_ATLAS_SIZE + 16) as f32, 64.0]).unwrap();
    atlas.end_frame();
    assert_eq!(atlas.pages.len(), 3);
    assert!(!atlas.pages[1].is_active());
    assert_eq!(atlas.dirty_images(), DirtyImages::None);
    drain_dirty(&mut atlas);

    // Growing page 0 conservatively emits a page-scoped `[0, 0, w0, h0]` rect so fallback
    // full-page GPU reconstruction never leaves stale pixels on page 0 while page 2 stays clean.
    let tall = make_px(IMAGE_ATLAS_SIZE, 256, [10, 20, 30, 255]);
    let grown = atlas.place(&tall, [IMAGE_ATLAS_SIZE as f32, 256.0]).unwrap();
    assert_eq!(grown.page, 0);
    assert!(atlas.pages[0].resized);
    let (w0, h0) = (atlas.pages[0].width, atlas.pages[0].height);
    assert_eq!(
        atlas.dirty_images(),
        DirtyImages::Rects(vec![DirtyAtlasRect {
            page: 0,
            rect: [0, 0, w0, h0],
            slot: [0, 0, w0, h0],
        }]),
    );
    drain_dirty(&mut atlas);

    // Subsequent in-place write on page 0 (no resize) emits only the exact slot rectangle.
    p0_px.set(64, 64, [99, 11, 22, 255].repeat(64 * 64));
    let updated = atlas.place(&p0_px, [64.0, 64.0]).unwrap();
    assert_eq!(updated.page, 0);
    assert!(!atlas.pages[0].resized);
    assert_eq!(
        atlas.dirty_images(),
        DirtyImages::Rects(vec![DirtyAtlasRect {
            page: 0,
            rect: updated.rect,
            slot: updated.rect,
        }]),
    );
}

#[test]
fn shelf_span_retirement_uses_gpu_fence_serials_not_frame_count() {
    // 1. Hot unretired hole with virgin space left in the same band skips the hole -> disjoint.
    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    let pinned = make_px(64, 64, [10, 20, 30, 255]);
    let transient = make_px(64, 64, [40, 50, 60, 255]);
    let p_pin = atlas.place(&pinned, [64.0; 2]).unwrap();
    let p_tmp = atlas.place(&transient, [64.0; 2]).unwrap();
    assert_eq!((p_pin.page, p_tmp.page), (0, 0));
    assert!(atlas.pages[0].pending.iter().all(|w| w.disjoint));
    atlas.drain_page_uploads(0, true, |_, _, _, _, _| {});
    atlas.end_frame();

    drop(transient);
    atlas.place(&pinned, [64.0; 2]).unwrap();
    atlas.end_frame(); // frees `transient` at [64..128, 0..64) as unretired.
    assert!(atlas.page_has_unsealed_frees(0));

    let fresh = make_px(64, 64, [70, 80, 90, 255]);
    let p_fresh = atlas.place(&fresh, [64.0; 2]).unwrap();
    assert_eq!(p_fresh.page, 0);
    assert_ne!(
        p_fresh.rect, p_tmp.rect,
        "GPU-backed shelf allocator must prefer virgin space over an unretired freed hole"
    );
    assert!(
        atlas.page_writes_all_disjoint(0),
        "writing to virgin shelf space after another slot freed must stay GPU-disjoint"
    );
    atlas.drain_page_uploads(0, false, |_, _, _, _, _| {});

    // 2. Full page reusing a freed hole stays `disjoint = false` even after 10 atlas frames
    //    without GPU fence completion, and flips to `disjoint = true` ONLY when `completed >= freed`.
    let make_full_with_hole = || {
        let mut full = ImageAtlas::default();
        full.set_backing(Backing::Gpu);
        let mut tiles: Vec<Pixels> = (0..4)
            .map(|i| make_px(512, 512, [i * 40, 10, 20, 255]))
            .collect();
        for t in &tiles {
            assert_eq!(full.place(t, [512.0; 2]).unwrap().page, 0);
        }
        full.drain_page_uploads(0, true, |_, _, _, _, _| {});
        full.end_frame();

        tiles.pop();
        for t in &tiles {
            full.place(t, [512.0; 2]).unwrap();
        }
        full.end_frame();
        (full, tiles)
    };

    // Even after 10 frames with no GPU fence completion (`completed < freed`), stays `disjoint = false`.
    let (mut unretired, tiles_a) = make_full_with_hole();
    for _ in 0..10 {
        for t in &tiles_a {
            unretired.place(t, [512.0; 2]).unwrap();
        }
        unretired.end_frame();
    }
    let serial_a = unretired.seal_page_free_serial(0).expect("unsealed free serial");
    assert_eq!(serial_a, 1);
    let rep_hot = make_px(512, 512, [200, 150, 100, 255]);
    assert_eq!(unretired.place(&rep_hot, [512.0; 2]).unwrap().page, 0);
    assert!(
        !unretired.page_writes_all_disjoint(0),
        "reusing an unretired span must stay disjoint = false regardless of elapsed frame count"
    );

    // Once the sealed GPU fence retires (`completed >= freed`), reusing the hole is `disjoint = true`.
    let (mut retired, _tiles_b) = make_full_with_hole();
    let serial_b = retired.seal_page_free_serial(0).expect("unsealed free serial");
    retired.advance_page_retired_serial(0, serial_b);
    let rep_cold = make_px(512, 512, [100, 200, 150, 255]);
    assert_eq!(retired.place(&rep_cold, [512.0; 2]).unwrap().page, 0);
    assert!(
        retired.page_writes_all_disjoint(0),
        "reusing a fence-retired span (`completed >= freed`) must be GPU-disjoint"
    );

    // 3. Popped trailing band stays `disjoint = false` while unretired and flips to `true` once retired.
    for retire in [false, true] {
        let mut tail = ImageAtlas::default();
        tail.set_backing(Backing::Gpu);
        let top = make_px(1024, 64, [1, 2, 3, 255]);
        let bottom = make_px(1024, 64, [4, 5, 6, 255]);
        assert_eq!(tail.place(&top, [1024.0, 64.0]).unwrap().page, 0);
        assert_eq!(tail.place(&bottom, [1024.0, 64.0]).unwrap().rect, [0, 64, 1024, 64]);
        tail.drain_page_uploads(0, true, |_, _, _, _, _| {});
        tail.end_frame();

        drop(bottom);
        tail.place(&top, [1024.0, 64.0]).unwrap();
        tail.end_frame(); // pops trailing band y=64..128
        let serial = tail.seal_page_free_serial(0).expect("popped tail serial");
        if retire {
            tail.advance_page_retired_serial(0, serial);
        }

        let next = make_px(1024, 64, [7, 8, 9, 255]);
        let p = tail.place(&next, [1024.0, 64.0]).unwrap();
        assert_eq!(p.rect, [0, 64, 1024, 64]);
        assert_eq!(tail.page_writes_all_disjoint(0), retire);
    }
}

#[test]
fn page_reset_folds_active_band_hot_spans_and_oversized_respects_retirement() {
    // 1. Page reset must fold hot free spans inside active bands alongside surviving slots.
    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    let old_slot = make_px(64, 64, [10, 10, 10, 255]);
    let hot_slot = make_px(64, 64, [20, 20, 20, 255]);
    assert_eq!(atlas.place(&old_slot, [64.0; 2]).unwrap().page, 0);
    assert_eq!(atlas.place(&hot_slot, [64.0; 2]).unwrap().page, 0);
    atlas.drain_page_uploads(0, true, |_, _, _, _, _| {});
    atlas.end_frame();

    // Free `hot_slot` in band 0 without retiring its GPU fence.
    drop(hot_slot);
    atlas.place(&old_slot, [64.0; 2]).unwrap();
    atlas.end_frame();
    let s1 = atlas.seal_page_free_serial(0).expect("hot free serial");
    // Now reset shelves directly (simulating idle shelf page reset while `s1` is still unretired).
    atlas.pages[0].reset_shelves();
    let (_, _, disjoint_before_retire) = atlas.pages[0].allocate(64, 64).expect("alloc after reset");
    assert!(
        !disjoint_before_retire,
        "page reset must fold active-band hot spans and surviving slots so reuse is not disjoint before fence"
    );

    // Sealing and retiring the reset serial clears the hot state.
    let s2 = atlas.seal_page_free_serial(0).unwrap_or(s1);
    atlas.advance_page_retired_serial(0, s2.max(s1));
    atlas.pages[0].reset_shelves();
    let s3 = atlas.seal_page_free_serial(0).expect("reset of live slot must stamp new serial");
    let (_, _, disjoint_unretired_reset) = atlas.pages[0].allocate(64, 64).expect("alloc");
    assert!(!disjoint_unretired_reset);
    atlas.advance_page_retired_serial(0, s3);
    let (_, _, disjoint_after_retire) = atlas.pages[0].allocate(64, 64).expect("alloc after retire");
    assert!(disjoint_after_retire);

    // 2. Oversized exact-size non-shelf page reuse must respect GPU fence retirement.
    let mut big = crate::shelf::ImagePage::new(IMAGE_ATLAS_SIZE + 64, 64, false);
    assert_eq!(big.allocate(IMAGE_ATLAS_SIZE + 64, 64), Some((0, 0, true)));
    big.free_rect(0, 0, IMAGE_ATLAS_SIZE + 64);
    assert_eq!(
        big.allocate(IMAGE_ATLAS_SIZE + 64, 64),
        Some((0, 0, false)),
        "reusing an oversized page before GPU fence retirement must be disjoint = false"
    );
    big.free_rect(0, 0, IMAGE_ATLAS_SIZE + 64);
    let big_serial = big.shelves.seal_free_serial().expect("oversized free serial");
    big.shelves.advance_retired_serial(big_serial);
    assert_eq!(
        big.allocate(IMAGE_ATLAS_SIZE + 64, 64),
        Some((0, 0, true)),
        "reusing an oversized page after GPU fence retirement is disjoint = true"
    );
}

#[test]
fn budgeted_shelf_upload_prioritizes_visible_and_resized_slots_excludes_deferred_tags_and_makes_progress() {
    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);

    // Pre-size page 0 to 1024x1024 with 384 virgin rows free (y = 640..1024) so all test tiles
    // land on page 0 without triggering `resized`.
    let anchor = make_px(1024, 512, [1, 1, 1, 255]);
    let filler = make_px(1024, 128, [2, 2, 2, 255]);
    assert_eq!(atlas.place(&anchor, [1024.0, 512.0]).unwrap().page, 0);
    assert_eq!(atlas.place(&filler, [1024.0, 128.0]).unwrap().page, 0);
    assert_eq!(atlas.pages[0].height, 640);
    atlas.pages[0].height = IMAGE_ATLAS_SIZE;
    atlas.drain_page_uploads(0, true, |_, _, _, _, _| {});
    atlas.end_frame();

    // Frame 1: queue three 256x256 tiles (256 KiB each = 768 KiB) without uploading yet.
    let off_a = make_px(256, 256, [10, 0, 0, 255]);
    let off_b = make_px(256, 256, [20, 0, 0, 255]);
    let off_c = make_px(256, 256, [30, 0, 0, 255]);
    let pa = atlas.place(&off_a, [256.0; 2]).unwrap();
    let pb = atlas.place(&off_b, [256.0; 2]).unwrap();
    let pc = atlas.place(&off_c, [256.0; 2]).unwrap();
    assert_eq!((pa.page, pb.page, pc.page), (0, 0, 0));
    let tag_a = atlas.placed_version(&off_a, &pa);
    let tag_b = atlas.placed_version(&off_b, &pb);
    let tag_c = atlas.placed_version(&off_c, &pc);
    atlas.place(&anchor, [1024.0, 512.0]).unwrap();
    atlas.place(&filler, [1024.0, 128.0]).unwrap();
    atlas.end_frame();

    // Frame 2: scroll away from off_a/b/c (unshown now), draw a visible 128x128 tile `vis`, and
    // perform a mid-frame resize (`mid`: 128x128 -> 64x64) so `mid`'s first rect sits in
    // `deferred_this_frame` and must NEVER be deferred by budget pressure.
    let vis = make_px(128, 128, [255, 255, 0, 255]);
    let mid = make_px(128, 128, [0, 255, 255, 255]);
    atlas.place(&anchor, [1024.0, 512.0]).unwrap();
    atlas.place(&filler, [1024.0, 128.0]).unwrap();
    let p_vis = atlas.place(&vis, [128.0; 2]).unwrap();
    let p_mid_old = atlas.place(&mid, [128.0; 2]).unwrap();
    mid.set(64, 64, [255, 0, 255, 255].repeat(64 * 64));
    let p_mid_new = atlas.place(&mid, [64.0; 2]).unwrap();
    assert_eq!((p_vis.page, p_mid_old.page, p_mid_new.page), (0, 0, 0));
    let tag_vis = atlas.placed_version(&vis, &p_vis);
    let tag_mid = atlas.placed_version(&mid, &p_mid_new);

    // Even with a 0-byte remaining budget (e.g. heavy visible burst already spent the frame
    // budget), ALL visible + mid-frame-resized writes MUST upload immediately, AND the dedicated
    // deferred forward-progress slot (`deferred_uploaded_any == false`) guarantees exactly 1
    // deferred tile (`off_a`) uploads while `off_b` & `off_c` defer!
    let mut peeked = Vec::new();
    assert!(atlas.peek_budgeted_pending_write_rects(0, 0, false, &mut peeked));
    assert_eq!(peeked.len(), 4, "peek must match visible + mid-old + mid-new + 1 forward-progress tile");

    let mut budget = 0usize;
    let mut deferred_uploaded_any = false;
    let mut frame1_rects = Vec::new();
    let deferred1 = atlas.drain_page_uploads_budgeted(
        0,
        false,
        &mut budget,
        &mut deferred_uploaded_any,
        |x, y, w, h, _| frame1_rects.push([x, y, w, h]),
    );
    assert!(deferred1);
    assert!(deferred_uploaded_any);
    assert_eq!(frame1_rects, peeked, "drained rects must match peek_budgeted_pending_write_rects");
    assert!(frame1_rects.contains(&p_vis.rect), "visible tile must upload immediately");
    assert!(frame1_rects.contains(&p_mid_old.rect), "mid-frame resized first draw must NEVER defer");
    assert!(frame1_rects.contains(&p_mid_new.rect), "mid-frame resized new draw must upload immediately");
    assert!(frame1_rects.contains(&pa.rect), "dedicated deferred slot guarantees 1 deferred upload");
    assert!(atlas.page_needs_upload_retry(0));

    // Slot tag sync MUST include uploaded slots and EXCLUDE deferred slots (`off_b`, `off_c`).
    let mut tags = Vec::new();
    atlas.collect_page_slot_tags(0, &mut tags);
    assert!(tags.contains(&tag_vis));
    assert!(tags.contains(&tag_mid));
    assert!(tags.contains(&tag_a));
    assert!(!tags.contains(&tag_b), "deferred slot tag must NOT be advertised before upload");
    assert!(!tags.contains(&tag_c), "deferred slot tag must NOT be advertised before upload");

    // If `budget == 0` and `deferred_uploaded_any == true` (another page already used the
    // deferred slot), peek returns empty so `PageTextureRing` skips rotating altogether.
    let mut empty_peek = Vec::new();
    assert!(atlas.peek_budgeted_pending_write_rects(0, 0, true, &mut empty_peek));
    assert!(empty_peek.is_empty());

    // Subsequent frames drain `off_b` and `off_c` cleanly and advertise their tags once uploaded.
    let mut b2 = 0usize;
    let mut d2 = false;
    let mut r2 = Vec::new();
    assert!(atlas.drain_page_uploads_budgeted(0, false, &mut b2, &mut d2, |x, y, w, h, _| {
        r2.push([x, y, w, h]);
    }));
    assert_eq!(r2, vec![pb.rect]);

    let mut b3 = 0usize;
    let mut d3 = false;
    let mut r3 = Vec::new();
    assert!(!atlas.drain_page_uploads_budgeted(0, false, &mut b3, &mut d3, |x, y, w, h, _| {
        r3.push([x, y, w, h]);
    }));
    assert_eq!(r3, vec![pc.rect]);
    assert!(!atlas.page_needs_upload_retry(0));

    atlas.collect_page_slot_tags(0, &mut tags);
    assert!(tags.contains(&tag_b));
    assert!(tags.contains(&tag_c));
}

#[test]
fn gpu_resident_slot_rejects_out_of_order_stale_generation_publish() {
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    let slot = crate::gpu_upload::GpuResidentSlot::new();
    let alive = Arc::new(AtomicBool::new(true));
    let dev = 7u64;

    // Publish generation 2 first (newer worker finished first).
    let h2: crate::gpu_upload::GpuImageHandle = Arc::new(2u32);
    assert!(slot.publish_entry(dev, 2, Arc::downgrade(&alive), Arc::clone(&h2)));
    assert_eq!(
        slot.get_handle(dev, 2)
            .and_then(|h| h.downcast_ref::<u32>().copied()),
        Some(2)
    );

    // Slow worker finishing generation 1 late must be rejected atomically without overwriting gen 2.
    let h1: crate::gpu_upload::GpuImageHandle = Arc::new(1u32);
    assert!(
        !slot.publish_entry(dev, 1, Arc::downgrade(&alive), h1),
        "stale older generation must never overwrite a newer resident generation"
    );
    assert_eq!(
        slot.get_handle(dev, 2)
            .and_then(|h| h.downcast_ref::<u32>().copied()),
        Some(2)
    );

    // While generation 3 is in flight, a late generation 2 publish must also be rejected.
    assert!(slot.try_begin_upload(dev, 3));
    let h2_late: crate::gpu_upload::GpuImageHandle = Arc::new(22u32);
    assert!(
        !slot.publish_entry(dev, 2, Arc::downgrade(&alive), h2_late),
        "older generation must not publish while a newer generation is already in flight"
    );
    let h3: crate::gpu_upload::GpuImageHandle = Arc::new(3u32);
    assert!(slot.publish_entry(dev, 3, Arc::downgrade(&alive), h3));
    assert_eq!(
        slot.get_handle(dev, 3)
            .and_then(|h| h.downcast_ref::<u32>().copied()),
        Some(3)
    );
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn budgeted_end_frame_keeps_mid_frame_resized_slot_urgent_under_zero_budget() {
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

    // Pre-size page 0 to 1024x1024 so subsequent tiles stay on page 0 without full-page resize.
    let anchor = make_px(1024, 512, [1, 1, 1, 255]);
    let filler = make_px(1024, 128, [2, 2, 2, 255]);
    assert_eq!(atlas.place(&anchor, [1024.0, 512.0]).unwrap().page, 0);
    assert_eq!(atlas.place(&filler, [1024.0, 128.0]).unwrap().page, 0);
    atlas.drain_page_uploads(0, true, |_, _, _, _, _| {});
    atlas.end_frame();

    // Frame 1: queue a background tile without uploading it yet.
    let bg = make_px(256, 256, [10, 20, 30, 255]);
    let p_bg = atlas.place(&bg, [256.0; 2]).unwrap();
    assert_eq!(p_bg.page, 0);
    atlas.place(&anchor, [1024.0, 512.0]).unwrap();
    atlas.place(&filler, [1024.0, 128.0]).unwrap();
    atlas.end_frame();

    // Frame 2: scroll away from `bg`, and resize a visible slot `mid` mid-frame so `(mid.id, 0)`
    // is enqueued twice in `touched_slots` before budgeted `end_frame()`.
    let mid = make_px(128, 128, [0, 255, 255, 255]);
    atlas.place(&anchor, [1024.0, 512.0]).unwrap();
    atlas.place(&filler, [1024.0, 128.0]).unwrap();
    let p_mid_old = atlas.place(&mid, [128.0; 2]).unwrap();
    mid.set(64, 64, [255, 0, 255, 255].repeat(64 * 64));
    let p_mid_new = atlas.place(&mid, [64.0; 2]).unwrap();
    assert_eq!((p_mid_old.page, p_mid_new.page), (0, 0));
    assert!(
        atlas.touched_slots.iter().filter(|&&k| k == (mid.id, 0)).count() >= 2,
        "mid-frame resize must enqueue the resized key twice in touched_slots"
    );

    atlas.end_frame();
    assert!(
        atlas.slots.get(&(mid.id, 0)).is_some_and(|s| s.exposure.is_shown()),
        "duplicate touched_slots entry must not clobber slot.shown back to false"
    );
    assert_eq!(
        atlas.shown_slots.iter().filter(|&&k| k == (mid.id, 0)).count(),
        1,
        "shown_slots must deduplicate promoted keys"
    );

    // Post-end_frame with 0 remaining background budget and forward-progress slot already spent:
    // both `mid`'s resized slot and its deferred previous rect stay urgent, while `bg` defers.
    let plan = atlas.plan_budgeted_pending(0, 0, true);
    let mut mid_new_decision = None;
    let mut mid_old_decision = None;
    let mut bg_decision = None;
    for (p, &decision) in atlas.pages[0].pending.iter().zip(&plan) {
        let rect = [p.slot_x, p.slot_y, p.slot_w, p.slot_h];
        if rect == p_mid_new.rect {
            mid_new_decision = Some(decision);
        } else if rect == p_mid_old.rect {
            mid_old_decision = Some(decision);
        } else if rect == p_bg.rect {
            bg_decision = Some(decision);
        }
    }
    assert_eq!(
        mid_new_decision,
        Some((true, true)),
        "resized visible slot must stay urgent after budgeted end_frame()"
    );
    assert_eq!(
        mid_old_decision,
        Some((true, true)),
        "mid-frame resized previous rect must stay urgent in deferred_prev_frame"
    );
    assert_eq!(
        bg_decision,
        Some((false, false)),
        "unshown background tile must defer under zero remaining budget"
    );
}

#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png"))]
#[test]
fn try_refresh_shown_in_place_bails_when_shown_budgeted_head_is_evicted_or_purged() {
    use std::sync::Arc;
    use crate::{GpuBudget, HeadState, ImageCache, ImageLimits};

    struct ResetGuard {
        _scope: crate::gpu_upload::test_scope::ScopeGuard,
    }
    impl Drop for ResetGuard {
        fn drop(&mut self) {
            crate::reset_residency_for_test();
        }
    }

    let _guard = ResetGuard { _scope: crate::gpu_upload::test_scope::enter() };
    const DEV_KEY: u64 = 0x7000_b091;
    const HEAD_BYTES: u64 = 192 * 192 * 4;
    let cache = ImageCache::new(Arc::new(|| {}));
    let load_192 = |rgba: [u8; 4]| {
        let png = crate::test_fixtures::encode_png_solid(192, 192, rgba);
        let img = cache.load_with_limits(png, ImageLimits::new().with_gpu_only(true).with_mips(false));
        assert_eq!(img.wait(), Ok([192, 192]));
        img
    };

    // 1. Shared-device LRU eviction by another atlas invalidates `win_b`'s shown head.
    {
        crate::reset_residency_for_test();
        ImageCache::set_gpu_budget(Some(GpuBudget { resident: HEAD_BYTES, volatile: 0 }));
        let img_a = load_192([10, 20, 30, 255]);
        let img_b = load_192([40, 50, 60, 255]);
        let px = make_px(16, 16, [1, 2, 3, 255]);
        let (mut win_a, mut win_b) = (ImageAtlas::default(), ImageAtlas::default());
        for a in [&mut win_a, &mut win_b] {
            a.set_backing(Backing::Gpu);
            a.set_gpu_device_key(Some(DEV_KEY));
        }
        assert!(win_a.place(img_a.pixels(), [192.0, 192.0]).is_some());
        assert!(win_b.place(&px, [16.0, 16.0]).is_some());
        let pb = win_b.place(img_a.pixels(), [192.0, 192.0]).expect("win_b places img_a");
        assert!(win_b.pages[pb.page].is_standalone_image());
        win_a.end_frame();
        win_b.end_frame();
        crate::unpin_atlas_after_submit(win_a.atlas_id());
        crate::unpin_atlas_after_submit(win_b.atlas_id());
        assert!(win_b.all_shown_current());

        // Positive check: while `img_a` stays resident, `px` refreshes in place.
        px.set(16, 16, [9, 8, 7, 255].repeat(16 * 16));
        let updated = win_b.try_refresh_shown_in_place().expect("resident head allows refresh");
        let px_gen = win_b.slots.get(&(px.id, 0)).unwrap().generation;
        assert_eq!(updated, vec![(px.id, px_gen)]);

        assert!(win_a.place(img_b.pixels(), [192.0, 192.0]).is_some());
        win_a.end_frame();
        crate::unpin_atlas_after_submit(win_a.atlas_id());
        assert_eq!(crate::head_state_for_test(img_a.pixels().id), None);
        assert!(!win_b.all_shown_current());
        px.set(16, 16, [11, 22, 33, 255].repeat(16 * 16));
        assert_eq!(win_b.try_refresh_shown_in_place(), None);
        assert_eq!(win_b.slots.get(&(px.id, 0)).unwrap().generation, px_gen);
    }

    // 2. Demotion to `Volatile` followed by OS purge also forces `None` without mutating `px`.
    {
        crate::reset_residency_for_test();
        crate::set_mock_purgeable_for_test(true);
        ImageCache::set_gpu_budget(Some(GpuBudget { resident: HEAD_BYTES, volatile: HEAD_BYTES }));
        let img_v = load_192([70, 80, 90, 255]);
        let img_w = load_192([100, 110, 120, 255]);
        let px = make_px(16, 16, [4, 5, 6, 255]);
        let (mut win_v, mut win_w) = (ImageAtlas::default(), ImageAtlas::default());
        for a in [&mut win_v, &mut win_w] {
            a.set_backing(Backing::Gpu);
            a.set_gpu_device_key(Some(DEV_KEY));
        }
        assert!(win_v.place(&px, [16.0, 16.0]).is_some());
        assert!(win_v.place(img_v.pixels(), [192.0, 192.0]).is_some());
        win_v.end_frame();
        crate::unpin_atlas_after_submit(win_v.atlas_id());
        let px_gen = win_v.slots.get(&(px.id, 0)).unwrap().generation;

        assert!(win_w.place(img_w.pixels(), [192.0, 192.0]).is_some());
        win_w.end_frame();
        crate::unpin_atlas_after_submit(win_w.atlas_id());
        assert_eq!(crate::head_state_for_test(img_v.pixels().id), Some(HeadState::Volatile));
        assert_eq!(crate::purge_all_volatile_for_test(), 1);
        assert!(!win_v.all_shown_current());
        px.set(16, 16, [44, 55, 66, 255].repeat(16 * 16));
        assert_eq!(win_v.try_refresh_shown_in_place(), None);
        assert_eq!(win_v.slots.get(&(px.id, 0)).unwrap().generation, px_gen);
    }
}

#[test]
fn try_refresh_shown_in_place_bails_when_shared_tail_page_is_no_longer_live() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use crate::gpu_upload::PublishedTail;
    use crate::shelf::TailPageMeta;

    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    let px = make_px(16, 16, [1, 2, 3, 255]);
    let tail_px = make_px(64, 64, [20, 30, 40, 255]);
    assert!(atlas.place(&px, [16.0, 16.0]).is_some());
    let alive = Arc::new(AtomicBool::new(true));
    let tail = PublishedTail {
        device_key: 0x7000_b092,
        generation: tail_px.inner.generation.load(Ordering::Acquire),
        level: 1,
        page_id: 7,
        page_size: [256, 256],
        rect: [0, 0, 64, 64],
        meta: TailPageMeta::Rgba8,
        gamut: crate::ColorGamut::Srgb,
        page_texture: Arc::new(0xBEEFu64),
        lease: Arc::new(()),
        alive: Arc::downgrade(&alive),
    };
    let (placed, _, _) = atlas
        .place_published_tail(&tail_px, tail, IMAGE_ATLAS_SIZE, true, true)
        .expect("place shared tail");
    assert!(atlas.pages[placed.page].shared_tail_ref().is_some_and(|r| r.is_live()));
    atlas.end_frame();
    assert!(atlas.shown_slots.contains(&(px.id, 0)));
    assert!(atlas.shown_slots.contains(&(tail_px.id, 1)));
    // Visit `px` before `tail_px` deterministically so bail-out proves pass 1 leaves `px` unmutated.
    atlas.shown_slots = vec![(px.id, 0), (tail_px.id, 1)];

    px.set(16, 16, [7, 8, 9, 255].repeat(16 * 16));
    let updated = atlas.try_refresh_shown_in_place().expect("live shared tail allows refresh");
    let px_gen = atlas.slots.get(&(px.id, 0)).unwrap().generation;
    assert_eq!(updated, vec![(px.id, px_gen)]);

    alive.store(false, Ordering::Release);
    assert!(!atlas.pages[placed.page].shared_tail_ref().unwrap().is_live());
    px.set(16, 16, [70, 80, 90, 255].repeat(16 * 16));
    assert_eq!(atlas.try_refresh_shown_in_place(), None);
    assert_eq!(atlas.slots.get(&(px.id, 0)).unwrap().generation, px_gen);
}

#[test]
fn budgeted_peek_caches_plan_dedups_deferred_patches_invalidates_and_releases_on_trim() {
    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    let anchor = make_px(1024, 512, [1, 1, 1, 255]);
    let filler = make_px(1024, 128, [2, 2, 2, 255]);
    let slot_a = make_px(64, 64, [10, 20, 30, 255]);
    let slot_b = make_px(64, 64, [40, 50, 60, 255]);
    assert_eq!(atlas.place(&anchor, [1024.0, 512.0]).unwrap().page, 0);
    assert_eq!(atlas.place(&filler, [1024.0, 128.0]).unwrap().page, 0);
    let pa = atlas.place(&slot_a, [64.0; 2]).unwrap();
    let pb = atlas.place(&slot_b, [64.0; 2]).unwrap();
    assert_eq!((pa.page, pb.page), (0, 0));
    atlas.drain_page_uploads(0, true, |_, _, _, _, _| {});
    atlas.end_frame();

    // Queue 9 partial patches on `slot_a` (one 32x32 = 4096 B followed by eight 4x4 = 64 B patches)
    // and one 16x16 = 1024 B patch on `slot_b`.
    let fb_a = [200, 10, 10, 255].repeat(64 * 64);
    let fb_b = [10, 200, 10, 255].repeat(64 * 64);
    let a_rects = [
        [0, 0, 32, 32],
        [32, 0, 4, 4], [36, 0, 4, 4], [40, 0, 4, 4], [44, 0, 4, 4],
        [48, 0, 4, 4], [52, 0, 4, 4], [56, 0, 4, 4], [60, 0, 4, 4],
    ];
    slot_a.update_rects(64, 64, &fb_a, &a_rects);
    slot_b.update_rects(64, 64, &fb_b, &[[0, 0, 16, 16]]);
    atlas.place(&anchor, [1024.0, 512.0]).unwrap();
    atlas.place(&filler, [1024.0, 128.0]).unwrap();
    atlas.place(&slot_a, [64.0; 2]).unwrap();
    atlas.place(&slot_b, [64.0; 2]).unwrap();
    atlas.end_frame();

    // Frame 2: scroll away from slot_a and slot_b so their pending patches are non-urgent.
    atlas.place(&anchor, [1024.0, 512.0]).unwrap();
    atlas.place(&filler, [1024.0, 128.0]).unwrap();
    atlas.end_frame();
    assert!(atlas.budget_scratch.is_none(), "scratch stays unallocated before over-budget plan");
    assert_eq!(atlas.pages[0].pending.len(), 10);

    // Budget 1024 B with forward-progress slot already spent: slot_a's first patch (4096 B) defers,
    // all 8 smaller follow-up patches on slot_a also defer with deduplicated slot tracking (len == 1),
    // while slot_b's 1024 B patch fits and uploads.
    let mut peeked = Vec::new();
    assert!(atlas.peek_budgeted_pending_write_rects(0, 1024, true, &mut peeked));
    let expected_b = [pb.rect[0], pb.rect[1], 16, 16];
    assert_eq!(peeked, vec![expected_b]);
    assert_eq!(atlas.budget_plan_evals, 1);
    assert_eq!(
        atlas.budget_scratch.as_deref().unwrap().deferred_slots_len(),
        1,
        "repeated deferred patches for the same slot must not pile up duplicates",
    );

    // Immediate drain with matching inputs reuses the cached plan without re-evaluating.
    let (mut budget, mut deferred_any) = (1024usize, true);
    let mut drained = Vec::new();
    assert!(atlas.drain_page_uploads_budgeted(0, false, &mut budget, &mut deferred_any, |x, y, w, h, _| {
        drained.push([x, y, w, h]);
    }));
    assert_eq!(drained, peeked);
    assert_eq!(atlas.budget_plan_evals, 1, "drain must reuse cached peek plan without re-evaluating");
    assert_eq!(atlas.pages[0].pending.len(), 9, "all 9 slot_a patches stay deferred in order");

    // Peek returns empty when slot_a is unshown and budget is 0 + deferred slot spent, then an
    // intervening `place(&slot_a)` invalidates the cached plan so drain immediately uploads slot_a.
    assert!(atlas.peek_budgeted_pending_write_rects(0, 0, true, &mut peeked));
    assert!(peeked.is_empty());
    assert_eq!(atlas.budget_plan_evals, 2);
    atlas.place(&slot_a, [64.0; 2]).unwrap();
    let (mut b2, mut d2) = (0usize, true);
    let mut drained_a = Vec::new();
    assert!(!atlas.drain_page_uploads_budgeted(0, false, &mut b2, &mut d2, |x, y, w, h, _| {
        drained_a.push([x, y, w, h]);
    }));
    assert_eq!(atlas.budget_plan_evals, 3, "intervening visibility change must invalidate cached plan");
    assert_eq!(drained_a.len(), 9, "newly visible slot_a must upload all 9 queued patches immediately");

    atlas.end_frame();
    atlas.trim_unused();
    assert!(atlas.budget_scratch.is_none(), "trim_unused must release budgeted-plan scratch");
}