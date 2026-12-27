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
#[test]
fn end_overlay_frame_preserves_shelf_overflow_and_standalone_past_grace_and_rest() {
    use crate::atlas::{IMAGE_ATLAS_MAX_PAGES, UNSHOWN_GRACE_FRAMES};
    use crate::{ColorGamut, Decoded, Mip, MipChain};

    let shared_page: Arc<[u8]> = Arc::from(vec![77u8; (IMAGE_ATLAS_SIZE as usize) * (IMAGE_ATLAS_SIZE as usize) * 4]);
    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);

    let mut pages_px = Vec::with_capacity(IMAGE_ATLAS_MAX_PAGES + 1);
    for _ in 0..=IMAGE_ATLAS_MAX_PAGES {
        let px = Pixels::new();
        px.set_shared(IMAGE_ATLAS_SIZE, IMAGE_ATLAS_SIZE, Arc::clone(&shared_page));
        let _ = atlas.place(&px, [IMAGE_ATLAS_SIZE as f32; 2]).expect("place shelf page");
        pages_px.push(px);
    }
    let shelf_check = &pages_px[0];
    let p_check_page = atlas.slots.get(&(shelf_check.id, 0)).expect("page-0 shelf slot").page;
    assert_eq!(p_check_page, 0);
    let overflow_px = pages_px.last().expect("overflow shelf pixel");
    let overflow_page = atlas.slots.get(&(overflow_px.id, 0)).expect("overflow slot").page;
    assert!(overflow_page >= IMAGE_ATLAS_MAX_PAGES, "expected overflow shelf page, got {overflow_page}");

    let standalone_px = Pixels::new();
    let mip0 = Mip {
        width: 520,
        height: 64,
        pixels: vec![99u8; 520 * 64 * 4].into_boxed_slice(),
    };
    standalone_px.store_mips(Arc::new(Decoded {
        mips: MipChain::from_mip0(mip0),
        blocks: None,
        motion: None,
        intrinsic: None,
        gamut: ColorGamut::Srgb,
        opaque: true,
    }));
    let p_standalone = atlas.place(&standalone_px, [520.0, 64.0]).expect("place standalone");
    assert!(atlas.pages[p_standalone.page].is_standalone_image());

    atlas.end_frame();
    let frame0 = atlas.frame;
    assert!(atlas.pages[p_check_page].shown && !atlas.pages[p_check_page].touched);
    assert!(atlas.pages[overflow_page].shown && !atlas.pages[overflow_page].touched);
    assert!(atlas.pages[p_standalone.page].shown && !atlas.pages[p_standalone.page].touched);
    assert!(atlas.all_shown_current());

    for _ in 0..=UNSHOWN_GRACE_FRAMES + 5 {
        atlas.end_overlay_frame();
    }
    assert_eq!(atlas.frame, frame0, "end_overlay_frame must not advance frame counter");
    assert!(atlas.has_slot(shelf_check, 0));
    assert!(atlas.has_slot(overflow_px, 0));
    assert!(atlas.has_slot(&standalone_px, 0));
    assert!(atlas.pages[p_check_page].shown && atlas.pages[overflow_page].shown);
    assert!(atlas.pages[p_standalone.page].shown);
    assert!(atlas.all_shown_current());

    atlas.rest();
    assert!(atlas.has_slot(shelf_check, 0), "rest() must keep settled shelf slot");
    assert!(atlas.has_slot(overflow_px, 0), "rest() must keep settled overflow shelf slot");
    assert!(atlas.has_slot(&standalone_px, 0), "rest() must keep settled standalone slot");

    // Mutating a previously shown slot must still invalidate `all_shown_current()`.
    shelf_check.set(16, 16, [200, 10, 30, 255].repeat(16 * 16));
    assert!(!atlas.all_shown_current(), "shown_slots must stay populated after end_overlay_frame()");
}

