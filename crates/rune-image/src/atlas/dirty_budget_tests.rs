//! Unit tests for cached linear-time budgeted shelf-upload planning and `BudgetPlanScratch`
//! heap-gauge accounting.

use crate::atlas::{Backing, IMAGE_ATLAS_SIZE, ImageAtlas};
use crate::pixels::Pixels;
use crate::shelf::{PendingData, PendingWrite};

fn make_px(w: u32, h: u32, rgba: [u8; 4]) -> Pixels {
    let p = Pixels::new();
    p.set(w, h, rgba.repeat((w * h) as usize));
    p
}

fn new_gpu_page() -> (ImageAtlas, Pixels) {
    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    let anchor = make_px(IMAGE_ATLAS_SIZE, 16, [1, 1, 1, 255]);
    assert_eq!(atlas.place(&anchor, [IMAGE_ATLAS_SIZE as f32, 16.0]).unwrap().page, 0);
    atlas.pages[0].height = IMAGE_ATLAS_SIZE;
    atlas.drain_page_uploads(0, true, |_, _, _, _, _| {});
    atlas.end_frame();
    (atlas, anchor)
}

fn assert_gauge_exact(atlas: &ImageAtlas, phase: &str) {
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    if procwatch::gauges_enabled() {
        assert_eq!(
            atlas.gauge_bytes(),
            atlas.heap_bytes(),
            "rune.image.caches lease mismatch at {phase}",
        );
    }
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    let _ = (atlas, phase);
}

#[test]
fn budget_plan_caches_across_peek_ring_sequence_and_drain() {
    let (mut atlas, anchor) = new_gpu_page();

    let off_a = make_px(64, 64, [10, 0, 0, 255]);
    let off_b = make_px(64, 64, [20, 0, 0, 255]);
    let pa = atlas.place(&off_a, [64.0; 2]).unwrap();
    let pb = atlas.place(&off_b, [64.0; 2]).unwrap();
    assert_eq!((pa.page, pb.page), (0, 0));
    atlas.place(&anchor, [IMAGE_ATLAS_SIZE as f32, 16.0]).unwrap();
    atlas.end_frame();

    let vis = make_px(32, 32, [0, 200, 0, 255]);
    atlas.place(&anchor, [IMAGE_ATLAS_SIZE as f32, 16.0]).unwrap();
    let p_vis = atlas.place(&vis, [32.0; 2]).unwrap();
    assert_eq!(p_vis.page, 0);
    assert_ne!(atlas.pages[0].page_id(), 0);
    assert_ne!(atlas.pages[0].content_gen(), 0);

    let probes_before_peek = atlas.slots.probes();
    let mut peeked = Vec::new();
    assert!(atlas.peek_budgeted_pending_write_rects(0, 0, false, &mut peeked));
    assert_eq!(peeked, vec![pa.rect, p_vis.rect]);
    assert!(atlas.slots.probes() > probes_before_peek, "initial peek must evaluate plan");
    assert!(atlas.budget_scratch.cached_key.is_some());
    assert_gauge_exact(&atlas, "after peek populates scratch");

    // Exact `PageTextureRing` calls performed between `peek` and `drain`.
    let _covered = atlas.page_slots_covered_by(0, &peeked);
    let _used_rows = atlas.page_used_rows(0);
    atlas.retire_all_page_frees(0);

    let probes_before_drain = atlas.slots.probes();
    let mut budget = 0usize;
    let mut deferred_any = false;
    let mut drained = Vec::new();
    let deferred = atlas.drain_page_uploads_budgeted(
        0,
        false,
        &mut budget,
        &mut deferred_any,
        |x, y, w, h, _| drained.push([x, y, w, h]),
    );
    assert!(deferred);
    assert!(deferred_any);
    assert_eq!(
        atlas.slots.probes(),
        probes_before_drain,
        "drain must reuse cached plan with zero additional slot probes",
    );
    assert_eq!(drained, peeked);
    assert!(atlas.budget_scratch.cached_key.is_none());
    assert_gauge_exact(&atlas, "after cached drain");
}

