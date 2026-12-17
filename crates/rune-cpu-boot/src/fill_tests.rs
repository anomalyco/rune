use super::super::raster::Spawn;
use super::{FillScratch, attach_text, fill_with, fill_with_scratch};
use rune_text::FontSmoothing;
use rune_text::TextSystem;
use rune_core::tok::TextStyle;

fn queue_text(text: &mut TextSystem, sample: &str, size: f32) {
    text.begin_frame();
    let style = TextStyle::new(size, 400.0);
    let layout = text.layout_rich(sample, &[], style, 1.0, None);
    let mut quads = Vec::new();
    text.glyphs_for_layout(&layout, 1.0, [0.0, 0.0], true, &mut quads);
}

#[test]
fn fill_scratch_reuses_buffers_matches_fresh_and_releases_on_trim_and_rest() {
    let mut text_reused = TextSystem::default();
    text_reused.set_font_smoothing(FontSmoothing::WindfoilChromium);
    attach_text(&mut text_reused.atlas);

    let mut text_fresh = TextSystem::default();
    text_fresh.set_font_smoothing(FontSmoothing::WindfoilChromium);
    attach_text(&mut text_fresh.atlas);

    let mut scratch = FillScratch::default();
    assert_eq!(scratch.retained_bytes(), 0);

    // Empty batch early-outs with zero allocations.
    let empty = fill_with_scratch(&mut text_reused.atlas, &|n| Spawn(n.min(2)), &mut scratch);
    assert_eq!(empty.masks, 0);
    assert_eq!(scratch.retained_bytes(), 0);

    // Batch 1 (burst): large set of glyphs populates FillScratch.
    let burst = "ABCDEFGHIJKLMNOPQRSTUVWXYZ abcdefghijklmnopqrstuvwxyz 0123456789 !@#$%^&*()";
    queue_text(&mut text_reused, burst, 16.0);
    queue_text(&mut text_fresh, burst, 16.0);
    let r1 = fill_with_scratch(&mut text_reused.atlas, &|n| Spawn(n.min(2)), &mut scratch);
    let f1 = fill_with(&mut text_fresh.atlas, &|n| Spawn(n.min(2)));
    assert!(r1.masks > 0);
    assert_eq!((r1.masks, r1.texels), (f1.masks, f1.texels));
    assert_eq!(
        text_reused.atlas.page_data(0),
        text_fresh.atlas.page_data(0)
    );
    let burst_bytes = scratch.retained_bytes();
    assert!(burst_bytes > 0);

    // Close burst trim window.
    scratch.trim_unused();
    assert!(scratch.retained_bytes() > 0);

    // Batch 2 (small): distinct glyphs reuse warm scratch and produce bit-exact atlas bytes.
    let small = "Hi";
    queue_text(&mut text_reused, small, 24.0);
    queue_text(&mut text_fresh, small, 24.0);
    let r2 = fill_with_scratch(&mut text_reused.atlas, &|n| Spawn(n.min(2)), &mut scratch);
    let f2 = fill_with(&mut text_fresh.atlas, &|n| Spawn(n.min(2)));
    assert!(r2.masks > 0);
    assert_eq!((r2.masks, r2.texels), (f2.masks, f2.texels));
    assert_eq!(
        text_reused.atlas.page_data(0),
        text_fresh.atlas.page_data(0)
    );

    // Active trim shrinks burst slack via 2× hysteresis while remaining warm.
    scratch.trim_unused();
    let shrunk_bytes = scratch.retained_bytes();
    assert!(
        shrunk_bytes < burst_bytes,
        "2× hysteresis must shrink burst FillScratch slack"
    );

    // Second active trim with no fills since releases all retained buffers.
    scratch.trim_unused();
    assert_eq!(scratch.retained_bytes(), 0);

    // Rest release_all drops active buffers immediately to zero bytes.
    queue_text(&mut text_reused, "Rest", 20.0);
    let r3 = fill_with_scratch(&mut text_reused.atlas, &|n| Spawn(n.min(2)), &mut scratch);
    assert!(r3.masks > 0);
    assert!(scratch.retained_bytes() > 0);
    scratch.release_all();
    assert_eq!(scratch.retained_bytes(), 0);
}