#[test]
fn end_overlay_frame_settles_new_retouched_cold_and_deduplicates_shown_and_deferred() {
    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Cpu);

    let main_px = make_px(16, 16, [10, 20, 30, 255]);
    let cold_px = make_px(16, 16, [40, 50, 60, 255]);
    let prev_mid = make_px(32, 32, [70, 80, 90, 255]);
    assert!(atlas.place(&main_px, [16.0; 2]).is_some());
    assert!(atlas.place(&cold_px, [16.0; 2]).is_some());
    atlas.end_frame();

    // Frame 1: drop `cold_px` to `Cold`, keep `main_px`, and seed `deferred_prev_frame`.
    assert!(atlas.place(&main_px, [16.0; 2]).is_some());
    assert!(atlas.place(&prev_mid, [32.0; 2]).is_some());
    prev_mid.set(24, 24, [71, 81, 91, 255].repeat(24 * 24));
    assert!(atlas.place(&prev_mid, [24.0; 2]).is_some());
    atlas.end_frame();
    assert!(!atlas.slots.get(&(cold_px.id, 0)).unwrap().exposure.is_shown());
    assert!(atlas.slots.get(&(main_px.id, 0)).unwrap().exposure.is_shown());
    assert_eq!(atlas.deferred_prev_frame.len(), 1);
    let prior_deferred = atlas.deferred_prev_frame[0];
    let frame0 = atlas.frame;

    // Overlay frame: place a brand-new slot, re-touch `cold_px`, re-touch already-shown `main_px`,
    // and mid-frame resize `mid_px` (enqueueing a duplicate key in `touched_slots` + deferred rect).
    let new_px = make_px(16, 16, [100, 110, 120, 255]);
    let mid_px = make_px(40, 40, [130, 140, 150, 255]);
    assert!(atlas.place(&new_px, [16.0; 2]).is_some());
    assert!(atlas.place(&cold_px, [16.0; 2]).is_some());
    assert!(atlas.place(&main_px, [16.0; 2]).is_some());
    let mid_old = atlas.place(&mid_px, [40.0; 2]).unwrap();
    mid_px.set(20, 20, [131, 141, 151, 255].repeat(20 * 20));
    assert!(atlas.place(&mid_px, [20.0; 2]).is_some());
    assert!(atlas.touched_slots.iter().filter(|&&k| k == (mid_px.id, 0)).count() >= 2);
    assert_eq!(atlas.deferred_this_frame.len(), 1);

    atlas.end_overlay_frame();
    assert_eq!(atlas.frame, frame0);
    assert!(atlas.touched_slots.is_empty());
    assert!(atlas.deferred_this_frame.is_empty());
    assert!(atlas.pages.iter().all(|p| !p.touched));
    assert_eq!(atlas.deferred_prev_frame.len(), 2);
    assert!(atlas.deferred_prev_frame.contains(&prior_deferred));
    assert!(atlas.deferred_prev_frame.contains(&(mid_old.page, mid_old.rect[0], mid_old.rect[1], mid_old.rect[2])));

    for px in [&main_px, &cold_px, &prev_mid, &new_px, &mid_px] {
        let key = (px.id, 0);
        assert!(atlas.slots.get(&key).unwrap().exposure.is_shown(), "slot {key:?} must be settled");
        assert_eq!(
            atlas.shown_slots.iter().filter(|&&k| k == key).count(),
            1,
            "shown_slots must contain {key:?} exactly once",
        );
    }

    // Immediate idle rest retains both previously shown and newly settled overlay slots.
    atlas.rest();
    for px in [&main_px, &cold_px, &prev_mid, &new_px, &mid_px] {
        assert!(atlas.has_slot(px, 0));
    }
    assert!(atlas.deferred_prev_frame.is_empty());

    // Subsequent full frame touching only `main_px` lets the transient overlay slots evict on rest.
    assert!(atlas.place(&main_px, [16.0; 2]).is_some());
    atlas.end_frame();
    atlas.rest();
    assert!(atlas.has_slot(&main_px, 0));
    for px in [&cold_px, &prev_mid, &new_px, &mid_px] {
        assert!(!atlas.has_slot(px, 0));
    }
}

