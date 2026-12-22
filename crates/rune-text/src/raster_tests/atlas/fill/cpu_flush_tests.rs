use crate::atlas::fill::cpu_flush::{CPU_FLUSH_SCRATCH, CpuFlushScratch};
use crate::atlas::fill::{COVERAGE_LCD_BGR, Fill, OutlineEpochState, Residency};
use crate::{Atlas, GlyphKey, outline};

fn test_key(id: u32) -> GlyphKey {
    GlyphKey::new(4242, 0, id, 16f32.to_bits(), 0, 0, 0, 0, 0, 0, false)
}

fn scratch_bytes() -> usize {
    CPU_FLUSH_SCRATCH.with_borrow(|s| s.as_ref().map_or(0, CpuFlushScratch::retained_bytes))
}

#[cfg(feature = "embedded-sans")]
fn read_rect(atlas: &Atlas, page: usize, rect: [u32; 4]) -> Vec<u8> {
    let [x, y, w, h] = rect;
    let data = atlas.page_data(page).expect("atlas page backing present");
    let stride = crate::ATLAS_SIZE as usize;
    let mut out = Vec::with_capacity((w * h) as usize);
    for row in 0..h {
        let start = (y + row) as usize * stride + x as usize;
        out.extend_from_slice(&data[start..start + w as usize]);
    }
    out
}

#[test]
fn flush_evicts_unbacked_records_and_keeps_non_bgr_pending() {
    outline::trim_thread_scratch(true);
    let mut atlas = Atlas::new();
    assert!(!atlas.flush_all_fills_on_cpu());
    assert!(!atlas.flush_cpu_only_fills());
    assert_eq!(scratch_bytes(), 0, "empty flush must not touch TLS scratch");

    let unbacked_bgr = Fill { record: 77, hint: 0, scale: 1.0, radius: 0.0, pen: [0.0; 2], coverage: COVERAGE_LCD_BGR };
    let unbacked_alpha = Fill { record: 77, hint: 0, scale: 1.0, radius: 0.0, pen: [0.0; 2], coverage: 0 };
    assert!(atlas.reserve(test_key(1), 12, 12, 0, 0, unbacked_bgr).is_some());
    assert!(atlas.reserve(test_key(2), 12, 12, 0, 0, unbacked_alpha).is_some());
    assert_eq!(atlas.gpu_only_count(0), 2);

    let clock0 = atlas.clock();
    assert!(!atlas.flush_cpu_only_fills(), "evicting only unbacked BGR fills returns false");
    assert!(!atlas.map.contains_key(&test_key(1)));
    assert!(matches!(atlas.map.get(&test_key(2)), Some(Residency::Pending(..))));
    assert!(atlas.clock() > clock0);
    assert_eq!(atlas.gpu_only_count(0), 1);
    assert!(atlas.has_pending_fills());

    let clock1 = atlas.clock();
    assert!(!atlas.flush_all_fills_on_cpu(), "evicting only unbacked alpha fills returns false");
    assert!(!atlas.map.contains_key(&test_key(2)));
    assert!(atlas.clock() > clock1);
    assert_eq!(atlas.gpu_only_count(0), 0);
    assert!(!atlas.has_pending_fills());
    assert_eq!(atlas.outline_epoch, OutlineEpochState::Empty);

    // Re-entrancy guard: flushing while TLS scratch is mutably borrowed falls back cleanly.
    assert!(atlas.reserve(test_key(3), 10, 10, 0, 0, unbacked_alpha).is_some());
    CPU_FLUSH_SCRATCH.with_borrow_mut(|_held| {
        assert!(!atlas.flush_all_fills_on_cpu());
    });
    assert!(!atlas.map.contains_key(&test_key(3)));
    assert!(!atlas.has_pending_fills());
    outline::trim_thread_scratch(true);
    assert_eq!(scratch_bytes(), 0);
}