#[test]
fn group_state_resets_to_pending_on_clear_and_skips_unready_groups() {
    use super::super::raster::Exec;
    use super::GroupState;

    struct NoopExec;
    impl Exec for NoopExec {
        fn threads(&self) -> usize {
            1
        }
        fn run(&self, _job: &(dyn Fn() + Sync)) {}
    }

    let mut text = TextSystem::default();
    text.set_font_smoothing(FontSmoothing::WindfoilChromium);
    attach_text(&mut text.atlas);
    let mut scratch = FillScratch::default();

    // First fill populates `done` slots and transitions them to Ready.
    queue_text(&mut text, "Ready", 16.0);
    let r1 = fill_with_scratch(&mut text.atlas, &|_| Spawn(1), &mut scratch);
    assert!(r1.masks > 0);
    assert!(
        scratch
            .done
            .iter()
            .any(|s| s.lock().unwrap().state == GroupState::Ready)
    );

    // clear() resets every retained slot back to Pending.
    scratch.clear();
    assert!(
        scratch
            .done
            .iter()
            .all(|s| s.lock().unwrap().state == GroupState::Pending)
    );

    // If a worker fails to run/complete (leaving slots Pending), write_cpu_fill is skipped cleanly
    // without panicking on empty/truncated masks.
    queue_text(&mut text, "Skipped", 16.0);
    let _ = fill_with_scratch(&mut text.atlas, &|_| NoopExec, &mut scratch);
    assert!(
        scratch
            .done
            .iter()
            .all(|s| s.lock().unwrap().state == GroupState::Pending)
    );
}

#[test]
fn parallel_bgr_windfoil_rgb_fill_masks_matches_sync_and_swaps_rgb() {
    use rune_text::{ATLAS_SIZE, GlyphQuad, SubpixelOrder, outline, with_dual_source_for_test};

    with_dual_source_for_test(true, || {
        let sample = "ABCDEFGHIJKLMNOPQRSTUVWXYZ abcdefghijklmnopqrstuvwxyz 0123456789";
        let style = TextStyle::new(15.0, 400.0);

        let emit = |text: &mut TextSystem| -> Vec<GlyphQuad> {
            text.begin_frame();
            let layout = text.layout_rich(sample, &[], style, 1.0, None);
            let mut quads = Vec::new();
            text.glyphs_for_layout(&layout, 1.0, [0.0, 0.0], false, &mut quads);
            quads
        };

        let read_lcd = |text: &TextSystem, quad: &GlyphQuad| -> Vec<u8> {
            let page = quad.atlas_page();
            let [ux, uy] = quad.atlas_uv();
            let w = quad.rect[2].round() as u32 * 3;
            let h = quad.rect[3].round() as u32;
            let data = text.atlas.page_data(page).expect("atlas page present");
            let stride = ATLAS_SIZE as usize;
            let mut out = Vec::with_capacity((w * h) as usize);
            for row in 0..h {
                let start = (uy as u32 + row) as usize * stride + ux as usize;
                out.extend_from_slice(&data[start..start + w as usize]);
            }
            out
        };

        let mut bgr_parallel = TextSystem::default();
        let _c1 = bgr_parallel.set_respect_user_font_smoothing(false);
        attach_text(&mut bgr_parallel.atlas);
        bgr_parallel.set_font_smoothing(FontSmoothing::WindfoilRgb);
        assert!(bgr_parallel.set_subpixel_order(SubpixelOrder::Bgr));
        assert_eq!(bgr_parallel.smoothing, FontSmoothing::WindfoilRgb);
        assert!(bgr_parallel.atlas.lcd);

        let mut bgr_sync = TextSystem::default();
        let _c2 = bgr_sync.set_respect_user_font_smoothing(false);
        bgr_sync.atlas.outlines.set_support(outline::Support::Drawn);
        bgr_sync.set_font_smoothing(FontSmoothing::WindfoilRgb);
        assert!(bgr_sync.set_subpixel_order(SubpixelOrder::Bgr));

        let mut rgb_parallel = TextSystem::default();
        let _c3 = rgb_parallel.set_respect_user_font_smoothing(false);
        attach_text(&mut rgb_parallel.atlas);
        rgb_parallel.set_font_smoothing(FontSmoothing::WindfoilRgb);

        let q_par = emit(&mut bgr_parallel);
        let q_sync = emit(&mut bgr_sync);
        let q_rgb = emit(&mut rgb_parallel);
        assert!(!q_par.is_empty());
        assert_eq!(q_par.len(), q_sync.len());
        assert_eq!(q_par.len(), q_rgb.len());

        assert!(bgr_parallel.atlas.has_pending_fills(), "MasksOnly BGR must queue parallel fills");
        assert!(!bgr_sync.atlas.has_pending_fills(), "Drawn BGR fills synchronously");
        assert!(rgb_parallel.atlas.has_pending_fills(), "MasksOnly RGB queues parallel fills");

        let mut scratch = FillScratch::default();
        let rep_bgr = fill_with_scratch(&mut bgr_parallel.atlas, &|n| Spawn(n.min(4)), &mut scratch);
        let rep_rgb = fill_with(&mut rgb_parallel.atlas, &|n| Spawn(n.min(4)));
        assert!(rep_bgr.masks > 0);
        assert_eq!((rep_bgr.masks, rep_bgr.texels), (rep_rgb.masks, rep_rgb.texels));
        assert!(!bgr_parallel.atlas.has_pending_fills());

        let mut saw_asymmetric = false;
        for ((pq, sq), rq) in q_par.iter().zip(&q_sync).zip(&q_rgb) {
            assert!(pq.lcd && sq.lcd && rq.lcd);
            assert_eq!(pq.rect, sq.rect);
            let par_bytes = read_lcd(&bgr_parallel, pq);
            let sync_bytes = read_lcd(&bgr_sync, sq);
            let rgb_bytes = read_lcd(&rgb_parallel, rq);
            assert_eq!(par_bytes, sync_bytes, "parallel BGR fill_masks must match sync BGR bit-for-bit");
            for (b_px, r_px) in par_bytes.as_chunks::<3>().0.iter().zip(rgb_bytes.as_chunks::<3>().0) {
                assert_eq!(b_px[0], r_px[2]);
                assert_eq!(b_px[1], r_px[1]);
                assert_eq!(b_px[2], r_px[0]);
                if r_px[0] != r_px[2] {
                    saw_asymmetric = true;
                }
            }
        }
        assert!(saw_asymmetric, "expected asymmetric LCD subpixel coverage");
    });
}