#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png"))]
#[test]
fn end_overlay_frame_preserves_and_merges_budgeted_residency_heads() {
    use crate::atlas::UNSHOWN_GRACE_FRAMES;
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
    crate::reset_residency_for_test();
    const DEV_KEY: u64 = 0x11536_b1;
    const HEAD_BYTES: u64 = 192 * 192 * 4;
    ImageCache::set_gpu_budget(Some(GpuBudget { resident: 4 * HEAD_BYTES, volatile: 0 }));

    let cache = ImageCache::new(Arc::new(|| {}));
    let load = |rgba: [u8; 4]| {
        let png = crate::test_fixtures::encode_png_solid(192, 192, rgba);
        let img = cache.load_with_limits(png, ImageLimits::new().with_gpu_only(true).with_mips(false));
        assert_eq!(img.wait(), Ok([192, 192]));
        img
    };
    let img_main = load([20, 140, 220, 255]);
    let img_overlay = load([220, 90, 40, 255]);

    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    atlas.set_gpu_device_key(Some(DEV_KEY));
    let scope = atlas.budget_scope();

    let p_main = atlas.place(img_main.pixels(), [192.0; 2]).expect("place img_main");
    atlas.end_frame();
    crate::unpin_atlas_after_submit(atlas.atlas_id());
    let frame0 = atlas.frame;

    for _ in 0..=UNSHOWN_GRACE_FRAMES + 5 {
        atlas.end_overlay_frame();
    }
    assert_eq!(atlas.frame, frame0);
    assert!(atlas.has_slot(img_main.pixels(), 0));
    assert_eq!(crate::head_state_for_test(img_main.pixels().id), Some(HeadState::Resident));
    let (shown0, pinned0) =
        crate::residency::shown_and_pinned_sets_for_test(scope, img_main.pixels().id).expect("tracked main");
    assert_eq!((shown0.1, pinned0.1), (1, 0));
    assert!(atlas.all_shown_current());

    // Overlay touches both a new head (`img_overlay`) and the already-shown `img_main`.
    let p_overlay = atlas.place(img_overlay.pixels(), [192.0; 2]).expect("place img_overlay");
    assert!(atlas.place(img_main.pixels(), [192.0; 2]).is_some());
    atlas.end_overlay_frame();
    assert!(atlas.touched_slots.is_empty());
    assert!(atlas.touched_pages.is_empty());
    assert_eq!(atlas.shown_pages.iter().filter(|&&p| p == p_main.page).count(), 1);
    assert_eq!(atlas.shown_pages.iter().filter(|&&p| p == p_overlay.page).count(), 1);
    assert_eq!(atlas.shown_slots.iter().filter(|&&k| k == (img_main.pixels().id, 0)).count(), 1);
    assert_eq!(atlas.shown_slots.iter().filter(|&&k| k == (img_overlay.pixels().id, 0)).count(), 1);
    let (shown_m, pinned_m) =
        crate::residency::shown_and_pinned_sets_for_test(scope, img_main.pixels().id).expect("main after overlay");
    let (shown_o, pinned_o) =
        crate::residency::shown_and_pinned_sets_for_test(scope, img_overlay.pixels().id).expect("overlay after overlay");
    assert_eq!((shown_m.1, pinned_m.1), (1, 1));
    assert_eq!((shown_o.1, pinned_o.1), (1, 1));

    crate::unpin_atlas_after_submit(atlas.atlas_id());
    atlas.rest();
    assert_eq!(crate::head_state_for_test(img_main.pixels().id), Some(HeadState::Resident));
    assert_eq!(crate::head_state_for_test(img_overlay.pixels().id), Some(HeadState::Resident));
    assert!(atlas.has_slot(img_main.pixels(), 0));
    assert!(atlas.has_slot(img_overlay.pixels(), 0));
}
#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png"))]
#[test]
fn end_overlay_frame_one_head_budget_protects_shown_until_full_frame() {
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
    crate::reset_residency_for_test();
    const DEV_KEY: u64 = 0x11536_b2;
    const HEAD_BYTES: u64 = 192 * 192 * 4;
    ImageCache::set_gpu_budget(Some(GpuBudget { resident: HEAD_BYTES, volatile: 0 }));

    let cache = ImageCache::new(Arc::new(|| {}));
    let load = |rgba: [u8; 4]| {
        let png = crate::test_fixtures::encode_png_solid(192, 192, rgba);
        let img = cache.load_with_limits(png, ImageLimits::new().with_gpu_only(true).with_mips(false));
        assert_eq!(img.wait(), Ok([192, 192]));
        img
    };
    let img_main = load([10, 120, 200, 255]);
    let img_overlay = load([200, 80, 30, 255]);

    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    atlas.set_gpu_device_key(Some(DEV_KEY));

    assert!(atlas.place(img_main.pixels(), [192.0; 2]).is_some());
    atlas.end_frame();
    // Release previous frame's submit pin so only `shown_last_frame` tracks `img_main`.
    crate::unpin_atlas_after_submit(atlas.atlas_id());
    assert_eq!(crate::head_state_for_test(img_main.pixels().id), Some(HeadState::Resident));

    // Overlay frame registers `img_overlay` under a 1-head budget: `img_main` must NOT be evicted.
    assert!(atlas.place(img_overlay.pixels(), [192.0; 2]).is_some());
    atlas.end_overlay_frame();
    assert_eq!(crate::head_state_for_test(img_main.pixels().id), Some(HeadState::Resident));
    assert_eq!(crate::head_state_for_test(img_overlay.pixels().id), Some(HeadState::Resident));
    assert!(atlas.all_shown_current());

    // Visible idle `rest()` after releasing submission pins must retain BOTH shown heads (and
    // their atlas slots) under the 1-head budget until the next full frame.
    crate::unpin_atlas_after_submit(atlas.atlas_id());
    atlas.rest();
    assert_eq!(crate::head_state_for_test(img_main.pixels().id), Some(HeadState::Resident));
    assert_eq!(crate::head_state_for_test(img_overlay.pixels().id), Some(HeadState::Resident));
    assert!(atlas.has_slot(img_main.pixels(), 0));
    assert!(atlas.has_slot(img_overlay.pixels(), 0));

    // Normal full frame without `img_main` MUST still evict `img_main` to honor the 1-head budget.
    assert!(atlas.place(img_overlay.pixels(), [192.0; 2]).is_some());
    atlas.end_frame();
    assert_eq!(crate::head_state_for_test(img_main.pixels().id), None);
    assert_eq!(crate::head_state_for_test(img_overlay.pixels().id), Some(HeadState::Resident));
    crate::unpin_atlas_after_submit(atlas.atlas_id());

    // Hidden/unseen rest MUST still evict the remaining head (volatile == 0).
    atlas.rest_unseen();
    assert_eq!(crate::head_state_for_test(img_overlay.pixels().id), None);
}

