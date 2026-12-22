//! Regression tests for at-rest shelf repacking followed by cross-page compaction.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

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

#[test]
fn sync_restore_gpu_only_places_same_frame_without_bumping_generation() {
    let color = [24, 180, 96, 255];
    let px = Pixels::from_rgba_gpu_only(16, 16, color.repeat(16 * 16));
    let orig_sig = px.signature();
    let reloads = Arc::new(AtomicUsize::new(0));
    let reloads_cb = Arc::clone(&reloads);
    px.on_reload(move |target| {
        reloads_cb.fetch_add(1, Ordering::SeqCst);
        target.restore_gpu_only(16, 16, color.repeat(16 * 16));
    });

    let mut atlas1 = ImageAtlas::default();
    atlas1.set_backing(Backing::Gpu);
    let p1 = atlas1.place(&px, [16.0, 16.0]).expect("place on first atlas");
    atlas1.drain_page_uploads(p1.page, false, |_, _, _, _, _| {});
    assert!(px.rgba().is_empty(), "GPU upload releases CPU bytes");
    assert!(!px.needs_reload());
    atlas1.end_frame();
    assert!(atlas1.all_shown_current());
    let copies1 = atlas1.copies;

    let mut atlas2 = ImageAtlas::default();
    atlas2.set_backing(Backing::Gpu);
    let p2 = atlas2
        .place(&px, [16.0, 16.0])
        .expect("same-generation restore_gpu_only retries placement on same frame");
    assert_eq!(reloads.load(Ordering::SeqCst), 1);
    assert_eq!(px.signature(), orig_sig, "restore_gpu_only preserves generation");
    assert!(!px.needs_reload());
    assert!(atlas1.all_shown_current(), "first atlas slot stays valid");
    let mut uploaded2 = None;
    atlas2.drain_page_uploads(p2.page, false, |_, _, w, h, b| {
        uploaded2 = Some((w, h, [b[0], b[1], b[2], b[3]]));
    });
    assert_eq!(uploaded2, Some((16, 16, color)));
    assert!(px.rgba().is_empty(), "second atlas upload releases restored CPU bytes");
    atlas2.end_frame();

    assert_eq!(atlas1.place(&px, [16.0, 16.0]), Some(p1));
    assert_eq!(atlas1.copies, copies1, "first atlas does not recopy matching-generation slot");
    assert!(!atlas1.page_needs_upload(p1.page));
    assert_eq!(reloads.load(Ordering::SeqCst), 1);
    atlas1.end_frame();

    atlas1.invalidate();
    assert_eq!(reloads.load(Ordering::SeqCst), 2);
    assert_eq!(px.signature(), orig_sig, "invalidation restore preserves generation");
    assert!(!atlas1.all_shown_current(), "invalidated atlas slot requires re-upload");
    assert!(atlas2.all_shown_current(), "peer atlas stays valid across invalidation");
    let mut uploaded1 = None;
    atlas1.drain_page_uploads(p1.page, true, |_, _, w, h, b| {
        uploaded1 = Some((w, h, [b[0], b[1], b[2], b[3]]));
    });
    assert_eq!(uploaded1, Some((16, 16, color)));
    assert!(atlas1.all_shown_current(), "re-upload restores first atlas slot generation");
    assert!(px.rgba().is_empty(), "re-upload releases restored CPU bytes");

    let pending = Pixels::from_rgba_gpu_only(8, 8, [10, 20, 30, 255].repeat(8 * 8));
    let pending_reloads = Arc::new(AtomicUsize::new(0));
    let pending_cb = Arc::clone(&pending_reloads);
    pending.on_reload(move |_| {
        pending_cb.fetch_add(1, Ordering::SeqCst);
    });
    let pp = atlas1.place(&pending, [8.0, 8.0]).expect("place async pixels");
    atlas1.drain_page_uploads(pp.page, false, |_, _, _, _, _| {});
    assert!(pending.rgba().is_empty());
    assert!(
        atlas2.place(&pending, [8.0, 8.0]).is_none(),
        "async on_reload without restore returns None"
    );
    assert_eq!(pending_reloads.load(Ordering::SeqCst), 1);
    assert!(pending.needs_reload());
}

#[test]
fn restore_gpu_only_if_generation_ignores_stale_generation_and_wrong_state() {
    let orig = [24, 180, 96, 255];
    let replaced = [210, 40, 120, 255];
    let px = Pixels::from_rgba_gpu_only(16, 16, orig.repeat(16 * 16));
    let orig_gen = px.signature().1;

    assert!(!px.restore_gpu_only_if_generation(orig_gen, 16, 16, orig.repeat(16 * 16)));
    assert!(!px.restore_gpu_only_if_generation(0, 16, 16, orig.repeat(16 * 16)));

    let mut atlas1 = ImageAtlas::default();
    atlas1.set_backing(Backing::Gpu);
    let p1 = atlas1.place(&px, [16.0, 16.0]).expect("place original");
    atlas1.drain_page_uploads(p1.page, false, |_, _, _, _, _| {});
    assert!(px.rgba().is_empty());

    assert!(px.restore_gpu_only_if_generation(orig_gen, 16, 16, orig.repeat(16 * 16)));
    assert_eq!(px.signature().1, orig_gen);

    px.set_gpu_only(16, 16, replaced.repeat(16 * 16));
    let next_gen = px.signature().1;
    assert_ne!(next_gen, orig_gen);
    let p1_next = atlas1.place(&px, [16.0, 16.0]).expect("place replacement");
    atlas1.drain_page_uploads(p1_next.page, false, |_, _, _, _, _| {});
    assert!(px.rgba().is_empty());

    assert!(!px.restore_gpu_only_if_generation(orig_gen, 16, 16, orig.repeat(16 * 16)));
    assert_eq!(px.signature().1, next_gen);
    assert!(px.rgba().is_empty());

    assert!(!px.restore_gpu_only_if_generation(next_gen, 8, 8, replaced.repeat(8 * 8)));
    assert!(!px.restore_gpu_only_if_generation(next_gen, 0, 0, Vec::new()));
    assert!(px.rgba().is_empty());

    assert!(px.restore_gpu_only_if_generation(next_gen, 16, 16, replaced.repeat(16 * 16)));
    assert_eq!(px.signature().1, next_gen);
    assert_eq!(&px.rgba()[..4], &replaced);
}