#[test]
fn cpu_fill_and_flush_never_fabricate_zero_masks_for_dropped_outline_records() {
    use rune_text::{OutlineBacking, SubpixelOrder, with_dual_source_for_test};

    // 1. Alpha/RGB Windfoil fills targeting outline records below texel_base stay Pending for GPU
    //    FillPass instead of being stepped to Uploaded with all-zero bytes.
    let mut text = TextSystem::default();
    let _c1 = text.set_respect_user_font_smoothing(false);
    text.set_font_smoothing(FontSmoothing::WindfoilChromium);
    attach_text(&mut text.atlas);

    let style = TextStyle::new(14.0, 400.0);
    let sample = "General Worktree";
    let layout = text.layout_rich(sample, &[], style, 1.25, None);
    let mut quads = Vec::new();
    text.begin_frame();
    text.glyphs_for_layout(&layout, 1.25, [0.0, 0.0], true, &mut quads);
    assert!(fill_with(&mut text.atlas, &|_| Spawn(1)).masks > 0);

    // Verify has_cpu_record bounds both record and hint strictly by logical `used_len()`
    // (rejecting zero-filled row padding in `Cpu` backing).
    let used = text.atlas.outlines.used_len() as u32;
    assert!(used > 1);
    assert!(text.atlas.outlines.has_cpu_record(1, 0));
    assert!(!text.atlas.outlines.has_cpu_record(used, 0), "padding past used_len must be rejected");
    assert!(!text.atlas.outlines.has_cpu_record(1, used.saturating_sub(2)), "hint extending past used_len must be rejected");

    // Drop CPU outline texels (texel_base = used) as if GPU upload drained them.
    text.atlas.outlines.set_backing(OutlineBacking::Gpu);
    text.atlas.outlines.drain_dirty_rects(|_, _, _, _, _| {});
    assert!(!text.atlas.outlines.has_full_cpu_texels());

    // Queue new subpx bins referencing those already-dropped outline records.
    quads.clear();
    text.begin_frame();
    for x in [0.25f32, 0.5, 0.75] {
        text.glyphs_for_layout(&layout, 1.25, [x, 0.0], true, &mut quads);
    }
    assert!(text.atlas.has_pending_fills());

    assert!(
        text.atlas.take_cpu_fills().is_empty(),
        "take_cpu_fills must skip fills whose outline records were dropped from CPU texels",
    );
    assert!(text.atlas.has_pending_fills(), "skipped fills must stay Pending");
    assert_eq!(fill_with(&mut text.atlas, &|_| Spawn(1)).masks, 0);
    assert!(text.atlas.has_pending_fills(), "fill_masks must leave dropped records Pending");

    let gpu_fills = text.atlas.take_fills();
    assert!(!gpu_fills.is_empty(), "GPU FillPass must still receive deferred Pending fills");
    assert!(!text.atlas.has_pending_fills());

    // 2. BGR CPU-only fills whose outline records were dropped must never flush zeros or panic.
    with_dual_source_for_test(true, || {
        let mut bgr = TextSystem::default();
        let _c2 = bgr.set_respect_user_font_smoothing(false);
        attach_text(&mut bgr.atlas);
        bgr.set_font_smoothing(FontSmoothing::WindfoilRgb);
        assert!(bgr.set_subpixel_order(SubpixelOrder::Bgr));
        let bgr_layout = bgr.layout_rich(sample, &[], style, 1.25, None);
        let mut bgr_quads = Vec::new();
        bgr.begin_frame();
        bgr.glyphs_for_layout(&bgr_layout, 1.25, [0.0, 0.0], true, &mut bgr_quads);
        assert!(fill_with(&mut bgr.atlas, &|_| Spawn(1)).masks > 0);

        bgr.atlas.outlines.set_backing(OutlineBacking::Gpu);
        bgr.atlas.outlines.drain_dirty_rects(|_, _, _, _, _| {});
        assert!(!bgr.atlas.outlines.has_full_cpu_texels());

        bgr_quads.clear();
        bgr.begin_frame();
        for x in [0.25f32, 0.5, 0.75] {
            bgr.glyphs_for_layout(&bgr_layout, 1.25, [x, 0.0], true, &mut bgr_quads);
        }
        assert!(bgr.atlas.has_pending_fills());
        let clock_before = bgr.atlas.clock();
        assert!(
            !bgr.atlas.flush_cpu_only_fills(),
            "flush_cpu_only_fills must not write all-zero BGR masks when CPU outlines are absent",
        );
        assert!(
            !bgr.atlas.has_pending_fills(),
            "unbacked CPU-only BGR fills must be evicted instead of blocking compaction forever",
        );
        assert!(
            bgr.atlas.clock() > clock_before,
            "evicting unbacked BGR fills must bump atlas clock so the next frame re-extracts them",
        );
        assert!(
            bgr.atlas.take_fills().is_empty(),
            "GPU FillPass must not receive CPU-only BGR fills",
        );
    });
}