#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png"))]
#[test]
fn end_overlay_frame_deduplicates_reused_budgeted_page_index_in_shown_pages() {
    use crate::{ColorGamut, Decoded, GpuBudget, ImageCache, ImageLimits, Mip, MipChain};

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
    ImageCache::set_gpu_budget(Some(GpuBudget { resident: 8 * 1024 * 1024, volatile: 0 }));

    let cache = ImageCache::new(Arc::new(|| {}));
    let png = crate::test_fixtures::encode_png_solid(192, 192, [50, 150, 210, 255]);
    let img = cache.load_with_limits(png, ImageLimits::new().with_mips(false));
    assert_eq!(img.wait(), Ok([192, 192]));

    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    let p_old = atlas.place(img.pixels(), [192.0; 2]).expect("place initial standalone");
    atlas.end_frame();
    assert_eq!(atlas.shown_pages, vec![p_old.page]);

    // Resize the standalone image during an overlay frame so `empty_page_at` resets `shown = false`
    // and `allocate_standalone_page` reuses `p_old.page` while `shown_pages` still holds it.
    let mip0 = Mip {
        width: 256,
        height: 256,
        pixels: vec![90u8; 256 * 256 * 4].into_boxed_slice(),
    };
    img.pixels().store_mips(Arc::new(Decoded {
        mips: MipChain::from_mip0(mip0),
        blocks: None,
        motion: None,
        intrinsic: None,
        gamut: ColorGamut::Srgb,
        opaque: true,
    }));
    let p_new = atlas.place(img.pixels(), [256.0; 2]).expect("place resized standalone");
    assert_eq!(p_new.page, p_old.page, "expected freed page index to be reused");
    assert!(!atlas.pages[p_new.page].shown);
    assert!(atlas.shown_pages.contains(&p_new.page));

    atlas.end_overlay_frame();
    assert_eq!(
        atlas.shown_pages.iter().filter(|&&p| p == p_new.page).count(),
        1,
        "reused page index must not be duplicated in shown_pages",
    );
}

