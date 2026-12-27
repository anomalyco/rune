//! Regression tests verifying slot-level GPU mask eviction paths advance per-page eviction
//! generations and `resets` (without advancing `page_clock`) and reclaim `Shelf::packed_texels`.

use super::*;
use fill::{COVERAGE_LCD_BGR, Fill};

fn glyph_key(id: u32) -> GlyphKey {
    GlyphKey::new(7, 0, id, 16f32.to_bits(), 0, 0, 0, 0, 0, 0, false)
}

fn fill(record: u32, coverage: u32) -> Fill {
    Fill {
        record,
        hint: 0,
        scale: 1.0,
        radius: 0.0,
        pen: [0.0; 2],
        coverage,
    }
}

#[test]
fn rows_uploaded_and_evict_pending_fills_advance_page_gen_and_resets() {
    let mut atlas = Atlas::new();
    // Place one GPU mask on page 0 and force a second GPU mask onto overflow page 1.
    let g0 = atlas.reserve(glyph_key(1), 24, 24, 0, 0, fill(1, 0)).expect("page 0 reserve");
    assert_eq!(g0.page, 0);
    let blocker = atlas
        .put(2040, 2010, &vec![3u8; 2040 * 2010], 0, 0)
        .expect("fill remaining page 0");
    assert_eq!(blocker.page, 0);
    let g1 = atlas.reserve(glyph_key(2), 20, 20, 0, 0, fill(2, 0)).expect("page 1 reserve");
    assert_eq!(g1.page, 1);
    assert_eq!(atlas.page_count(), 2);

    // Drain fills and promote both entries to settled `Residency::GpuMask`.
    let drained = atlas.take_fills();
    assert_eq!(drained.len(), 2);
    *atlas.map.get_mut(&glyph_key(1)).expect("g0 entry") = Residency::GpuMask(g0);
    *atlas.map.get_mut(&glyph_key(2)).expect("g1 entry") = Residency::GpuMask(g1);

    // 1. Overlapping CPU row upload on page 0 evicts `g0`, advances `resets`, `page_gen(0)`,
    //    `clock`, `global_clock`, and `outlines.generation()`, leaves `page_gen(1)` untouched,
    //    and subtracts `g0.texels()` from `shelf(0).packed_texels`.
    let resets0 = atlas.resets();
    let clock0 = atlas.clock();
    let global0 = atlas.global_clock();
    let gen0_before = atlas.page_gen(0);
    let gen1_before = atlas.page_gen(1);
    let outlines_gen0 = atlas.outlines.generation();
    let packed0_before = atlas.shelf(0).packed_texels;
    let packed1_before = atlas.shelf(1).packed_texels;

    atlas.rows_uploaded(0, (u32::from(g0.y), u32::from(g0.y + g0.h)));
    assert!(!atlas.map.contains_key(&glyph_key(1)));
    assert!(atlas.map.contains_key(&glyph_key(2)));
    assert_eq!(atlas.resets(), resets0 + 1);
    assert_eq!(atlas.clock(), clock0 + 1);
    assert_eq!(atlas.global_clock(), global0 + 1);
    assert_ne!(atlas.page_gen(0), gen0_before);
    assert_eq!(atlas.page_gen(1), gen1_before);
    assert_ne!(atlas.outlines.generation(), outlines_gen0);
    assert_eq!(atlas.shelf(0).packed_texels, packed0_before - g0.texels());
    assert_eq!(atlas.shelf(1).packed_texels, packed1_before);
    assert_eq!(atlas.gpu_only_count(0), 0);
    assert_eq!(atlas.gpu_only_count(1), 1);

    // 2. Overlapping CPU row upload on page 1 evicts `g1` and advances `page_gen(1)` only.
    let resets1 = atlas.resets();
    let global1 = atlas.global_clock();
    let gen0_mid = atlas.page_gen(0);
    let gen1_mid = atlas.page_gen(1);
    atlas.rows_uploaded(1, (u32::from(g1.y), u32::from(g1.y + g1.h)));
    assert!(!atlas.map.contains_key(&glyph_key(2)));
    assert_eq!(atlas.resets(), resets1 + 1);
    assert_eq!(atlas.global_clock(), global1 + 1);
    assert_eq!(atlas.page_gen(0), gen0_mid);
    assert_ne!(atlas.page_gen(1), gen1_mid);
    assert_eq!(atlas.shelf(1).packed_texels, packed1_before - g1.texels());
    assert_eq!(atlas.gpu_only_count(1), 0);

    // 3. `evict_pending_fills` (triggered by an unbacked BGR pending fill during `take_fills`)
    //    advances `resets`, `page_gen(p)`, and `global_clock` while reclaiming `packed_texels`.
    let bgr = atlas
        .reserve(glyph_key(3), 18, 12, 0, 0, fill(99, COVERAGE_LCD_BGR))
        .expect("bgr reserve");
    let bgr_page = usize::from(bgr.page);
    let resets2 = atlas.resets();
    let clock2 = atlas.clock();
    let global2 = atlas.global_clock();
    let gen_bgr_before = atlas.page_gen(u16::from(bgr.page));
    let packed_bgr_before = atlas.shelf(bgr_page).packed_texels;

    let _ = atlas.take_fills();
    assert!(!atlas.map.contains_key(&glyph_key(3)));
    assert_eq!(atlas.resets(), resets2 + 1);
    assert_eq!(atlas.clock(), clock2 + 1);
    assert_eq!(atlas.global_clock(), global2 + 1);
    assert_ne!(atlas.page_gen(u16::from(bgr.page)), gen_bgr_before);
    assert_eq!(atlas.shelf(bgr_page).packed_texels, packed_bgr_before - bgr.texels());
    assert_eq!(atlas.gpu_only_count(bgr_page), 0);
}

