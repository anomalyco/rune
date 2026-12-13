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

    // 2. Append-only shelf growth on active page 0 (`resized == true`, `!full_upload`) emits only
    //    the newly written rectangle so existing `0..old_h` slots on page 0 stay valid.
    let tall = make_px(IMAGE_ATLAS_SIZE, 256, [0, 255, 0, 255]);
    let p0_grow = atlas.place(&tall, [IMAGE_ATLAS_SIZE as f32, 256.0]).expect("grow page 0");
    assert_eq!(p0_grow.page, 0);
    assert!(atlas.pages[0].height > h0, "page 0 should have grown");
    assert!(atlas.pages[0].resized);
    assert!(!atlas.pages[0].full_upload);
    assert_eq!(
        atlas.dirty_images(),
        DirtyImages::Rects(vec![DirtyAtlasRect {
            page: 0,
            rect: p0_grow.rect,
            slot: p0_grow.rect,
        }]),
        "append-only shelf growth must emit only the newly written slot rect, not the full page",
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

    // Append-only shelf growth falls back to `[0, 0, w, h]` when `dirty_overflow` or `full_upload`
    // is set, and emits `dirty_rects` directly when present.
    let tall = make_px(IMAGE_ATLAS_SIZE, 256, [10, 20, 30, 255]);
    let grown = atlas.place(&tall, [IMAGE_ATLAS_SIZE as f32, 256.0]).unwrap();
    assert_eq!(grown.page, 0);
    assert!(atlas.pages[0].resized);
    assert_eq!(
        atlas.dirty_images(),
        DirtyImages::Rects(vec![DirtyAtlasRect {
            page: 0,
            rect: grown.rect,
            slot: grown.rect,
        }]),
    );

    let (w0, h0) = (atlas.pages[0].width, atlas.pages[0].height);
    atlas.pages[0].dirty_overflow = true;
    assert_eq!(
        atlas.dirty_images(),
        DirtyImages::Rects(vec![DirtyAtlasRect {
            page: 0,
            rect: [0, 0, w0, h0],
            slot: [0, 0, w0, h0],
        }]),
    );
    atlas.pages[0].dirty_overflow = false;
    atlas.pages[0].full_upload = true;
    assert_eq!(
        atlas.dirty_images(),
        DirtyImages::Rects(vec![DirtyAtlasRect {
            page: 0,
            rect: [0, 0, w0, h0],
            slot: [0, 0, w0, h0],
        }]),
    );
    atlas.pages[0].full_upload = false;
    atlas.pages[0].dirty_rects.push((grown.rect, grown.rect));
    assert_eq!(
        atlas.dirty_images(),
        DirtyImages::Rects(vec![DirtyAtlasRect {
            page: 0,
            rect: grown.rect,
            slot: grown.rect,
        }]),
    );
}