#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png"))]
#[test]
fn end_overlay_frame_evict_and_reregister_does_not_grow_atlas_shown() {
    use crate::{GpuBudget, ImageCache, ImageLimits};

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
    const DEV_KEY: u64 = 0x11536_b3;
    const HEAD_BYTES: u64 = 192 * 192 * 4;
    ImageCache::set_gpu_budget(Some(GpuBudget { resident: HEAD_BYTES, volatile: 0 }));

    let cache = ImageCache::new(Arc::new(|| {}));
    let load = |rgba: [u8; 4]| {
        let png = crate::test_fixtures::encode_png_solid(192, 192, rgba);
        let img = cache.load_with_limits(png, ImageLimits::new().with_mips(false));
        assert_eq!(img.wait(), Ok([192, 192]));
        img
    };
    let img_a = load([30, 160, 90, 255]);
    let img_b = load([190, 50, 140, 255]);

    let mut win_a = ImageAtlas::default();
    let mut win_b = ImageAtlas::default();
    for win in [&mut win_a, &mut win_b] {
        win.set_backing(Backing::Gpu);
        win.set_gpu_device_key(Some(DEV_KEY));
    }

    assert!(win_b.place(img_a.pixels(), [192.0; 2]).is_some());
    win_b.end_frame();
    crate::unpin_atlas_after_submit(win_b.atlas_id());
    assert_eq!(crate::residency::atlas_shown_len_for_test(win_b.atlas_id()), 1);

    for iter in 0..10u32 {
        // `win_a` evicts `img_a` under the shared 1-head budget.
        assert!(win_a.place(img_b.pixels(), [192.0; 2]).is_some());
        win_a.end_frame();
        crate::unpin_atlas_after_submit(win_a.atlas_id());
        assert_eq!(crate::head_state_for_test(img_a.pixels().id), None);

        // Alternate between untouched overlay pruning (0 entries) and immediate re-registration
        // before `end_overlay_frame()` (stale key pruned before inserting fresh head).
        if iter % 2 == 0 {
            win_b.end_overlay_frame();
            assert_eq!(crate::residency::atlas_shown_len_for_test(win_b.atlas_id()), 0);
        }

        // `win_b` re-registers `img_a` during an overlay frame without a full build.
        assert!(win_b.place(img_a.pixels(), [192.0; 2]).is_some());
        win_b.end_overlay_frame();
        crate::unpin_atlas_after_submit(win_b.atlas_id());
        assert_eq!(
            crate::residency::atlas_shown_len_for_test(win_b.atlas_id()),
            1,
            "atlas_shown must not accumulate duplicate keys across evict/re-register cycles",
        );
    }
}