#[test]
fn forget_outline_masks_records_and_refill_gpu_masks_reclaim_shelf_packed_texels() {
    let mut atlas = Atlas::new();

    // Keep one CPU-uploaded mask on page 0 so its texels remain accounted for across every reset.
    let cpu_mask = atlas.put(16, 16, &[9u8; 256], 0, 0).expect("cpu mask");
    atlas.map.insert(glyph_key(10), Residency::Uploaded(cpu_mask));

    // A. `refill_gpu_masks` forgets settled `Residency::GpuMask` slots and advances `resets`/`page_gen`.
    let settled = atlas.reserve(glyph_key(11), 20, 20, 0, 0, fill(11, 0)).expect("settled");
    assert_eq!(settled.page, 0);
    let _ = atlas.take_fills();
    *atlas.map.get_mut(&glyph_key(11)).expect("settled entry") = Residency::GpuMask(settled);

    let packed_a = atlas.shelf(0).packed_texels;
    let resets_a = atlas.resets();
    let global_a = atlas.global_clock();
    let gen0_a = atlas.page_gen(0);

    atlas.refill_gpu_masks();
    assert!(!atlas.map.contains_key(&glyph_key(11)));
    assert_eq!(atlas.shelf(0).packed_texels, packed_a - settled.texels());
    assert_eq!(atlas.resets(), resets_a + 1);
    assert_eq!(atlas.global_clock(), global_a + 1);
    assert_ne!(atlas.page_gen(0), gen0_a);
    assert_eq!(atlas.gpu_only_count(0), 0);

    // B. `forget_outline_records` forgets `Pending` + `Filled` slots while keeping settled `GpuMask`.
    let kept_gpu = atlas.reserve(glyph_key(12), 14, 14, 0, 0, fill(12, 0)).expect("kept_gpu");
    let filled_rec = atlas.reserve(glyph_key(13), 18, 18, 0, 0, fill(13, 0)).expect("filled_rec");
    let _ = atlas.take_fills();
    *atlas.map.get_mut(&glyph_key(12)).expect("kept_gpu entry") = Residency::GpuMask(kept_gpu);
    let pending_rec = atlas
        .reserve(glyph_key(14), 22, 22, 0, 0, fill(14, 0))
        .expect("pending_rec");

    let packed_b = atlas.shelf(0).packed_texels;
    let resets_b = atlas.resets();
    let global_b = atlas.global_clock();
    let gen0_b = atlas.page_gen(0);

    atlas.forget_outline_records();
    assert!(atlas.map.contains_key(&glyph_key(12)));
    assert!(!atlas.map.contains_key(&glyph_key(13)));
    assert!(!atlas.map.contains_key(&glyph_key(14)));
    assert_eq!(
        atlas.shelf(0).packed_texels,
        packed_b - filled_rec.texels() - pending_rec.texels(),
    );
    assert_eq!(atlas.gpu_only_count(0), 1);
    assert_eq!(atlas.resets(), resets_b + 1);
    assert_eq!(atlas.global_clock(), global_b + 1);
    assert_ne!(atlas.page_gen(0), gen0_b);

    // C. `forget_outline_masks` forgets GPU masks across both page 0 and overflow page 1 in one
    //    `resets` bump, advancing both `page_gen(0)` and `page_gen(1)` and leaving CPU masks intact.
    let blocker = atlas
        .put(2040, 2010, &vec![5u8; 2040 * 2010], 0, 0)
        .expect("fill page 0");
    assert_eq!(blocker.page, 0);
    let p1_gpu = atlas.reserve(glyph_key(15), 24, 24, 0, 0, fill(15, 0)).expect("p1_gpu");
    assert_eq!(p1_gpu.page, 1);
    assert_eq!(atlas.page_count(), 2);

    let packed0_c = atlas.shelf(0).packed_texels;
    let packed1_c = atlas.shelf(1).packed_texels;
    let resets_c = atlas.resets();
    let global_c = atlas.global_clock();
    let gen0_c = atlas.page_gen(0);
    let gen1_c = atlas.page_gen(1);

    atlas.forget_outline_masks();
    assert!(atlas.map.contains_key(&glyph_key(10)));
    assert!(!atlas.map.contains_key(&glyph_key(12)));
    assert!(!atlas.map.contains_key(&glyph_key(15)));
    assert_eq!(atlas.shelf(0).packed_texels, packed0_c - kept_gpu.texels());
    assert_eq!(atlas.shelf(1).packed_texels, packed1_c - p1_gpu.texels());
    assert_eq!(atlas.gpu_only_count(0), 0);
    assert_eq!(atlas.gpu_only_count(1), 0);
    assert_eq!(atlas.resets(), resets_c + 1);
    assert_eq!(atlas.global_clock(), global_c + 1);
    assert_ne!(atlas.page_gen(0), gen0_c);
    assert_ne!(atlas.page_gen(1), gen1_c);
}