#[test]
fn budget_plan_invalidates_on_budget_flags_and_page_mutations() {
    // 1. `(budget_remaining, deferred_uploaded_any)` changes invalidate cached plan.
    {
        let (mut atlas, anchor) = new_gpu_page();
        let off_a = make_px(64, 64, [10, 0, 0, 255]);
        let off_b = make_px(64, 64, [20, 0, 0, 255]);
        let off_c = make_px(64, 64, [30, 0, 0, 255]);
        let pa = atlas.place(&off_a, [64.0; 2]).unwrap();
        let pb = atlas.place(&off_b, [64.0; 2]).unwrap();
        let pc = atlas.place(&off_c, [64.0; 2]).unwrap();
        assert_eq!((pa.page, pb.page, pc.page), (0, 0, 0));
        atlas.place(&anchor, [IMAGE_ATLAS_SIZE as f32, 16.0]).unwrap();
        atlas.end_frame();
        atlas.place(&anchor, [IMAGE_ATLAS_SIZE as f32, 16.0]).unwrap();

        let mut peeked = Vec::new();
        assert!(atlas.peek_budgeted_pending_write_rects(0, 0, true, &mut peeked));
        assert!(peeked.is_empty());

        let probes = atlas.slots.probes();
        let (mut budget, mut deferred_any) = (0usize, false);
        let mut drained = Vec::new();
        assert!(atlas.drain_page_uploads_budgeted(
            0,
            false,
            &mut budget,
            &mut deferred_any,
            |x, y, w, h, _| drained.push([x, y, w, h]),
        ));
        assert!(atlas.slots.probes() > probes, "deferred_uploaded_any flip must replan");
        assert_eq!(drained, vec![pa.rect]);

        assert!(atlas.peek_budgeted_pending_write_rects(0, 0, true, &mut peeked));
        assert!(peeked.is_empty());

        let probes = atlas.slots.probes();
        let (mut budget, mut deferred_any) = (64 * 64 * 4, true);
        drained.clear();
        assert!(atlas.drain_page_uploads_budgeted(
            0,
            false,
            &mut budget,
            &mut deferred_any,
            |x, y, w, h, _| drained.push([x, y, w, h]),
        ));
        assert!(atlas.slots.probes() > probes, "budget_remaining change must replan");
        assert_eq!(drained, vec![pb.rect]);
        assert_eq!(budget, 0);
    }

    // 2. In-place `queue_pending` coalescing preserves `pending.len()` yet invalidates via `content_gen`.
    {
        let (mut atlas, anchor) = new_gpu_page();
        let off_a = make_px(128, 128, [10, 0, 0, 255]);
        let off_b = make_px(64, 64, [20, 0, 0, 255]);
        let pa = atlas.place(&off_a, [128.0; 2]).unwrap();
        let pb = atlas.place(&off_b, [64.0; 2]).unwrap();
        assert_eq!((pa.page, pb.page), (0, 0));
        atlas.place(&anchor, [IMAGE_ATLAS_SIZE as f32, 16.0]).unwrap();
        atlas.end_frame();
        atlas.place(&anchor, [IMAGE_ATLAS_SIZE as f32, 16.0]).unwrap();

        let budget_one_small = 64 * 64 * 4;
        let mut peeked = Vec::new();
        assert!(atlas.peek_budgeted_pending_write_rects(0, budget_one_small, true, &mut peeked));
        assert_eq!(peeked, vec![pb.rect]);

        let len_before = atlas.pages[0].pending.len();
        let gen_before = atlas.pages[0].content_gen();
        let frame_data = off_a.inner.frame.lock().unwrap().data.clone();
        atlas.pages[0].queue_pending(PendingWrite {
            x: pa.rect[0],
            y: pa.rect[1],
            w: 128,
            h: 128,
            slot_x: pa.rect[0],
            slot_y: pa.rect[1],
            slot_w: 128,
            slot_h: 128,
            level: 0,
            frame: 0,
            disjoint: false,
            data: PendingData::Frame(frame_data),
        });
        assert_eq!(atlas.pages[0].pending.len(), len_before);
        assert_ne!(atlas.pages[0].content_gen(), gen_before);

        // Coalescing moved `off_a` behind `off_b`; a stale cached plan would upload `off_a`.
        let probes = atlas.slots.probes();
        let (mut budget, mut deferred_any) = (budget_one_small, true);
        let mut drained = Vec::new();
        assert!(atlas.drain_page_uploads_budgeted(
            0,
            false,
            &mut budget,
            &mut deferred_any,
            |x, y, w, h, _| drained.push([x, y, w, h]),
        ));
        assert!(atlas.slots.probes() > probes, "coalescing queue_pending must replan");
        assert_eq!(drained, vec![pb.rect]);
    }

    // 3. Touching an unshown slot via `place` between `peek` and `drain` invalidates cached plan.
    {
        let (mut atlas, anchor) = new_gpu_page();
        let off_a = make_px(64, 64, [10, 0, 0, 255]);
        let pa = atlas.place(&off_a, [64.0; 2]).unwrap();
        atlas.place(&anchor, [IMAGE_ATLAS_SIZE as f32, 16.0]).unwrap();
        atlas.end_frame();
        atlas.place(&anchor, [IMAGE_ATLAS_SIZE as f32, 16.0]).unwrap();

        let mut peeked = Vec::new();
        assert!(atlas.peek_budgeted_pending_write_rects(0, 0, true, &mut peeked));
        assert!(peeked.is_empty());

        atlas.place(&off_a, [64.0; 2]).unwrap();
        let probes = atlas.slots.probes();
        let (mut budget, mut deferred_any) = (0usize, true);
        let mut drained = Vec::new();
        assert!(!atlas.drain_page_uploads_budgeted(
            0,
            false,
            &mut budget,
            &mut deferred_any,
            |x, y, w, h, _| drained.push([x, y, w, h]),
        ));
        assert!(atlas.slots.probes() > probes, "place between peek and drain must replan");
        assert_eq!(drained, vec![pa.rect]);
    }

    // 4. `end_frame` between `peek` and `drain` invalidates cached plan.
    {
        let (mut atlas, anchor) = new_gpu_page();
        let vis = make_px(64, 64, [0, 128, 255, 255]);
        atlas.place(&anchor, [IMAGE_ATLAS_SIZE as f32, 16.0]).unwrap();
        let p_vis = atlas.place(&vis, [64.0; 2]).unwrap();

        let mut peeked = Vec::new();
        assert!(atlas.peek_budgeted_pending_write_rects(0, 0, true, &mut peeked));
        assert_eq!(peeked, vec![p_vis.rect]);

        atlas.end_frame();
        atlas.end_frame();
        let (mut budget, mut deferred_any) = (0usize, true);
        let mut drained = Vec::new();
        assert!(atlas.drain_page_uploads_budgeted(
            0,
            false,
            &mut budget,
            &mut deferred_any,
            |x, y, w, h, _| drained.push([x, y, w, h]),
        ));
        assert!(drained.is_empty(), "end_frame must invalidate stale urgent plan");
    }
}