#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png"))]
#[test]
fn end_overlay_frame_untouched_syncs_unmanaged_pages_after_budget_reactivation() {
    use crate::{GpuBudget, ImageCache};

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

    let px = make_px(32, 32, [120, 40, 200, 255]);
    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    let placed = atlas.place(&px, [32.0; 2]).expect("place unmanaged shelf");
    atlas.end_frame();
    assert!(atlas.budget_indices_dirty);
    let expected_bytes = atlas.pages[placed.page].pixel_bytes() as u64;
    assert!(expected_bytes > 0);

    ImageCache::set_gpu_budget(Some(GpuBudget { resident: 4 * 1024 * 1024, volatile: 0 }));
    assert_eq!(ImageCache::gpu_stats().unmanaged_bytes, 0);

    atlas.end_overlay_frame();
    assert!(!atlas.budget_indices_dirty);
    assert!(!atlas.budget_pages_dirty);
    assert_eq!(ImageCache::gpu_stats().unmanaged_bytes, expected_bytes);

    atlas.end_overlay_frame();
    assert_eq!(ImageCache::gpu_stats().unmanaged_bytes, expected_bytes);
}
#[test]
fn cached_pixels_lifecycle_grace_overlay_merge_and_invalidation() {
    use crate::atlas::UNSHOWN_GRACE_FRAMES;

    let mut atlas = ImageAtlas::default();
    let px_a = make_px(16, 16, [255, 0, 0, 255]);
    let px_b = make_px(16, 16, [0, 255, 0, 255]);
    let px_drop = make_px(8, 8, [0, 0, 255, 255]);

    let sig_a = px_a.cache_signature().expect("still pixels a");
    let sig_b = px_b.cache_signature().expect("still pixels b");
    let sig_drop = px_drop.cache_signature().expect("still pixels drop");
    assert_eq!(sig_a.0, px_a.id());

    let placed_a = atlas.place(&px_a, [16.0, 16.0]).expect("place a");
    atlas.note_cached_pixels(&[(px_a.clone(), sig_a.1), (px_drop.clone(), sig_drop.1)]);
    atlas.end_frame();
    assert!(atlas.all_shown_current());
    assert!(atlas.try_refresh_shown_in_place().is_some());

    // Elided frames only call `note_cached_pixels`; refreshing `last_frame` keeps `px_a`'s slot
    // resident past `UNSHOWN_GRACE_FRAMES` without re-touching `shown_slots`.
    for _ in 0..=UNSHOWN_GRACE_FRAMES + 5 {
        atlas.note_cached_pixels(&[(px_a.clone(), sig_a.1)]);
        atlas.end_frame();
    }
    assert!(atlas.has_slot(&px_a, 0), "note_cached_pixels must keep slot resident past grace");
    assert_eq!(atlas.slots.get(&(px_a.id, 0)).expect("slot a").page, placed_a.page);
    assert!(atlas.shown_slots.is_empty(), "elided frame must not add to shown_slots");
    assert!(atlas.all_shown_current());

    // Overlay frame with empty `touched_cached` leaves `shown_cached` intact; overlay frame noting
    // `px_b` merges `px_b` (deduplicated by id) without dropping `px_a`.
    atlas.end_overlay_frame();
    assert_eq!(atlas.shown_cached.len(), 1);
    atlas.note_cached_pixels(&[(px_b.clone(), sig_b.1), (px_b.clone(), sig_b.1)]);
    atlas.end_overlay_frame();
    assert!(atlas.touched_cached.is_empty());
    assert_eq!(atlas.shown_cached.len(), 2);
    assert!(atlas.all_shown_current());

    // Mutating `px_a` invalidates both `all_shown_current` and `try_refresh_shown_in_place`.
    px_a.set(16, 16, [0, 0, 255, 255].repeat(16 * 16));
    assert!(!atlas.all_shown_current());
    assert_eq!(atlas.try_refresh_shown_in_place(), None);

    // Resync with updated generation, add `px_drop`, drop `px_drop`, and verify `rest()` prunes
    // the dead weak entry while retaining live `px_a` so subsequent mutations still invalidate.
    let sig_a2 = px_a.cache_signature().expect("still a2");
    assert_ne!(sig_a2.1, sig_a.1);
    atlas.note_cached_pixels(&[(px_a.clone(), sig_a2.1), (px_drop.clone(), sig_drop.1)]);
    atlas.end_frame();
    drop(px_drop);
    assert!(atlas.all_shown_current());
    atlas.rest();
    assert_eq!(atlas.shown_cached.len(), 1, "rest() drops dead weak cached_pixels entries");
    assert!(atlas.all_shown_current());
    px_a.set(16, 16, [255, 255, 0, 255].repeat(16 * 16));
    assert!(!atlas.all_shown_current(), "rest() preserves live shown_cached change detection");

    // `clear()` resets both `shown_cached` and `touched_cached`.
    atlas.note_cached_pixels(&[(px_b.clone(), sig_b.1)]);
    atlas.clear();
    assert!(atlas.shown_cached.is_empty());
    assert!(atlas.touched_cached.is_empty());
    assert!(atlas.all_shown_current());

    // Animated image reports `cache_signature() == None`; replacing it with still RGBA resets it.
    #[cfg(all(feature = "gif", feature = "animated", not(all(target_arch = "wasm32", target_os = "unknown"))))]
    {
        let cache = crate::ImageCache::new(Arc::new(|| {}));
        let gif = crate::test_fixtures::encode_gif_solid_frames(
            4,
            4,
            &[([255, 0, 0, 255], 100), ([0, 0, 255, 255], 100)],
            true,
        );
        let anim = cache.load(gif);
        assert_eq!(anim.wait(), Ok([4, 4]));
        let anim_px = anim.pixels().clone();
        assert_eq!(anim_px.cache_signature(), None);
        atlas.note_cached_pixels(&[(anim_px.clone(), 1)]);
        atlas.end_frame();
        assert!(!atlas.all_shown_current(), "animated pixel in shown_cached must force rebuild");
        assert_eq!(atlas.try_refresh_shown_in_place(), None);
        anim_px.set(2, 2, [255, 255, 255, 255].repeat(4));
        assert!(anim_px.cache_signature().is_some(), "still set() clears animated flag");
    }
}
#[test]
fn cached_pixels_unbudgeted_rest_unseen_preserves_live_and_indexes_over_16() {
    let mut atlas = ImageAtlas::default();
    let live_px = make_px(8, 8, [255, 0, 0, 255]);
    let drop_px = make_px(8, 8, [0, 255, 0, 255]);
    let untouched_px = make_px(8, 8, [0, 0, 255, 255]);

    let sig_live = live_px.cache_signature().expect("live");
    let sig_drop = drop_px.cache_signature().expect("drop");
    let sig_untouched = untouched_px.cache_signature().expect("untouched");

    let _ = atlas.place(&live_px, [8.0, 8.0]).expect("place live");
    atlas.note_cached_pixels(&[(live_px.clone(), sig_live.1), (drop_px.clone(), sig_drop.1)]);
    atlas.end_frame();
    // Queue an uncommitted `touched_cached` entry and drop `drop_px` before unbudgeted `rest_unseen`.
    atlas.note_cached_pixels(&[(untouched_px.clone(), sig_untouched.1)]);
    drop(drop_px);
    atlas.rest_unseen();

    assert!(atlas.touched_cached.is_empty(), "rest_unseen clears touched_cached");
    assert!(atlas.touched_cached_index.is_empty(), "rest_unseen clears touched_cached_index");
    assert_eq!(atlas.shown_cached.len(), 1, "rest_unseen drops dead weak entry and keeps live entry");
    assert!(atlas.all_shown_current());

    // Mutating `live_px` while hidden must still wake `all_shown_current() == false`.
    live_px.set(8, 8, [0, 0, 0, 255].repeat(64));
    assert!(!atlas.all_shown_current(), "live cached pixel mutation after rest_unseen must invalidate");

    // Verify lazy hash index (> 16 distinct cached pixels) deduplicates and keeps min generation.
    let many: Vec<Pixels> = (0..40).map(|i| make_px(4, 4, [i as u8, 10, 20, 255])).collect();
    let entries: Vec<(Pixels, u64)> = many.iter().map(|p| (p.clone(), p.cache_signature().unwrap().1)).collect();
    atlas.note_cached_pixels(&entries);
    // Re-note a few with higher generation and one with lower generation (0).
    let mut dupes = vec![(many[0].clone(), 99), (many[20].clone(), 99), (many[35].clone(), 0)];
    dupes.push((many[39].clone(), 5));
    atlas.note_cached_pixels(&dupes);
    assert_eq!(atlas.touched_cached.len(), 40);
    assert_eq!(atlas.touched_cached_index.len(), 40);
    assert_eq!(atlas.touched_cached[0].1, entries[0].1);
    assert_eq!(atlas.touched_cached[20].1, entries[20].1);
    assert_eq!(atlas.touched_cached[35].1, 0);
    atlas.end_frame();
    assert!(atlas.touched_cached.is_empty());
    assert!(atlas.touched_cached_index.is_empty());
    assert_eq!(atlas.shown_cached.len(), 40);
    assert!(!atlas.all_shown_current(), "min generation 0 on entry 35 forces rebuild");
}

