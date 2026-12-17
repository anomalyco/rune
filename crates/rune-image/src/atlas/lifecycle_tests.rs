//! Regression tests for at-rest shelf repacking followed by cross-page compaction.

use crate::atlas::{Backing, IMAGE_ATLAS_SIZE, ImageAtlas};
use crate::pixels::Pixels;

fn make_px(w: u32, h: u32, rgba: [u8; 4]) -> Pixels {
    let p = Pixels::new();
    p.set(w, h, rgba.repeat((w * h) as usize));
    p
}

fn assert_rect_rgba(data: &[u8], [x, y, w, h]: [u32; 4], expected: [u8; 4]) {
    let stride = IMAGE_ATLAS_SIZE as usize * 4;
    for row in 0..h as usize {
        let start = (y as usize + row) * stride + x as usize * 4;
        for px in data[start..start + w as usize * 4].chunks_exact(4) {
            assert_eq!(px, expected);
        }
    }
}

fn run_repack_then_cross_page_case(pre_shrink_to_192: bool) {
    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Cpu);

    // 16 fillers (768x64) fill all 16 bands of page 0 (1024 rows), with 3 survivors (256x64)
    // sharing bands 0..3 so all three remain spread across 192 rows after the fillers evict.
    let surv_colors = [[10, 120, 210, 255], [220, 40, 160, 255], [40, 200, 90, 255]];
    let fillers: Vec<Pixels> = (0..16).map(|_| make_px(768, 64, [5, 5, 5, 255])).collect();
    let survivors: Vec<Pixels> = surv_colors.iter().map(|&c| make_px(256, 64, c)).collect();
    let p1_color = [250, 180, 20, 255];
    let p1_keep = make_px(512, 128, p1_color);
    let p1_blocker = pre_shrink_to_192.then(|| make_px(1024, 896, [8, 8, 8, 255]));

    for i in 0..16 {
        assert_eq!(atlas.place(&fillers[i], [768.0, 64.0]).unwrap().page, 0);
        if i < 3 {
            let s = atlas.place(&survivors[i], [256.0, 64.0]).unwrap();
            assert_eq!((s.page, s.rect), (0, [768, i as u32 * 64, 256, 64]));
        }
    }
    let p1_orig = atlas.place(&p1_keep, [512.0, 128.0]).unwrap();
    assert_eq!((p1_orig.page, p1_orig.rect), (1, [0, 0, 512, 128]));
    if let Some(blocker) = &p1_blocker {
        assert_eq!(atlas.place(blocker, [1024.0, 896.0]).unwrap().page, 1);
    }
    atlas.end_frame();
    assert_eq!(atlas.pages.len(), 2);
    assert_eq!(atlas.pages[0].height, IMAGE_ATLAS_SIZE);

    if pre_shrink_to_192 {
        // Drop bands 3..16 while `p1_blocker` keeps page 1 pinned off page 0, shrinking
        // page 0 to 192 rows so the next rest exercises the 192 -> 64 -> 192 transition.
        for i in 0..3 {
            assert_eq!(atlas.place(&fillers[i], [768.0, 64.0]).unwrap().page, 0);
            assert_eq!(atlas.place(&survivors[i], [256.0, 64.0]).unwrap().page, 0);
        }
        assert_eq!(atlas.place(&p1_keep, [512.0, 128.0]).unwrap().page, 1);
        assert_eq!(atlas.place(p1_blocker.as_ref().unwrap(), [1024.0, 896.0]).unwrap().page, 1);
        atlas.end_frame();
        let _moved = atlas.rest_with_moves();
        assert_eq!(atlas.pages.len(), 2);
        assert_eq!(atlas.pages[0].height, 192);
        assert_eq!(atlas.pages[0].data().len(), IMAGE_ATLAS_SIZE as usize * 192 * 4);
    }

    for s in &survivors {
        assert_eq!(atlas.place(s, [256.0, 64.0]).unwrap().page, 0);
    }
    assert_eq!(atlas.place(&p1_keep, [512.0, 128.0]).unwrap().page, 1);
    atlas.end_frame();
    atlas.clear_page_uploads(0);
    atlas.clear_page_uploads(1);

    let moved = atlas.rest_with_moves();
    assert!(!moved.is_empty());
    assert_eq!(atlas.pages.len(), 1);
    let page = &atlas.pages[0];
    assert_eq!((page.width, page.height), (IMAGE_ATLAS_SIZE, 192));
    assert_eq!(page.data().len(), page.width as usize * page.height as usize * 4);
    assert!(page.full_upload);
    assert_eq!(page.dirty, Some((0, 192)));

    let p1_now = atlas.place(&p1_keep, [512.0, 128.0]).unwrap();
    assert_eq!((p1_now.page, p1_now.rect), (0, [0, 64, 512, 128]));
    for (s, &color) in survivors.iter().zip(&surv_colors) {
        let placed = atlas.place(s, [256.0, 64.0]).unwrap();
        assert_eq!(placed.page, 0);
        assert_rect_rgba(atlas.pages[0].data(), placed.rect, color);
    }
    assert_rect_rgba(atlas.pages[0].data(), p1_now.rect, p1_color);

    let updated = [90, 60, 240, 255];
    p1_keep.set(512, 128, updated.repeat(512 * 128));
    let p1_after = atlas.place(&p1_keep, [512.0, 128.0]).unwrap();
    assert_eq!((p1_after.page, p1_after.rect), (0, [0, 64, 512, 128]));
    assert_rect_rgba(atlas.pages[0].data(), p1_after.rect, updated);
}

#[test]
fn rest_repack_then_cross_page_move_preserves_pixels_and_data_len() {
    run_repack_then_cross_page_case(false);
    run_repack_then_cross_page_case(true);
}