#[test]
fn fill_scratch_row_groups_retains_steady_batches_and_trims() {
    let sample = "The quick brown fox jumps over the lazy dog 0123456789";
    let queue_phases = |text: &mut TextSystem, s: &str, size: f32| {
        text.begin_frame();
        let layout = text.layout_rich(s, &[], TextStyle::new(size, 400.0), 1.0, None);
        let mut quads = Vec::new();
        for phase in [0.0f32, 0.25, 0.5] {
            text.glyphs_for_layout(&layout, 1.0, [phase, 0.0], true, &mut quads);
        }
    };

    let mut t1 = TextSystem::default();
    let _ = t1.set_respect_user_font_smoothing(false);
    t1.set_font_smoothing(FontSmoothing::WindfoilChromium);
    attach_text(&mut t1.atlas);
    queue_phases(&mut t1, sample, 15.0);

    let mut scratch = FillScratch::default();
    let r1 = fill_with_scratch(&mut t1.atlas, &|_| Spawn(1), &mut scratch);
    assert!(r1.masks > 0);
    assert!(!scratch.groups.is_empty());
    let steady_group_bytes = scratch.groups.retained_bytes();
    let steady_total_bytes = scratch.retained_bytes();
    assert!(steady_group_bytes > 0);

    // Repeat identical steady batch: CSR row-group scratch does not reallocate.
    let mut t2 = TextSystem::default();
    let _ = t2.set_respect_user_font_smoothing(false);
    t2.set_font_smoothing(FontSmoothing::WindfoilChromium);
    attach_text(&mut t2.atlas);
    queue_phases(&mut t2, sample, 15.0);
    let r2 = fill_with_scratch(&mut t2.atlas, &|_| Spawn(1), &mut scratch);
    assert_eq!((r2.masks, r2.texels), (r1.masks, r1.texels));
    assert_eq!(scratch.groups.retained_bytes(), steady_group_bytes);
    assert_eq!(scratch.retained_bytes(), steady_total_bytes);

    // clear() empties groups while keeping warm allocations.
    scratch.clear();
    assert!(scratch.groups.is_empty());
    assert_eq!(scratch.groups.retained_bytes(), steady_group_bytes);

    // Closing the steady window keeps buffers warm; a tiny next batch shrinks via 2× hysteresis.
    scratch.trim_unused();
    assert!(scratch.groups.retained_bytes() > 0);

    let mut t3 = TextSystem::default();
    let _ = t3.set_respect_user_font_smoothing(false);
    t3.set_font_smoothing(FontSmoothing::WindfoilChromium);
    attach_text(&mut t3.atlas);
    queue_text(&mut t3, "a", 14.0);
    assert!(fill_with_scratch(&mut t3.atlas, &|_| Spawn(1), &mut scratch).masks > 0);
    scratch.trim_unused();
    assert!(scratch.groups.retained_bytes() < steady_group_bytes);

    // release_all() drops row-group and fill scratch buffers to exact 0 B.
    scratch.release_all();
    assert_eq!(scratch.groups.retained_bytes(), 0);
    assert_eq!(scratch.retained_bytes(), 0);
}
