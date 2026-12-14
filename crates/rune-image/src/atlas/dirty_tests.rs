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
fn shelf_span_cooldown_distinguishes_hot_vs_cold_freed_regions() {
    use crate::shelf::IN_FLIGHT_GPU_FRAMES;

    // 1. Hot freed span with virgin space left in the same band skips the hot hole -> disjoint.
    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    let pinned = make_px(64, 64, [10, 20, 30, 255]);
    let transient = make_px(64, 64, [40, 50, 60, 255]);
    let p_pin = atlas.place(&pinned, [64.0; 2]).unwrap();
    let p_tmp = atlas.place(&transient, [64.0; 2]).unwrap();
    assert_eq!(p_pin.page, 0);
    assert_eq!(p_tmp.page, 0);
    assert!(atlas.pages[0].pending.iter().all(|w| w.disjoint));
    atlas.drain_page_uploads(0, true, |_, _, _, _, _| {});
    atlas.end_frame();

    drop(transient);
    atlas.place(&pinned, [64.0; 2]).unwrap();
    atlas.end_frame(); // frees `transient` at [64..128, 0..64) as HOT.

    let fresh = make_px(64, 64, [70, 80, 90, 255]);
    let p_fresh = atlas.place(&fresh, [64.0; 2]).unwrap();
    assert_eq!(p_fresh.page, 0);
    assert_ne!(
        p_fresh.rect, p_tmp.rect,
        "allocator must prefer virgin/cold space over a hot recently freed hole"
    );
    assert!(
        atlas.page_writes_all_disjoint(0),
        "writing to virgin shelf space after another slot freed must remain GPU-disjoint"
    );
    atlas.drain_page_uploads(0, false, |_, _, _, _, _| {});

    // 2. Completely filled page forced to reuse a HOT freed hole (`age <= IN_FLIGHT_GPU_FRAMES`)
    //    must mark `disjoint = false`; once `age > IN_FLIGHT_GPU_FRAMES`, reusing that hole
    //    is provably GPU-disjoint (`disjoint = true`).
    for &(wait_frames, expect_disjoint) in &[
        (0u64, false),
        (IN_FLIGHT_GPU_FRAMES - 1, false),
        (IN_FLIGHT_GPU_FRAMES, true),
    ] {
        let mut full = ImageAtlas::default();
        full.set_backing(Backing::Gpu);
        // Fill 1024x1024 completely with four 512x512 tiles so no virgin room remains.
        let mut tiles: Vec<Pixels> = (0..4)
            .map(|i| make_px(512, 512, [i * 40, 10, 20, 255]))
            .collect();
        for t in &tiles {
            assert_eq!(full.place(t, [512.0; 2]).unwrap().page, 0);
        }
        full.drain_page_uploads(0, true, |_, _, _, _, _| {});
        full.end_frame();

        // Drop tile 3 so its 512x512 rect frees on the next end_frame (shown on frame 0 -> freed at frame 1).
        tiles.pop();
        for t in &tiles {
            full.place(t, [512.0; 2]).unwrap();
        }
        full.end_frame();

        // Advance `wait_frames` frames while keeping tiles 0..3 alive and shown.
        for _ in 0..wait_frames {
            for t in &tiles {
                full.place(t, [512.0; 2]).unwrap();
            }
            full.end_frame();
        }

        let replacement = make_px(512, 512, [200, 150, 100, 255]);
        let placed = full.place(&replacement, [512.0; 2]).unwrap();
        assert_eq!(placed.page, 0);
        assert_eq!(
            full.page_writes_all_disjoint(0),
            expect_disjoint,
            "wait_frames={wait_frames} (threshold={IN_FLIGHT_GPU_FRAMES}) disjoint mismatch"
        );
    }

    // 3. Popped trailing band reused while hot forces `disjoint = false`, then becomes `disjoint = true` once cold.
    for &(wait_frames, expect_disjoint) in &[(0u64, false), (IN_FLIGHT_GPU_FRAMES, true)] {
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
        tail.end_frame(); // pops trailing band y=64..128!

        for _ in 0..wait_frames {
            tail.place(&top, [1024.0, 64.0]).unwrap();
            tail.end_frame();
        }

        let next = make_px(1024, 64, [7, 8, 9, 255]);
        let p = tail.place(&next, [1024.0, 64.0]).unwrap();
        assert_eq!(p.rect, [0, 64, 1024, 64]);
        assert_eq!(
            tail.page_writes_all_disjoint(0),
            expect_disjoint,
            "popped tail band wait_frames={wait_frames} disjoint mismatch"
        );
    }
}