#[test]
fn clear_defer_reloads_and_quiet_rest_defer_gpu_only_reload_until_placed() {
    let color = [20, 90, 180, 255];
    let px = Pixels::from_rgba_gpu_only(32, 32, color.repeat(32 * 32));
    let reloads = Arc::new(AtomicUsize::new(0));
    let reloads_cb = Arc::clone(&reloads);
    px.on_reload(move |_| {
        reloads_cb.fetch_add(1, Ordering::SeqCst);
    });

    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);

    // 1. clear_defer_reloads (used by RuntimeCore::drop_images) defers reload until next place.
    let p = atlas.place(&px, [32.0, 32.0]).expect("place");
    atlas.drain_page_uploads(p.page, false, |_, _, _, _, _| {});
    atlas.end_frame();
    assert!(px.with_rgba(|_, _, _| ()).is_none());
    assert!(atlas.clear_defer_reloads());
    assert_eq!(reloads.load(Ordering::SeqCst), 0);
    assert!(!px.needs_reload());
    assert!(atlas.place(&px, [32.0, 32.0]).is_none());
    assert_eq!(reloads.load(Ordering::SeqCst), 1);
    assert!(px.needs_reload());

    // 2. Unbudgeted rest_unseen likewise defers reload until next place.
    px.set_gpu_only(32, 32, color.repeat(32 * 32));
    let p = atlas.place(&px, [32.0, 32.0]).expect("place after resupply");
    atlas.drain_page_uploads(p.page, false, |_, _, _, _, _| {});
    atlas.end_frame();
    atlas.rest_unseen();
    assert!(!atlas.has_slot(&px, 0));
    assert_eq!(reloads.load(Ordering::SeqCst), 1);
    assert!(!px.needs_reload());
    assert!(atlas.place(&px, [32.0, 32.0]).is_none());
    assert_eq!(reloads.load(Ordering::SeqCst), 2);

    // 3. Quiet idle rest evicts an unshown (cold) slot without eagerly requesting a reload.
    px.set_gpu_only(32, 32, color.repeat(32 * 32));
    let p = atlas.place(&px, [32.0, 32.0]).expect("place before quiet rest");
    atlas.drain_page_uploads(p.page, false, |_, _, _, _, _| {});
    atlas.end_frame();
    atlas.end_frame();
    let _ = atlas.rest_with_moves_pinned_quiet(|_, _| false);
    assert!(!atlas.has_slot(&px, 0));
    assert_eq!(reloads.load(Ordering::SeqCst), 2);
    assert!(!px.needs_reload());
    assert!(atlas.place(&px, [32.0, 32.0]).is_none());
    assert_eq!(reloads.load(Ordering::SeqCst), 3);
}

