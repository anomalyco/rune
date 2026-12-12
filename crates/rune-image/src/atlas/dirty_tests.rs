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

    // 2. Growing active page 0 (`resized == true`) emits a page-scoped DirtyAtlasRect on page 0.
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

    // 4. Evicting/dropping page 1 returns `DirtyImages::Whole`.
    drop(big);
    atlas.place(&first, [64.0, 64.0]).expect("keep page 0 live");
    atlas.place(&tall, [IMAGE_ATLAS_SIZE as f32, 256.0]).expect("keep page 0 live");
    atlas.end_frame();
    assert_eq!(
        atlas.dirty_images(),
        DirtyImages::Whole,
        "evicting/dropping an atlas page must still return DirtyImages::Whole",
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