#[test]
fn budgeted_shelf_upload_prioritizes_visible_writes_and_guarantees_forward_progress() {
    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);

    // First establish page 0 at 1024x1024 with 384 rows free (y = 640..1024) so all four 256x256
    // tiles fit on page 0 as incremental writes without triggering `resized`.
    let anchor = make_px(1024, 512, [1, 1, 1, 255]);
    let filler = make_px(1024, 128, [2, 2, 2, 255]);
    let p_anchor = atlas.place(&anchor, [1024.0, 512.0]).unwrap();
    assert_eq!(p_anchor.page, 0);
    assert_eq!(atlas.place(&filler, [1024.0, 128.0]).unwrap().page, 0);
    assert_eq!(atlas.pages[0].height, IMAGE_ATLAS_SIZE);
    atlas.drain_page_uploads(0, true, |_, _, _, _, _| {});
    atlas.end_frame();

    // Frame 1: place three 256x256 tiles (256 KiB each = 768 KiB total) without uploading yet.
    let off_a = make_px(256, 256, [10, 0, 0, 255]);
    let off_b = make_px(256, 256, [20, 0, 0, 255]);
    let off_c = make_px(256, 256, [30, 0, 0, 255]);
    let pa = atlas.place(&off_a, [256.0; 2]).unwrap();
    let pb = atlas.place(&off_b, [256.0; 2]).unwrap();
    let pc = atlas.place(&off_c, [256.0; 2]).unwrap();
    assert_eq!((pa.page, pb.page, pc.page), (0, 0, 0));
    atlas.place(&anchor, [1024.0, 512.0]).unwrap();
    atlas.place(&filler, [1024.0, 128.0]).unwrap();
    atlas.end_frame();

    // Frame 2: scroll away from off_a/b/c (they stay resident under UNSHOWN_GRACE_FRAMES but are
    // now neither `touched` nor `shown`), and draw a new visible 256x256 tile `vis`.
    let vis = make_px(256, 256, [255, 255, 0, 255]);
    atlas.place(&anchor, [1024.0, 512.0]).unwrap();
    atlas.place(&filler, [1024.0, 128.0]).unwrap();
    let p_vis = atlas.place(&vis, [256.0; 2]).unwrap();
    assert_eq!(p_vis.page, 0);
    assert!(!atlas.pages[0].resized);
    assert!(!atlas.pages[0].full_upload);
    atlas.end_frame();

    // Drain with a tight 512 KiB budget: `vis` (256 KiB, urgent) MUST upload immediately, plus
    // at most 1 non-visible tile (256 KiB) to stay within budget; the remaining 2 defer.
    let mut budget = 512 * 1024;
    let mut any_uploaded = false;
    let mut frame1_rects = Vec::new();
    let deferred1 = atlas.drain_page_uploads_budgeted(
        0,
        false,
        &mut budget,
        &mut any_uploaded,
        |x, y, w, h, _| frame1_rects.push([x, y, w, h]),
    );
    assert!(deferred1, "excess non-visible writes must defer past per-frame budget");
    assert!(any_uploaded);
    assert!(
        frame1_rects.contains(&p_vis.rect),
        "visible current-frame tile must upload immediately with zero delay"
    );
    assert_eq!(frame1_rects.len(), 2, "budget allows visible + 1 non-visible tile");
    assert!(atlas.page_needs_upload_retry(0));
    assert!(!atlas.dirty_images().is_none());

    // Frame 3: even with a tiny 64 KiB budget (< 256 KiB single tile), forward progress guarantees
    // at least 1 deferred tile uploads when `any_uploaded == false`.
    let mut tiny_budget = 64 * 1024;
    let mut any2 = false;
    let mut frame2_rects = Vec::new();
    let deferred2 = atlas.drain_page_uploads_budgeted(
        0,
        false,
        &mut tiny_budget,
        &mut any2,
        |x, y, w, h, _| frame2_rects.push([x, y, w, h]),
    );
    assert!(deferred2, "one tile remains after forward-progress single upload");
    assert_eq!(frame2_rects.len(), 1, "oversized single non-visible tile must never starve");

    // Frame 4: final deferred tile drains cleanly and clears retry state.
    let mut tiny_budget3 = 64 * 1024;
    let mut any3 = false;
    let mut frame3_rects = Vec::new();
    let deferred3 = atlas.drain_page_uploads_budgeted(
        0,
        false,
        &mut tiny_budget3,
        &mut any3,
        |x, y, w, h, _| frame3_rects.push([x, y, w, h]),
    );
    assert!(!deferred3);
    assert_eq!(frame3_rects.len(), 1);
    assert!(!atlas.page_needs_upload_retry(0));

    let all: Vec<[u32; 4]> = frame1_rects
        .into_iter()
        .chain(frame2_rects)
        .chain(frame3_rects)
        .collect();
    for expected in [p_vis.rect, pa.rect, pb.rect, pc.rect] {
        assert!(all.contains(&expected), "every queued rect must upload exactly once");
    }
}