#[test]
fn staggered_gpu_only_reloads_on_full_upload_page_do_not_livelock() {
    let color_a = [10, 20, 30, 255];
    let color_b = [40, 50, 60, 255];
    let a = Pixels::from_rgba_gpu_only(32, 32, color_a.repeat(32 * 32));
    let b = Pixels::from_rgba_gpu_only(32, 32, color_b.repeat(32 * 32));
    let reloads_a = Arc::new(AtomicUsize::new(0));
    let reloads_b = Arc::new(AtomicUsize::new(0));
    let ra = Arc::clone(&reloads_a);
    let rb = Arc::clone(&reloads_b);
    a.on_reload(move |_| { ra.fetch_add(1, Ordering::SeqCst); });
    b.on_reload(move |_| { rb.fetch_add(1, Ordering::SeqCst); });

    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    let pa = atlas.place(&a, [32.0, 32.0]).expect("place a");
    let pb = atlas.place(&b, [32.0, 32.0]).expect("place b");
    assert_eq!(pa.page, pb.page);
    atlas.drain_page_uploads(pa.page, false, |_, _, _, _, _| {});
    atlas.end_frame();
    assert!(a.with_rgba(|_, _, _| ()).is_none());
    assert!(b.with_rgba(|_, _, _| ()).is_none());

    // Force a full-page re-upload (as after at-rest shelf shrink/compaction or invalidation).
    atlas.invalidate();
    assert_eq!(reloads_a.load(Ordering::SeqCst), 1);
    assert_eq!(reloads_b.load(Ordering::SeqCst), 1);

    // Only `a` arrives on the first frame while `b` is still in flight on a worker thread.
    a.restore_gpu_only(32, 32, color_a.repeat(32 * 32));
    atlas.drain_page_uploads(pa.page, false, |_, _, _, _, _| {});
    assert!(atlas.pages[pa.page].full_upload);
    assert!(a.with_rgba(|_, _, _| ()).is_some(), "keep CPU bytes until full-page upload finishes");
    assert_eq!(reloads_a.load(Ordering::SeqCst), 1);
    assert_eq!(reloads_b.load(Ordering::SeqCst), 1);

    // When `b` arrives on a later frame, both finish uploading once and release CPU bytes cleanly.
    b.restore_gpu_only(32, 32, color_b.repeat(32 * 32));
    atlas.drain_page_uploads(pa.page, false, |_, _, _, _, _| {});
    assert!(!atlas.pages[pa.page].full_upload);
    assert!(a.with_rgba(|_, _, _| ()).is_none());
    assert!(b.with_rgba(|_, _, _| ()).is_none());
    assert_eq!(reloads_a.load(Ordering::SeqCst), 1);
    assert_eq!(reloads_b.load(Ordering::SeqCst), 1);
    assert!(atlas.all_shown_current());
}