#[test]
fn budget_plan_preserves_per_slot_patch_order_across_deferred_full_write() {
    let (mut atlas, anchor) = new_gpu_page();
    let slot_a = make_px(256, 256, [10, 0, 0, 255]);
    let slot_b = make_px(8, 8, [0, 20, 0, 255]);

    let pa = atlas.place(&slot_a, [256.0; 2]).unwrap();
    let patched_a = [99, 88, 77, 255].repeat(256 * 256);
    slot_a.update_rects(256, 256, &patched_a, &[[0, 0, 4, 4]]);
    atlas.place(&slot_a, [256.0; 2]).unwrap();
    let pb = atlas.place(&slot_b, [8.0; 2]).unwrap();
    assert_eq!((pa.page, pb.page), (0, 0));
    atlas.place(&anchor, [IMAGE_ATLAS_SIZE as f32, 16.0]).unwrap();
    atlas.end_frame();
    atlas.place(&anchor, [IMAGE_ATLAS_SIZE as f32, 16.0]).unwrap();

    let patch_rect = [pa.rect[0], pa.rect[1], 4, 4];
    assert_eq!(atlas.pages[0].pending.len(), 3);

    // Budget fits `slot_a`'s 64-byte patch and `slot_b`'s 256-byte write, but not `slot_a`'s
    // 256 KiB full write. `slot_a`'s patch must stay deferred while `slot_b` uploads.
    let mut peeked = Vec::new();
    assert!(atlas.peek_budgeted_pending_write_rects(0, 1024, true, &mut peeked));
    assert_eq!(peeked, vec![pb.rect]);

    let (mut budget, mut deferred_any) = (1024usize, true);
    let mut drained = Vec::new();
    assert!(atlas.drain_page_uploads_budgeted(
        0,
        false,
        &mut budget,
        &mut deferred_any,
        |x, y, w, h, _| drained.push([x, y, w, h]),
    ));
    assert_eq!(drained, vec![pb.rect]);
    assert_eq!(budget, 1024 - 8 * 8 * 4);
    assert_eq!(atlas.pages[0].pending.len(), 2);

    // Follow-up forward-progress drains emit `slot_a`'s full write before its patch.
    let (mut b2, mut d2) = (0usize, false);
    drained.clear();
    assert!(atlas.drain_page_uploads_budgeted(0, false, &mut b2, &mut d2, |x, y, w, h, _| {
        drained.push([x, y, w, h]);
    }));
    assert_eq!(drained, vec![pa.rect]);

    let (mut b3, mut d3) = (0usize, false);
    drained.clear();
    assert!(!atlas.drain_page_uploads_budgeted(0, false, &mut b3, &mut d3, |x, y, w, h, _| {
        drained.push([x, y, w, h]);
    }));
    assert_eq!(drained, vec![patch_rect]);
}