#[cfg(feature = "embedded-sans")]
#[test]
fn flush_all_fills_on_cpu_matches_per_mask_fill_across_phases_and_modes() {
    use crate::{FontSmoothing, SubpixelOrder, TextStyle, TextSystem, with_dual_source_for_test};

    let sample = "Minimum agitation 0123456789 WWmm";
    let style = TextStyle::new(15.0, 400.0);

    with_dual_source_for_test(true, || {
        for (smoothing, order) in [
            (FontSmoothing::Windfoil, SubpixelOrder::Rgb),
            (FontSmoothing::WindfoilChromium, SubpixelOrder::Rgb),
            (FontSmoothing::WindfoilRgb, SubpixelOrder::Rgb),
            (FontSmoothing::WindfoilRgb, SubpixelOrder::Bgr),
        ] {
            let queue = || {
                let mut ts = TextSystem::default();
                let _ = ts.set_respect_user_font_smoothing(false);
                ts.atlas.outlines.set_support(outline::Support::MasksOnly);
                ts.set_font_smoothing(smoothing);
                let _ = ts.set_subpixel_order(order);
                let layout = ts.layout_rich(sample, &[], style, 1.0, None);
                let mut quads = Vec::new();
                for phase in [0.0f32, 0.25, 0.5, 0.75] {
                    ts.glyphs_in_lines_cached(&layout, 0..layout.len(), [phase, 18.0], 1.0, false, &mut quads);
                }
                ts
            };

            let mut batched = queue();
            let mut reference = queue();
            assert!(batched.atlas.has_pending_fills());

            let pending = reference.atlas.take_cpu_fills();
            assert!(!pending.is_empty());
            let mut bytes = Vec::new();
            for (page, fills) in pending {
                for q in fills {
                    bytes.clear();
                    outline::fill_mask(
                        &reference.atlas.outlines,
                        &q.fill,
                        [q.rect[0], q.rect[1]],
                        q.rect[2],
                        q.rect[3],
                        &mut bytes,
                    );
                    reference.atlas.write_cpu_fill(page, q.rect, &bytes);
                }
            }

            assert!(batched.atlas.flush_all_fills_on_cpu());
            assert!(!batched.atlas.flush_all_fills_on_cpu());
            assert!(!batched.atlas.has_pending_fills());
            assert_eq!(batched.atlas.gpu_only_count(0), 0);
            assert!(batched.atlas.page_needs_upload(0));
            assert!(batched.atlas.take_fills().is_empty());
            assert_eq!(
                batched.atlas.page_data(0),
                reference.atlas.page_data(0),
                "batched flush mismatch for {smoothing:?}/{order:?}",
            );
        }
    });
}

#[cfg(feature = "embedded-sans")]
#[test]
fn flush_all_fills_on_cpu_shares_rows_across_overflow_pages_and_evicts_unbacked() {
    use crate::{ATLAS_SIZE, FontSmoothing, TextStyle, TextSystem};

    let mut ts = TextSystem::default();
    let _ = ts.set_respect_user_font_smoothing(false);
    ts.atlas.outlines.set_support(outline::Support::MasksOnly);
    ts.set_font_smoothing(FontSmoothing::WindfoilChromium);
    let layout = ts.layout_rich("g", &[], TextStyle::new(16.0, 400.0), 1.0, None);
    let mut quads = Vec::new();
    ts.glyphs_in_lines_cached(&layout, 0..layout.len(), [0.0, 20.0], 1.0, false, &mut quads);
    let seed = ts
        .atlas
        .take_cpu_fills()
        .into_iter()
        .flat_map(|(_, fills)| fills)
        .find(|q| q.rect[2] >= 2 && q.rect[3] >= 1)
        .expect("expected seeded glyph fill");

    let [_, _, w, h] = seed.rect;
    let fill0 = seed.fill;
    let mut fill1 = seed.fill;
    fill1.pen[0] += 0.5;

    let g0 = ts.atlas.reserve(test_key(10), w, h, 0, 0, fill0).expect("page 0 reserve");
    assert_eq!(g0.page, 0);
    let shelf = ts.atlas.shelf(0);
    let next_y = shelf.y + shelf.h + 1;
    let rem = ATLAS_SIZE.saturating_sub(next_y + 2);
    assert!(rem > 0);
    let blocker = ts
        .atlas
        .put(ATLAS_SIZE - 4, rem, &vec![0u8; (ATLAS_SIZE - 4) as usize * rem as usize], 0, 0)
        .expect("page 0 blocker");
    assert_eq!(blocker.page, 0);

    let g1 = ts.atlas.reserve(test_key(11), w, h, 0, 0, fill1).expect("page 1 reserve");
    assert_eq!(g1.page, 1);
    assert!(ts.atlas.page_count() >= 2);

    let bad_fill = Fill { record: ts.atlas.outlines.used_len() as u32 + 16, ..fill0 };
    assert!(ts.atlas.reserve(test_key(12), w, h, 0, 0, bad_fill).is_some());

    let clock_before = ts.atlas.clock();
    assert!(ts.atlas.flush_all_fills_on_cpu());
    assert!(!ts.atlas.has_pending_fills());
    assert!(!ts.atlas.map.contains_key(&test_key(12)));
    assert!(ts.atlas.clock() > clock_before);
    assert_eq!(ts.atlas.gpu_only_count(0), 0);
    assert_eq!(ts.atlas.gpu_only_count(1), 0);
    assert!(matches!(ts.atlas.outline_epoch, OutlineEpochState::Settled { .. }));

    for (g, fill) in [(g0, fill0), (g1, fill1)] {
        let rect = [u32::from(g.x), u32::from(g.y), u32::from(g.w), u32::from(g.h)];
        let mut expected = Vec::new();
        outline::fill_mask(&ts.atlas.outlines, &fill, [rect[0], rect[1]], rect[2], rect[3], &mut expected);
        assert_eq!(read_rect(&ts.atlas, usize::from(g.page), rect), expected);
    }
}