#[test]
fn atlas_rejects_overflowing_dimensions_and_short_buffers() {
    let mut atlas = Atlas::new();
    for (w, h) in [
        (0, 1),
        (1, 0),
        (u32::MAX, 1),
        (u32::MAX - 1, 1),
        (1, u32::MAX),
        (1, u32::MAX - 1),
        (u32::MAX, u32::MAX),
        (ATLAS_SIZE - 1, 1),
        (1, ATLAS_SIZE - 1),
    ] {
        assert_eq!(atlas.place(w, h), None, "place({w}, {h}) must fail");
        assert_eq!(atlas.shelf_mut(0).alloc(w, h), None, "shelf alloc({w}, {h}) must fail");
    }
    // Shelf gutter invariant remains intact for the next valid insertion.
    let ok = atlas.put(1, 1, &[0xff], 0, 0).expect("valid put after rejected overflows");
    assert_eq!((ok.x, ok.y), (1, 1));

    // Short source slice is rejected without consuming a slot.
    assert!(atlas.put(4, 4, &[0xff; 15], 0, 0).is_none());
    assert!(atlas.put(u32::MAX, u32::MAX, &[], 0, 0).is_none());

    // Bordered icon helpers reject overflowing `px` and short coverage buffers.
    assert!(atlas.put_bordered(u32::MAX, &[]).is_none());
    assert!(atlas.put_bordered(u32::MAX - 1, &[]).is_none());
    assert!(atlas.put_bordered(4, &[0u8; 15]).is_none());

    let (slot, epoch) = atlas.put_bordered(2, &[0xaa; 4]).expect("valid bordered slot");
    assert!(!atlas.write_bordered(slot, epoch, u32::MAX, &[]));
    assert!(!atlas.write_bordered(slot, epoch, u32::MAX - 1, &[]));
    assert!(!atlas.write_bordered(slot, epoch, 2, &[0xbb; 3]));
    assert!(atlas.write_bordered(slot, epoch, 2, &[0xbb; 4]));

    {
        let mut ip = atlas.in_place();
        assert!(!ip.write_bordered(slot, epoch, u32::MAX, &[]));
        assert!(!ip.write_bordered(slot, epoch, 2, &[0xcc; 3]));
        assert!(ip.write_bordered(slot, epoch, 2, &[0xcc; 4]));
    }

    // Direct inner write ignores overflowing sizes, short slices, and invalid coordinates.
    atlas.write_bordered_pixels_inner(slot, u32::MAX, &[]);
    atlas.write_bordered_pixels_inner(slot, 2, &[0; 1]);
    let zero_slot = AtlasGlyph::new(0, 0, 1, 4, 4, 0, 0, false);
    atlas.write_bordered_pixels_inner(zero_slot, 2, &[0; 4]);
    let bad_page = AtlasGlyph::new(99, 1, 1, 4, 4, 0, 0, false);
    atlas.write_bordered_pixels_inner(bad_page, 2, &[0; 4]);
}