fn populated_scratch_atlas() -> (ImageAtlas, Pixels, Vec<Pixels>) {
    let (mut atlas, anchor) = new_gpu_page();
    let tiles: Vec<Pixels> = (0..2).map(|i| make_px(64, 64, [i, 10, 20, 255])).collect();
    for t in &tiles {
        atlas.place(t, [64.0; 2]).unwrap();
    }
    atlas.place(&anchor, [IMAGE_ATLAS_SIZE as f32, 16.0]).unwrap();
    atlas.end_frame();
    atlas.place(&anchor, [IMAGE_ATLAS_SIZE as f32, 16.0]).unwrap();
    let mut peeked = Vec::new();
    assert!(atlas.peek_budgeted_pending_write_rects(0, 0, true, &mut peeked));
    assert!(atlas.budget_scratch.heap_bytes() > 0);
    assert_gauge_exact(&atlas, "after populating scratch");
    (atlas, anchor, tiles)
}

#[test]
fn budget_plan_scales_linearly_dedups_deferred_slots_and_tracks_gauge() {
    let (mut atlas, anchor) = new_gpu_page();
    let vis: Vec<Pixels> = (0..512).map(|i| make_px(16, 16, [(i & 0xff) as u8, 1, 2, 255])).collect();
    let unshown: Vec<Pixels> =
        (0..256).map(|i| make_px(16, 16, [(i & 0xff) as u8, 3, 4, 255])).collect();

    atlas.place(&anchor, [IMAGE_ATLAS_SIZE as f32, 16.0]).unwrap();
    for v in &vis {
        assert_eq!(atlas.place(v, [16.0; 2]).unwrap().page, 0);
    }
    for u in &unshown {
        assert_eq!(atlas.place(u, [16.0; 2]).unwrap().page, 0);
    }
    atlas.drain_page_uploads(0, true, |_, _, _, _, _| {});
    atlas.end_frame();

    // Queue 8 disjoint 2x2 patches on each of the 256 unshown slots (P = 2,048).
    let patched = [99, 88, 77, 255].repeat(16 * 16);
    let patches = [
        [0, 0, 2, 2],
        [2, 0, 2, 2],
        [4, 0, 2, 2],
        [6, 0, 2, 2],
        [8, 0, 2, 2],
        [10, 0, 2, 2],
        [12, 0, 2, 2],
        [14, 0, 2, 2],
    ];
    atlas.place(&anchor, [IMAGE_ATLAS_SIZE as f32, 16.0]).unwrap();
    for u in &unshown {
        u.update_rects(16, 16, &patched, &patches);
        atlas.place(u, [16.0; 2]).unwrap();
    }
    atlas.end_frame();

    // Next frame: 512 visible slots (with duplicates in `touched_slots`) + 64 mid-frame resized
    // slots (`deferred_this_frame`), while the 256 patched slots remain unshown.
    atlas.place(&anchor, [IMAGE_ATLAS_SIZE as f32, 16.0]).unwrap();
    for v in &vis {
        atlas.place(v, [16.0; 2]).unwrap();
    }
    for v in &vis {
        atlas.touched_slots.push((v.id, 0));
    }
    let mid: Vec<Pixels> = (0..64).map(|i| make_px(16, 16, [40, i as u8, 60, 255])).collect();
    let resized_rgba = [60, 50, 40, 255].repeat(12 * 12);
    for m in &mid {
        assert_eq!(atlas.place(m, [16.0; 2]).unwrap().page, 0);
        m.set(12, 12, resized_rgba.clone());
        assert_eq!(atlas.place(m, [12.0; 2]).unwrap().page, 0);
    }
    assert_eq!(atlas.deferred_this_frame.len(), 64);
    assert_eq!(atlas.pages[0].pending.len(), 256 * 8 + 64 * 2);

    let mut peeked = Vec::new();
    assert!(atlas.peek_budgeted_pending_write_rects(0, 0, true, &mut peeked));
    assert_eq!(peeked.len(), 64 * 2);
    assert_eq!(atlas.budget_scratch.deferred_slots.len(), 256);
    assert!(atlas.budget_scratch.heap_bytes() > 0);
    assert_gauge_exact(&atlas, "after large peek");

    let (mut budget, mut deferred_any) = (0usize, true);
    let mut drained_count = 0usize;
    assert!(atlas.drain_page_uploads_budgeted(
        0,
        false,
        &mut budget,
        &mut deferred_any,
        |_, _, _, _, _| drained_count += 1,
    ));
    assert_eq!(drained_count, 64 * 2);
    assert_eq!(atlas.pages[0].pending.len(), 256 * 8);
    assert_gauge_exact(&atlas, "after large drain");

    // Steady-state frame 2+ replans without growing `budget_scratch`.
    let steady_bytes = atlas.budget_scratch.heap_bytes();
    for _ in 0..2 {
        atlas.end_frame();
        atlas.place(&anchor, [IMAGE_ATLAS_SIZE as f32, 16.0]).unwrap();
        for v in &vis {
            atlas.place(v, [16.0; 2]).unwrap();
        }
        assert!(atlas.peek_budgeted_pending_write_rects(0, 0, true, &mut peeked));
        assert!(peeked.is_empty());
        assert_eq!(atlas.budget_scratch.deferred_slots.len(), 256);
        assert_eq!(atlas.budget_scratch.heap_bytes(), steady_bytes);
        assert_gauge_exact(&atlas, "steady-state replan");
    }

    // `trim_unused()`, `rest()`, and `clear()` each release `budget_scratch` back to 0.
    atlas.end_frame();
    atlas.trim_unused();
    assert_eq!(atlas.budget_scratch.heap_bytes(), 0);
    assert_gauge_exact(&atlas, "after trim_unused");

    let (mut rest_atlas, _rest_anchor, _rest_tiles) = populated_scratch_atlas();
    rest_atlas.rest();
    assert_eq!(rest_atlas.budget_scratch.heap_bytes(), 0);
    assert_gauge_exact(&rest_atlas, "after rest");

    let (mut clear_atlas, _clear_anchor, _clear_tiles) = populated_scratch_atlas();
    assert!(clear_atlas.clear());
    assert_eq!(clear_atlas.budget_scratch.heap_bytes(), 0);
    assert_eq!(clear_atlas.heap_bytes(), 0);
    assert_gauge_exact(&clear_atlas, "after clear");
}