#[cfg(feature = "embedded-sans")]
#[test]
fn cpu_flush_scratch_soft_trims_zeroes_on_rest_and_handles_reentrancy() {
    use crate::atlas::fill::cpu_flush::{SOFT_FILL_FLOOR, SOFT_GROUP_FLOOR, SOFT_MASK_BYTES, SOFT_MASK_SLOTS};
    use crate::{FontSmoothing, TextStyle, TextSystem};

    outline::trim_thread_scratch(true);
    assert_eq!(scratch_bytes(), 0);

    let mut ts = TextSystem::default();
    let _ = ts.set_respect_user_font_smoothing(false);
    ts.atlas.outlines.set_support(outline::Support::MasksOnly);
    ts.set_font_smoothing(FontSmoothing::WindfoilChromium);
    let layout = ts.layout_rich("Trim scratch 123", &[], TextStyle::new(15.0, 400.0), 1.0, None);
    let mut quads = Vec::new();
    ts.glyphs_in_lines_cached(&layout, 0..layout.len(), [0.0, 18.0], 1.0, false, &mut quads);
    assert!(ts.atlas.flush_all_fills_on_cpu());
    assert!(scratch_bytes() > 0);

    CPU_FLUSH_SCRATCH.with_borrow_mut(|slot| {
        let s = slot.get_or_insert_default();
        s.pages.reserve(4096);
        s.queued.reserve(4096);
        s.evicted.reserve(4096);
        s.masks.resize_with(32, || Vec::with_capacity(SOFT_MASK_BYTES * 4));
    });
    outline::trim_thread_scratch(false);
    CPU_FLUSH_SCRATCH.with_borrow(|slot| {
        if let Some(s) = slot.as_ref() {
            assert!(s.pages.capacity() <= SOFT_FILL_FLOOR);
            assert!(s.queued.capacity() <= SOFT_FILL_FLOOR);
            assert!(s.evicted.capacity() <= SOFT_GROUP_FLOOR);
            assert!(s.masks.len() <= SOFT_MASK_SLOTS);
            assert!(s.masks.capacity() <= SOFT_MASK_SLOTS);
            assert!(s.masks.iter().all(|m| m.capacity() <= SOFT_MASK_BYTES));
        }
    });

    // Re-entrant flush of live glyph data while TLS scratch is borrowed still succeeds.
    let layout2 = ts.layout_rich("Reentrant", &[], TextStyle::new(18.0, 400.0), 1.0, None);
    ts.glyphs_in_lines_cached(&layout2, 0..layout2.len(), [0.25, 42.0], 1.0, false, &mut quads);
    assert!(ts.atlas.has_pending_fills());
    CPU_FLUSH_SCRATCH.with_borrow_mut(|_held| {
        assert!(ts.atlas.flush_all_fills_on_cpu());
    });
    assert!(!ts.atlas.has_pending_fills());

    ts.rest();
    assert_eq!(scratch_bytes(), 0);
}
