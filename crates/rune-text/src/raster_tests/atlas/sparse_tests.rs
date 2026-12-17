//! Unit tests for GPU-backed sparse glyph atlas storage (`AtlasBacking::Gpu`) and zero-shadow
//! Windfoil GPU-filled reservations.

use crate::atlas::sparse::*;
use crate::atlas::{ATLAS_SIZE, Atlas};
use crate::atlas::fill::{
    Fill, OutlineEpochEffect, OutlineEpochEvent, OutlineEpochState, QUIET_TRIMS_BEFORE_RELEASE,
    Residency,
};
use crate::atlas::{ATLAS_CPU_START_ROWS, GlyphKey};

fn key(glyph: u32) -> GlyphKey {
    GlyphKey::new(1, 0, glyph, 16f32.to_bits(), 0, 0, 0, 0, 0, 0, false)
}

fn dummy_fill(record: u32) -> Fill {
    Fill { record, hint: 0, scale: 1.0, radius: 0.0, pen: [0.0, 0.0], coverage: 0 }
}

fn apply_rect(fb: &mut [u8], x: u32, y: u32, w: u32, h: u32, bytes: &[u8]) {
    assert_eq!(bytes.len(), (w * h) as usize);
    let stride = ATLAS_SIZE as usize;
    for row in 0..h as usize {
        let dst = (y as usize + row) * stride + x as usize;
        let src = row * w as usize;
        fb[dst..dst + w as usize].copy_from_slice(&bytes[src..src + w as usize]);
    }
}

#[test]
fn reserve_never_allocates_cpu_page_shadow_even_across_overflow_pages() {
    let mut atlas = Atlas::new();
    // Reserve enough GPU-filled masks to cross 128/256/1024/2048 rows and overflow to page 1.
    for i in 0..10u32 {
        let g = atlas.reserve(key(i), 2000, 300, 0, 0, dummy_fill(i + 1)).expect("reserved");
        if i == 0 {
            assert_eq!(g.page, 0);
        }
    }
    assert!(atlas.page_count() >= 2, "overflowed onto page 1");
    assert!(atlas.data.is_empty() && atlas.data.capacity() == 0, "page 0 CPU shadow stays 0 B");
    assert!(
        atlas.pages.iter().all(|p| p.data.is_empty() && p.data.capacity() == 0),
        "overflow page CPU shadows stay 0 B",
    );
    assert_eq!(atlas.cpu_bytes(), 0);
    if procwatch::gauges_enabled() {
        assert_eq!(atlas.gauge.bytes(), 0);
    }
}

#[test]
fn release_cpu_pages_drops_flat_shadows_and_migrates_live_masks() {
    let mut atlas = Atlas::new();
    let plain_bytes: Vec<u8> = (0..12 * 10).map(|i| (i as u8).wrapping_mul(7).wrapping_add(1)).collect();
    let g_plain = atlas.put(12, 10, &plain_bytes, 1, 2).expect("plain mask");
    let icon_bytes: Vec<u8> = (0..16 * 16).map(|i| (i as u8).wrapping_mul(3).wrapping_add(5)).collect();
    let (g_icon, _epoch) = atlas.put_bordered(16, &icon_bytes).expect("bordered icon");
    let g_fill = atlas.reserve(key(77), 8, 8, 0, 0, dummy_fill(1)).expect("gpu fill");
    let fill_bytes = vec![123u8; 64];
    atlas.write_cpu_fill(usize::from(g_fill.page), [u32::from(g_fill.x), u32::from(g_fill.y), u32::from(g_fill.w), u32::from(g_fill.h)], &fill_bytes);

    let cpu_before = atlas.cpu_bytes();
    assert!(
        cpu_before >= (ATLAS_CPU_START_ROWS * ATLAS_SIZE) as usize,
        "CPU backing allocated at least 256 KiB before release: {cpu_before}",
    );
    let expected_page0 = atlas.data.clone();

    atlas.release_cpu_pages();
    assert_eq!(atlas.backing(), AtlasBacking::Gpu);
    assert!(atlas.data.is_empty() && atlas.data.capacity() == 0, "flat page 0 buffer freed");
    assert!(
        atlas.cpu_bytes() < 4096,
        "migrated sparse bytes stay tiny: {} B (down from {cpu_before} B)",
        atlas.cpu_bytes(),
    );
    if procwatch::gauges_enabled() {
        assert_eq!(atlas.gauge.bytes(), atlas.cpu_bytes());
    }

    let reconstructed = atlas.read_page_alpha(0);
    let rows = atlas.page_rows(0) as usize * ATLAS_SIZE as usize;
    assert_eq!(&reconstructed[..rows], &expected_page0[..rows], "reconstructed page matches CPU page byte-for-byte");

    // Migrated masks stay queryable for disk mask snapshots and gradient text.
    assert_eq!(atlas.copy_mask_bytes(0, g_plain.x.into(), g_plain.y.into(), g_plain.w.into(), g_plain.h.into()), Some(plain_bytes));
    assert_eq!(atlas.copy_mask_bytes(0, u32::from(g_icon.x) + 1, u32::from(g_icon.y) + 1, 16, 16), Some(icon_bytes));
    assert_eq!(atlas.copy_mask_bytes(0, g_fill.x.into(), g_fill.y.into(), g_fill.w.into(), g_fill.h.into()), Some(fill_bytes));
}

#[test]
fn gpu_backed_staging_drains_exact_bordered_rects_and_updates_animated_slots_in_place() {
    let mut atlas = Atlas::new();
    atlas.release_cpu_pages();
    assert_eq!(atlas.backing(), AtlasBacking::Gpu);

    let mut gpu_fb = vec![0xEEu8; (ATLAS_SIZE * 64) as usize];
    let mut scratch = Vec::new();

    // 1. Plain put + bordered icon put allocate zero flat page.data.
    let plain: Vec<u8> = (1..=24u8).collect();
    let g = atlas.put(6, 4, &plain, 0, 0).expect("plain");
    let icon_a: Vec<u8> = (10..10 + 16u8).collect();
    let (slot, epoch) = atlas.put_bordered(4, &icon_a).expect("bordered");
    assert!(atlas.data.is_empty() && atlas.data.capacity() == 0);
    assert!(atlas.page_needs_upload(0));

    let mut rects = Vec::new();
    atlas.drain_sparse_uploads(0, false, &mut scratch, |x, y, w, h, bytes| {
        rects.push((x, y, w, h));
        apply_rect(&mut gpu_fb, x, y, w, h, bytes);
    });
    assert_eq!(rects.len(), 1, "adjacent same-shelf masks coalesce into one tight upload rect");
    assert!(!atlas.page_needs_upload(0));

    // Verify plain glyph interior and 1-px zero gutter.
    let (gx, gy) = (u32::from(g.x), u32::from(g.y));
    for row in 0..4u32 {
        let base = ((gy + row) * ATLAS_SIZE + gx) as usize;
        assert_eq!(&gpu_fb[base..base + 6], &plain[(row * 6) as usize..((row + 1) * 6) as usize]);
        assert_eq!(gpu_fb[base - 1], 0);
        assert_eq!(gpu_fb[base + 6], 0);
    }
    assert!(gpu_fb[((gy - 1) * ATLAS_SIZE + gx - 1) as usize..((gy - 1) * ATLAS_SIZE + gx + 7) as usize].iter().all(|&b| b == 0));
    assert!(gpu_fb[((gy + 4) * ATLAS_SIZE + gx - 1) as usize..((gy + 4) * ATLAS_SIZE + gx + 7) as usize].iter().all(|&b| b == 0));

    // Verify bordered icon interior plus 1-px apron and 1-px outer gutter.
    let (sx, sy) = (u32::from(slot.x), u32::from(slot.y));
    for row in 0..4u32 {
        let base = ((sy + 1 + row) * ATLAS_SIZE + sx + 1) as usize;
        assert_eq!(&gpu_fb[base..base + 4], &icon_a[(row * 4) as usize..((row + 1) * 4) as usize]);
        assert_eq!(gpu_fb[base - 1], 0);
        assert_eq!(gpu_fb[base - 2], 0);
        assert_eq!(gpu_fb[base + 4], 0);
        assert_eq!(gpu_fb[base + 5], 0);
    }

    // 2. Second drain with no new writes uploads nothing.
    let mut second = 0usize;
    atlas.drain_sparse_uploads(0, false, &mut scratch, |_, _, _, _, _| second += 1);
    assert_eq!(second, 0);

    // 3. In-place animated icon update (`write_bordered`) does not grow sparse slab and stages once.
    let bytes_before = atlas.cpu_bytes();
    let icon_b = vec![201u8; 16];
    let icon_c = vec![202u8; 16];
    assert!(atlas.write_bordered(slot, epoch, 4, &icon_b));
    assert!(atlas.write_bordered(slot, epoch, 4, &icon_c));
    assert_eq!(atlas.sparse.slab.len(), plain.len() + icon_a.len(), "in-place update did not append to slab");

    let mut anim_rects = 0usize;
    atlas.drain_sparse_uploads(0, false, &mut scratch, |x, y, w, h, bytes| {
        anim_rects += 1;
        apply_rect(&mut gpu_fb, x, y, w, h, bytes);
    });
    assert_eq!(anim_rects, 1, "repeated updates before upload coalesce to one staged rect");
    assert_eq!(atlas.cpu_bytes(), bytes_before, "pending queue released after drain");
    let base = ((u32::from(slot.y) + 1) * ATLAS_SIZE + u32::from(slot.x) + 1) as usize;
    assert_eq!(&gpu_fb[base..base + 4], &[202u8; 4]);
}

#[test]
fn gpu_backed_incremental_upload_preserves_windfoil_fills_and_full_resend_refills_all() {
    let mut atlas = Atlas::new();
    atlas.release_cpu_pages();
    let mut scratch = Vec::new();

    // Reserve a Windfoil GPU-filled glyph and mark it filled.
    let _g = atlas.reserve(key(1), 10, 12, 0, 0, dummy_fill(1)).expect("reserved");
    assert_eq!(atlas.take_fills().len(), 1);
    assert!(matches!(atlas.map[&key(1)], Residency::Filled(..)));

    // Place an icon on the same shelf row; incremental sparse upload must NOT clobber or re-queue the fill.
    let _ = atlas.put_bordered(12, &[77u8; 144]).expect("icon");
    let gen_before = atlas.upload_gen;
    let mut uploaded = 0usize;
    atlas.drain_sparse_uploads(0, false, &mut scratch, |_, _, _, _, _| uploaded += 1);
    assert_eq!(uploaded, 1);
    assert!(atlas.upload_gen > gen_before, "upload_gen still advances for animated slot sync");
    assert!(matches!(atlas.map[&key(1)], Residency::Filled(..)), "disjoint sparse upload leaves GPU fill intact");
    assert!(!atlas.has_pending_fills());

    // Resending page 0 (e.g. texture growth or invalidate) re-uploads all sparse masks AND re-queues GPU fills.
    atlas.resend_page(0);
    let mut resent = 0usize;
    atlas.drain_sparse_uploads(0, false, &mut scratch, |_, _, _, _, _| resent += 1);
    assert_eq!(resent, 1, "full resend re-uploads live sparse icon");
    assert!(matches!(atlas.map[&key(1)], Residency::Pending(..)), "full resend re-queues GPU fill");
    assert!(atlas.has_pending_fills());
}

#[test]
fn gpu_backed_copy_glyph_mask_evict_and_release_masks_recover_cleanly() {
    let mut atlas = Atlas::new();
    atlas.release_cpu_pages();

    // Plain grayscale and 3-subpixel LCD uploaded masks remain readable via copy_glyph_mask.
    let gray = vec![10, 20, 30, 40, 50, 60];
    let g_gray = atlas.put(3, 2, &gray, 0, 0).expect("gray");
    let lcd = vec![30, 60, 90, 90, 120, 150];
    let g_lcd = atlas.put(6, 1, &lcd, 0, 0).expect("lcd");

    let mut out = Vec::new();
    let q_gray = crate::GlyphQuad {
        rect: [0.0, 0.0, 3.0, 2.0],
        uv: [g_gray.x as f32, g_gray.y as f32],
        ink: 0,
        byte: 0,
        color: 0,
        outline: None,
        lcd: false,
    };
    assert_eq!(atlas.copy_glyph_mask(&q_gray, &mut out), Some((3, 2)));
    assert_eq!(out, gray);

    let q_lcd = crate::GlyphQuad {
        rect: [0.0, 0.0, 2.0, 1.0],
        uv: [g_lcd.x as f32, g_lcd.y as f32],
        ink: 0,
        byte: 0,
        color: 0,
        outline: None,
        lcd: true,
    };
    assert_eq!(atlas.copy_glyph_mask(&q_lcd, &mut out), Some((2, 1)));
    assert_eq!(out, vec![60, 120]);

    // Evicting page 0 retains sparse capacities for zero-alloc refill; trim_unused frees at rest.
    let cap_before = atlas.cpu_bytes();
    atlas.evict_page(0);
    assert!(!atlas.has_sparse_masks(0));
    assert_eq!(atlas.cpu_bytes(), cap_before, "evict_page retains sparse buffer capacity");
    assert!(atlas.cpu_residency().evictable_bytes > 0);
    atlas.trim_unused();
    assert_eq!(atlas.cpu_bytes(), 0, "trim_unused releases empty sparse capacity at rest");
    if procwatch::gauges_enabled() {
        assert_eq!(atlas.gauge.bytes(), 0);
    }

    // Re-populating and calling release_masks frees everything and resets backing to Cpu.
    assert!(atlas.put(8, 8, &[9u8; 64], 0, 0).is_some());
    assert!(atlas.cpu_bytes() > 0);
    atlas.release_masks();
    assert_eq!(atlas.backing(), AtlasBacking::Cpu);
    assert_eq!(atlas.cpu_bytes(), 0);
    if procwatch::gauges_enabled() {
        assert_eq!(atlas.gauge.bytes(), 0);
    }
}

#[test]
fn external_direct_data_page_is_preserved_across_release_cpu_pages() {
    let mut atlas = Atlas::new();
    let len = (ATLAS_SIZE * 64) as usize;
    atlas.data.resize(len, 0);
    atlas.data[10 * ATLAS_SIZE as usize + 5] = 240;
    atlas.dirty = Some((10, 11));
    assert_eq!(atlas.take_dirty_rect(0), Some((0, 10, ATLAS_SIZE, 11)));
    atlas.release_cpu_pages();
    assert_eq!(atlas.data.len(), len, "external-only page shadow must not be dropped");
    assert_eq!(atlas.data[10 * ATLAS_SIZE as usize + 5], 240);
}

#[test]
fn set_backing_cpu_materializes_sparse_pages_and_mixed_external_writes_preserve_sparse_masks() {
    let mut atlas = Atlas::new();
    atlas.release_cpu_pages();
    let icon_a = vec![111u8; 16];
    let (slot, _) = atlas.put_bordered(4, &icon_a).expect("bordered icon in Gpu mode");
    let mut scratch = Vec::new();
    atlas.drain_sparse_uploads(0, false, &mut scratch, |_, _, _, _, _| {});
    assert!(atlas.data.is_empty());

    // 1. set_backing(Cpu) materializes sparse masks back into flat page.data (CPU fallback path).
    atlas.set_backing(AtlasBacking::Cpu);
    assert_eq!(atlas.backing(), AtlasBacking::Cpu);
    assert!(!atlas.data.is_empty());
    assert!(!atlas.has_sparse_masks(0));
    let px = ((u32::from(slot.y) + 1) * ATLAS_SIZE + u32::from(slot.x) + 1) as usize;
    assert_eq!(&atlas.data[px..px + 4], &[111u8; 4]);

    // 2. Back to Gpu, resend + drain clears resent_by_atlas, then external page.data write preserves
    //    existing sparse masks AND merges any pending sparse mask without sticking page_needs_upload.
    atlas.set_backing(AtlasBacking::Gpu);
    atlas.resend_page(0);
    atlas.drain_sparse_uploads(0, false, &mut scratch, |_, _, _, _, _| {});
    assert!(!atlas.sparse.resent_by_atlas, "drain_sparse_uploads clears resent_by_atlas");

    let pending_glyph = atlas.put(4, 4, &[77u8; 16], 0, 0).expect("pending sparse glyph");
    atlas.data.resize((ATLAS_SIZE * 64) as usize, 0);
    atlas.data[50 * ATLAS_SIZE as usize + 500] = 231;
    atlas.dirty = Some((50, 51));

    let rect = atlas.take_dirty_rect(0).expect("dirty rect covers external + pending sparse");
    assert_eq!(rect.0, 0);
    assert_eq!(rect.2, ATLAS_SIZE);
    assert!(rect.3 >= 51);
    assert!(!atlas.page_needs_upload(0), "pending sparse queue cleared when merged into page.data");
    assert_eq!(&atlas.data[px..px + 4], &[111u8; 4], "resident sparse icon preserved in page.data");
    let g_px = (u32::from(pending_glyph.y) * ATLAS_SIZE + u32::from(pending_glyph.x)) as usize;
    assert_eq!(&atlas.data[g_px..g_px + 4], &[77u8; 4], "pending sparse glyph merged into page.data");
    assert_eq!(atlas.data[50 * ATLAS_SIZE as usize + 500], 231, "external row 50 write preserved");
    atlas.release_cpu_pages();
    assert!(!atlas.data.is_empty(), "external_data latched after non-atlas dirty edit");
}

#[test]
fn release_masks_keeping_backing_preserves_gpu_backing_and_advances_generations() {
    let mut atlas = Atlas::new();
    atlas.outlines.set_support(crate::outline::Support::Drawn);
    atlas.release_cpu_pages();
    assert!(!atlas.outlines.set_backing(crate::outline::OutlineBacking::Gpu));
    assert_eq!(atlas.backing(), AtlasBacking::Gpu);
    assert_eq!(atlas.outlines.backing(), crate::outline::OutlineBacking::Gpu);
    assert!(!atlas.has_masks());

    // Populate page 0, overflow page 1, outline store, bordered slot, and resident caches.
    assert_eq!(atlas.outlines.hint([1.0; 11]), 1);
    atlas.outlines.drain_dirty_rects(|_, _, _, _, _| {});
    assert_eq!(atlas.outlines.cpu_texel_bytes(), 0);
    let (slot0, gen0) = atlas.put_bordered(8, &[7u8; 64]).expect("page 0 slot");
    let big = atlas.put(2040, 2020, &vec![3u8; 2040 * 2020], 0, 0).expect("fills page 0");
    assert_eq!(big.page, 0);
    let g1 = atlas.put(16, 16, &[5u8; 256], 0, 0).expect("overflow page 1");
    assert_eq!(g1.page, 1);
    atlas.resident_caches.insert(1, 99);
    assert!(atlas.has_masks());

    let (resets0, clock0, outlines_gen0) =
        (atlas.resets(), atlas.clock(), atlas.outlines.generation());
    atlas.release_masks_keeping_backing();

    assert_eq!(atlas.backing(), AtlasBacking::Gpu, "GPU sparse backing preserved");
    assert_eq!(
        atlas.outlines.backing(),
        crate::outline::OutlineBacking::Gpu,
        "GPU outline backing preserved",
    );
    assert!(!atlas.has_masks());
    assert_eq!(atlas.page_count(), 1);
    assert_eq!(atlas.page_rows(0), 0);
    assert_eq!(atlas.glyph_entries(), 0);
    assert_eq!(atlas.icon_entries(), 0);
    assert!(atlas.resident_caches.is_empty());
    assert!(atlas.resident_cache_tiles.is_empty());
    assert_eq!(atlas.cpu_bytes(), 0);
    assert!(atlas.data.is_empty() && atlas.data.capacity() == 0);
    assert!(!atlas.outlines.has_records());
    assert_eq!(atlas.outlines.cpu_texel_bytes(), 0);
    assert_eq!(atlas.resets(), resets0 + 1);
    assert!(atlas.clock() > clock0);
    assert!(atlas.outlines.generation() > outlines_gen0);
    assert!(!atlas.write_bordered(slot0, gen0, 8, &[1u8; 64]), "stale bordered slot refused");

    // Re-populating after purge packs cleanly on page 0 with zero flat CPU shadow allocation.
    let fresh = atlas.put(10, 10, &[9u8; 100], 0, 0).expect("fresh mask on page 0");
    assert_eq!(fresh.page, 0);
    assert!(atlas.data.is_empty() && atlas.data.capacity() == 0);
    assert_eq!(atlas.outlines.hint([2.0; 11]), 1);
    atlas.outlines.drain_dirty_rects(|_, _, _, _, _| {});
    assert_eq!(atlas.outlines.cpu_texel_bytes(), 0);
}

#[test]
fn atlas_missed_tracks_capacity_overflow_and_resets_per_frame_flag() {
    let mut atlas = Atlas::new();
    assert_eq!(atlas.missed(), 0);
    assert!(!atlas.missed_this_frame());

    // Degenerate / oversized masks never count as transient capacity overflow.
    assert!(atlas.put(0, 8, &[], 0, 0).is_none());
    assert!(atlas.put(ATLAS_SIZE, 8, &[], 0, 0).is_none());
    assert_eq!(atlas.missed(), 0);
    assert!(!atlas.missed_this_frame());

    let side = ATLAS_SIZE - 2;
    let fill = vec![128u8; (side * side) as usize];
    for page in 0..crate::atlas::MAX_OVERFLOW_PAGES {
        let g = atlas.put(side, side, &fill, 0, 0).expect("page fits");
        assert_eq!(usize::from(g.page), page);
    }
    assert_eq!(atlas.missed(), 0);
    assert!(!atlas.missed_this_frame());

    // Every page is touched this frame: overflow returns None and records a miss.
    assert!(atlas.put(16, 16, &[99u8; 256], 0, 0).is_none());
    assert_eq!(atlas.missed(), 1);
    assert!(atlas.missed_this_frame());

    // Next frame clears the per-frame latch while preserving the monotonic counter.
    atlas.begin_frame(0);
    assert_eq!(atlas.missed(), 1);
    assert!(!atlas.missed_this_frame());

    // Release clears the per-frame latch while keeping the monotonic counter intact.
    atlas.release_masks_keeping_backing();
    assert_eq!(atlas.missed(), 1);
    assert!(!atlas.missed_this_frame());
}

#[cfg(not(target_arch = "wasm32"))]
fn glyph_coords(g: crate::atlas::AtlasGlyph) -> (u8, u16, u16, u16, u16, i16, i16, bool) {
    (g.page, g.x, g.y, g.w, g.h, g.left, g.top, g.lcd)
}

#[cfg(not(target_arch = "wasm32"))]
fn populate_outline_rows(atlas: &mut Atlas, rows: u32) {
    let mut i = 1u32;
    while atlas.outlines.rows() < rows {
        let at = atlas.outlines.hint([i as f64, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
        assert_ne!(at, 0);
        i += 1;
    }
}

#[test]
fn outline_epoch_state_machine_transitions() {
    let mut state = OutlineEpochState::Empty;

    // Empty -> Filling on FillQueued; TrimUnused / Rest while Filling never release.
    assert!(state.step(OutlineEpochEvent::FillQueued).is_empty());
    assert_eq!(state, OutlineEpochState::Filling);
    assert!(state.step(OutlineEpochEvent::TrimUnused { can_release: true }).is_empty());
    assert!(state.step(OutlineEpochEvent::Rest { can_release: true }).is_empty());
    assert_eq!(state, OutlineEpochState::Filling);

    // Filling -> Settled { idle_trims: 0 } when fills drain with records present.
    assert!(state.step(OutlineEpochEvent::FillsDrained { has_records: true }).is_empty());
    assert_eq!(state, OutlineEpochState::Settled { idle_trims: 0 });

    // 1st quiet trim increments idle_trims (no release); 2nd emits PromoteAndRelease -> Empty.
    assert_eq!(QUIET_TRIMS_BEFORE_RELEASE, 2);
    assert!(state.step(OutlineEpochEvent::TrimUnused { can_release: true }).is_empty());
    assert_eq!(state, OutlineEpochState::Settled { idle_trims: 1 });
    let eff: Vec<_> = state
        .step(OutlineEpochEvent::TrimUnused { can_release: true })
        .into_iter()
        .collect();
    assert_eq!(eff, vec![OutlineEpochEffect::PromoteAndRelease]);
    assert_eq!(state, OutlineEpochState::Empty);

    // Rest releases immediately from Settled { idle_trims: 0 }.
    assert!(state.step(OutlineEpochEvent::FillQueued).is_empty());
    assert!(state.step(OutlineEpochEvent::FillsDrained { has_records: true }).is_empty());
    let rest_eff: Vec<_> = state
        .step(OutlineEpochEvent::Rest { can_release: true })
        .into_iter()
        .collect();
    assert_eq!(rest_eff, vec![OutlineEpochEffect::PromoteAndRelease]);
    assert_eq!(state, OutlineEpochState::Empty);

    // Pinned frame blocks active TrimUnused, Rest, and FillsDrained until unpinned BeginFrame.
    assert!(
        state
            .step(OutlineEpochEvent::BeginFrame {
                pinned: true,
                has_pending: false,
                has_records: true,
            })
            .is_empty()
    );
    assert_eq!(state, OutlineEpochState::Pinned);
    assert!(state.step(OutlineEpochEvent::FillsDrained { has_records: true }).is_empty());
    assert_eq!(state, OutlineEpochState::Pinned);
    assert!(state.step(OutlineEpochEvent::TrimUnused { can_release: true }).is_empty());
    assert!(state.step(OutlineEpochEvent::TrimUnused { can_release: true }).is_empty());
    assert!(state.step(OutlineEpochEvent::Rest { can_release: true }).is_empty());
    assert_eq!(state, OutlineEpochState::Pinned);
    assert!(
        state
            .step(OutlineEpochEvent::BeginFrame {
                pinned: false,
                has_pending: false,
                has_records: true,
            })
            .is_empty()
    );
    assert_eq!(state, OutlineEpochState::Settled { idle_trims: 0 });
    assert!(state.step(OutlineEpochEvent::Cleared).is_empty());
    assert_eq!(state, OutlineEpochState::Empty);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn settled_filled_masks_promote_to_gpu_mask_and_release_outlines_on_trim_and_rest() {
    use crate::outline::{OutlineBacking, OutlineStore};

    // 1. Two consecutive quiet trim_unused ticks promote Filled -> GpuMask and release OutlineStore
    //    down to 0 rows (<= MIN_ROWS) while keeping warm AtlasGlyph hits intact.
    let mut atlas = Atlas::new();
    atlas.set_backing(AtlasBacking::Gpu);
    assert!(!atlas.outlines.set_backing(OutlineBacking::Gpu));
    populate_outline_rows(&mut atlas, OutlineStore::MIN_ROWS + 2);
    atlas.outlines.drain_dirty_rects(|_, _, _, _, _| {});
    let g1 = atlas.reserve(key(1), 16, 16, 1, 14, dummy_fill(1)).expect("reserved");
    assert_eq!(atlas.outline_epoch, OutlineEpochState::Filling);
    assert!(atlas.has_pending_fills());

    // Pending fills must NEVER drop live outlines on trim_unused or rest.
    atlas.trim_unused();
    atlas.trim_unused();
    atlas.rest_outlines();
    assert!(atlas.outlines.has_records(), "pending fills must keep OutlineStore live");
    assert!(matches!(atlas.map[&key(1)], Residency::Pending(..)));

    // Drain fills -> Settled { idle_trims: 0 }.
    let fills = atlas.take_fills();
    assert_eq!(fills.len(), 1);
    assert!(!atlas.has_pending_fills());
    assert_eq!(atlas.outline_epoch, OutlineEpochState::Settled { idle_trims: 0 });
    assert!(matches!(atlas.map[&key(1)], Residency::Filled(..)));

    // Pinned frame (active text flight) blocks active trim_unused release.
    atlas.begin_frame(1);
    assert_eq!(atlas.outline_epoch, OutlineEpochState::Pinned);
    atlas.trim_unused();
    atlas.trim_unused();
    assert!(atlas.outlines.has_records(), "pinned frame must not release outlines on trim_unused");
    assert!(matches!(atlas.map[&key(1)], Residency::Filled(..)));

    // Unpinned frame returns to Settled; 1st quiet trim waits, 2nd promotes Filled -> GpuMask.
    atlas.begin_frame(0);
    assert_eq!(atlas.outline_epoch, OutlineEpochState::Settled { idle_trims: 0 });
    atlas.trim_unused();
    assert_eq!(atlas.outline_epoch, OutlineEpochState::Settled { idle_trims: 1 });
    assert!(atlas.outlines.has_records(), "1st quiet trim_unused must keep outlines warm");

    let (resets0, clock0) = (atlas.resets(), atlas.clock());
    atlas.trim_unused();
    assert_eq!(atlas.outline_epoch, OutlineEpochState::Empty);
    assert!(atlas.outlines.rows() <= OutlineStore::MIN_ROWS);
    assert_eq!(atlas.outlines.rows(), 0);
    assert!(!atlas.outlines.has_records());
    assert_eq!(atlas.outlines.glyph_entries(), 0);
    assert_eq!(atlas.outlines.hint_entries(), 0);
    assert_eq!(atlas.outlines.backing(), OutlineBacking::Gpu);
    assert_eq!(atlas.resets(), resets0, "promotion must not reset atlas shelves");
    assert_eq!(atlas.clock(), clock0, "promotion must not invalidate warm glyph lookups");
    assert!(matches!(atlas.map[&key(1)], Residency::GpuMask(_)));
    assert_eq!(atlas.map[&key(1)].mask().map(glyph_coords), Some(glyph_coords(g1)));
    assert!(atlas.has_gpu_masks_on_page(0));
    assert!(!atlas.has_pending_fills());

    // 2. Idle rest promotes immediately without waiting for 2 trims, and invalidate_outlines
    //    recovers cleanly even when OutlineStore was already released.
    let mut atlas2 = Atlas::new();
    atlas2.set_backing(AtlasBacking::Gpu);
    assert!(!atlas2.outlines.set_backing(OutlineBacking::Gpu));
    populate_outline_rows(&mut atlas2, OutlineStore::MIN_ROWS + 2);
    atlas2.outlines.drain_dirty_rects(|_, _, _, _, _| {});
    let g2 = atlas2.reserve(key(2), 16, 16, 0, 12, dummy_fill(1)).expect("reserved");
    assert_eq!(atlas2.take_fills().len(), 1);
    atlas2.rest_outlines();
    assert_eq!(atlas2.outlines.rows(), 0);
    assert!(matches!(atlas2.map[&key(2)], Residency::GpuMask(_)));
    assert_eq!(atlas2.map[&key(2)].mask().map(glyph_coords), Some(glyph_coords(g2)));

    let gen_before = atlas2.outlines.generation();
    atlas2.invalidate_outlines();
    assert!(atlas2.outlines.generation() > gen_before);
    assert!(!atlas2.map.contains_key(&key(2)));
    assert!(!atlas2.has_gpu_masks_on_page(0));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn windfoil_text_system_hits_promoted_gpu_masks_with_zero_refill_and_reextracts_after_clear() {
    use crate::outline::{OutlineBacking, OutlineStore, Support};
    use crate::{FontSmoothing, TextStyle, TextSystem};

    let mut ts = TextSystem::default();
    ts.set_font_smoothing(FontSmoothing::WindfoilChromium);
    ts.atlas.outlines.set_support(Support::Drawn);
    ts.atlas.set_backing(AtlasBacking::Gpu);
    assert!(!ts.atlas.outlines.set_backing(OutlineBacking::Gpu));

    let style = TextStyle::new(16.0, 400.0);
    let layout = ts.layout_rich("Settled Windfoil 0123456789", &[], style, 1.0, None);
    let mut quads1 = Vec::new();
    ts.glyphs_for_layout(&layout, 1.0, [0.0, 0.0], true, &mut quads1);
    assert!(!quads1.is_empty());
    assert!(ts.atlas.has_pending_fills());

    populate_outline_rows(&mut ts.atlas, OutlineStore::MIN_ROWS + 2);
    ts.atlas.outlines.drain_dirty_rects(|_, _, _, _, _| {});
    let drained = ts.atlas.take_fills();
    assert!(!drained.is_empty());
    assert!(!ts.atlas.has_pending_fills());
    assert!(ts.atlas.outlines.rows() > OutlineStore::MIN_ROWS);

    // Idle rest promotes Filled -> GpuMask and releases OutlineStore rows & HashMap entries.
    ts.rest();
    assert_eq!(ts.atlas.outlines.rows(), 0);
    assert_eq!(ts.atlas.outlines.glyph_entries(), 0);
    assert_eq!(ts.atlas.outlines.hint_entries(), 0);
    assert!(ts.atlas.has_gpu_masks_on_page(0));

    // Re-emitting the same text hits warm GpuMask entries with zero re-fill and zero outline work.
    let rasterized_before = ts.atlas.rasterized();
    let mut quads2 = Vec::new();
    ts.glyphs_for_layout(&layout, 1.0, [0.0, 0.0], true, &mut quads2);
    assert_eq!(quads2.len(), quads1.len());
    assert_eq!(ts.atlas.rasterized(), rasterized_before, "warm GpuMask hits must not re-rasterize");
    assert!(!ts.atlas.has_pending_fills(), "warm GpuMask hits must not queue GPU fills");
    assert!(!ts.atlas.outlines.has_records(), "warm GpuMask hits must not re-extract outlines");
    for (a, b) in quads1.iter().zip(&quads2) {
        assert_eq!(a.uv, b.uv);
        assert_eq!(a.rect, b.rect);
    }

    // After atlas clear, re-extraction repopulates outlines and queues fresh GPU fills cleanly.
    ts.release_masks_keeping_backing();
    assert!(!ts.atlas.has_gpu_masks_on_page(0));
    let mut quads3 = Vec::new();
    ts.glyphs_for_layout(&layout, 1.0, [0.0, 0.0], true, &mut quads3);
    assert_eq!(quads3.len(), quads1.len());
    assert!(ts.atlas.has_pending_fills(), "cleared atlas must queue fresh GPU fills");
    assert!(ts.atlas.outlines.has_records(), "cleared atlas must re-extract outlines cleanly");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn pinned_rest_active_soft_ceiling_and_cpu_fallback_behave_safely() {
    use crate::outline::{OutlineBacking, OutlineStore};

    // 1. Pinned text flight keeps outlines alive even across `rest_outlines()`, while retained
    //    glyph page pins (`pinned_pages = 1, pin_outlines = false`) still allow compaction.
    let mut atlas = Atlas::new();
    atlas.set_backing(AtlasBacking::Gpu);
    assert!(!atlas.outlines.set_backing(OutlineBacking::Gpu));
    populate_outline_rows(&mut atlas, OutlineStore::MIN_ROWS + 2);
    atlas.outlines.drain_dirty_rects(|_, _, _, _, _| {});
    let g1 = atlas.reserve(key(10), 16, 16, 0, 12, dummy_fill(1)).expect("reserved");
    assert_eq!(atlas.take_fills().len(), 1);

    atlas.begin_frame_with_pins(1, true);
    assert_eq!(atlas.outline_epoch, OutlineEpochState::Pinned);
    atlas.rest_outlines();
    assert!(atlas.outlines.has_records(), "Pinned + Rest must keep active TextFlight outlines alive");
    assert!(matches!(atlas.map[&key(10)], Residency::Filled(..)));

    // Retained glyph layers pin page 0 without pinning outlines: 2 quiet trims compact cleanly.
    atlas.begin_frame_with_pins(1, false);
    assert_eq!(atlas.outline_epoch, OutlineEpochState::Settled { idle_trims: 0 });
    atlas.trim_unused();
    assert!(atlas.outlines.has_records());
    atlas.trim_unused();
    assert_eq!(atlas.outlines.rows(), 0);
    assert!(matches!(atlas.map[&key(10)], Residency::GpuMask(_)));
    assert_eq!(atlas.map[&key(10)].mask().map(glyph_coords), Some(glyph_coords(g1)));

    // 2. Switching back to AtlasBacking::Cpu after settled outline release forgets GpuMask entries
    //    and bumps `outlines.generation()` so CPU handover invalidates cached instances.
    let gen_before_cpu = atlas.outlines.generation();
    atlas.set_backing(AtlasBacking::Cpu);
    assert!(atlas.outlines.generation() > gen_before_cpu, "Cpu fallback must bump outlines generation");
    assert!(!atlas.map.contains_key(&key(10)));
    assert!(!atlas.has_gpu_masks());

    // 3. ACTIVE_SOFT_ROWS (> 256 rows):
    //    - CPU-backed store never evicts or resets at 256 rows.
    let mut cpu_atlas = Atlas::new();
    populate_outline_rows(&mut cpu_atlas, OutlineStore::ACTIVE_SOFT_ROWS + 2);
    let _ = cpu_atlas.reserve(key(20), 16, 16, 0, 12, dummy_fill(1)).expect("reserved");
    assert_eq!(cpu_atlas.take_fills().len(), 1);
    cpu_atlas.begin_frame_with_pins(0, false);
    assert!(cpu_atlas.outlines.rows() > OutlineStore::ACTIVE_SOFT_ROWS);
    assert!(matches!(cpu_atlas.map[&key(20)], Residency::Filled(..)));

    //    - GPU-backed store promotes Filled -> GpuMask at > 256 rows with zero eviction/thrash.
    let mut gpu_atlas = Atlas::new();
    gpu_atlas.set_backing(AtlasBacking::Gpu);
    assert!(!gpu_atlas.outlines.set_backing(OutlineBacking::Gpu));
    populate_outline_rows(&mut gpu_atlas, OutlineStore::ACTIVE_SOFT_ROWS + 2);
    gpu_atlas.outlines.drain_dirty_rects(|_, _, _, _, _| {});
    let g30 = gpu_atlas.reserve(key(30), 16, 16, 0, 12, dummy_fill(1)).expect("reserved");
    assert_eq!(gpu_atlas.take_fills().len(), 1);
    let (resets0, clock0) = (gpu_atlas.resets(), gpu_atlas.clock());
    gpu_atlas.begin_frame_with_pins(1, false);
    assert_eq!(gpu_atlas.outlines.rows(), 0, "GPU soft ceiling must compact OutlineStore");
    assert_eq!(gpu_atlas.resets(), resets0);
    assert_eq!(gpu_atlas.clock(), clock0, "GPU soft-ceiling promotion must not evict warm masks");
    assert!(matches!(gpu_atlas.map[&key(30)], Residency::GpuMask(_)));
    assert_eq!(gpu_atlas.map[&key(30)].mask().map(glyph_coords), Some(glyph_coords(g30)));

    // 4. Overlapping rows_uploaded evicting GpuMask subtracts live_texels and bumps clock + gen.
    gpu_atlas.touch(0, g30.texels());
    let live_before = gpu_atlas.shelf_mut(0).live_texels;
    let gen_before_upload = gpu_atlas.outlines.generation();
    gpu_atlas.rows_uploaded(0, (0, ATLAS_SIZE));
    assert!(!gpu_atlas.map.contains_key(&key(30)));
    assert_eq!(gpu_atlas.shelf_mut(0).live_texels, live_before.saturating_sub(g30.texels()));
    assert!(gpu_atlas.clock() > clock0);
    assert!(gpu_atlas.outlines.generation() > gen_before_upload);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn copy_glyph_mask_reconstructs_promoted_gpu_mask_byte_exact() {
    use crate::outline::{OutlineBacking, OutlineStore, Support};
    use crate::{FontSmoothing, TextStyle, TextSystem};

    let mut cpu = TextSystem::default();
    let mut gpu = TextSystem::default();
    for ts in [&mut cpu, &mut gpu] {
        ts.set_font_smoothing(FontSmoothing::WindfoilChromium);
        ts.atlas.outlines.set_support(Support::Drawn);
    }
    gpu.atlas.set_backing(AtlasBacking::Gpu);
    assert!(!gpu.atlas.outlines.set_backing(OutlineBacking::Gpu));

    let style = TextStyle::new(16.0, 400.0);
    let lc = cpu.layout_rich("Gradient Parity 42!", &[], style, 1.0, None);
    let lg = gpu.layout_rich("Gradient Parity 42!", &[], style, 1.0, None);
    let mut qc = Vec::new();
    let mut qg = Vec::new();
    cpu.glyphs_for_layout(&lc, 1.0, [0.0, 0.0], true, &mut qc);
    gpu.glyphs_for_layout(&lg, 1.0, [0.0, 0.0], true, &mut qg);

    populate_outline_rows(&mut gpu.atlas, OutlineStore::MIN_ROWS + 2);
    gpu.atlas.outlines.drain_dirty_rects(|_, _, _, _, _| {});
    assert!(!gpu.atlas.take_fills().is_empty());
    gpu.rest();
    assert_eq!(gpu.atlas.outlines.rows(), 0);
    assert!(gpu.atlas.has_gpu_masks_on_page(0));

    let (mut mask_cpu, mut mask_gpu) = (Vec::new(), Vec::new());
    let mut compared = 0usize;
    for (c, g) in qc.iter().zip(&qg) {
        let dc = cpu.copy_glyph_mask(c, &mut mask_cpu);
        let dg = gpu.copy_glyph_mask(g, &mut mask_gpu);
        assert_eq!(dg, dc, "promoted GpuMask copy_glyph_mask dimensions must match CPU reference");
        if dc.is_some() {
            assert_eq!(mask_gpu, mask_cpu, "promoted GpuMask bytes must match CPU reference byte-for-byte");
            assert!(mask_gpu.iter().any(|&b| b > 0));
            compared += 1;
        }
    }
    assert!(compared > 0);
}

#[test]
fn coalesced_sparse_uploads_batch_shelf_strips_without_clobbering_gaps_and_keep_capacity_on_evict() {
    let mut atlas = Atlas::new();
    atlas.set_backing(AtlasBacking::Gpu);
    let mut scratch = Vec::new();
    let mut gpu_fb = vec![0u8; (ATLAS_SIZE * 64) as usize];

    // 12 sequential glyphs on shelf 0 coalesce into 1 single writeTexture rect.
    let mut placed = Vec::new();
    for i in 0..12u8 {
        let mask = vec![20 + i * 10; 10 * 12];
        let g = atlas.put(10, 12, &mask, 0, 0).expect("glyph placed");
        placed.push((g, 20 + i * 10));
    }
    let mut rects = Vec::new();
    atlas.drain_sparse_uploads(0, false, &mut scratch, |x, y, w, h, bytes| {
        rects.push((x, y, w, h));
        apply_rect(&mut gpu_fb, x, y, w, h, bytes);
    });
    assert_eq!(rects.len(), 1, "12 adjacent shelf glyphs must coalesce into 1 upload rect");
    for &(g, val) in &placed {
        let off = (u32::from(g.y) * ATLAS_SIZE + u32::from(g.x)) as usize;
        assert_eq!(gpu_fb[off], val, "coalesced glyph pixel must match");
        assert_eq!(gpu_fb[off - 1], 0, "1-px left gutter must stay transparent");
    }

    // A Windfoil GPU fill sitting between two new CPU masks creates a gap -> splits into 2 rects.
    let left = atlas.put(8, 12, &[77u8; 96], 0, 0).expect("left cpu mask");
    let _gpu_mid = atlas.reserve(key(99), 10, 12, 0, 0, dummy_fill(1)).expect("gpu fill gap");
    let right = atlas.put(8, 12, &[88u8; 96], 0, 0).expect("right cpu mask");
    let mut split_rects = Vec::new();
    atlas.drain_sparse_uploads(0, false, &mut scratch, |x, y, w, h, bytes| {
        split_rects.push((x, y, w, h));
        apply_rect(&mut gpu_fb, x, y, w, h, bytes);
    });
    assert_eq!(split_rects.len(), 2, "must split around resident GPU fill gap");
    assert_eq!(gpu_fb[(u32::from(left.y) * ATLAS_SIZE + u32::from(left.x)) as usize], 77);
    assert_eq!(gpu_fb[(u32::from(right.y) * ATLAS_SIZE + u32::from(right.x)) as usize], 88);

    // Evicting page 0 reuses slab and entries capacity with zero heap reallocations on refill.
    let slab_ptr = atlas.sparse.slab.as_ptr();
    let entries_ptr = atlas.sparse.entries.as_ptr();
    let slab_cap = atlas.sparse.slab.capacity();
    let entries_cap = atlas.sparse.entries.capacity();
    atlas.evict_page(0);
    assert_eq!(atlas.sparse.slab.capacity(), slab_cap);
    assert_eq!(atlas.sparse.entries.capacity(), entries_cap);
    for i in 0..12u8 {
        atlas.put(10, 12, &[50 + i; 120], 0, 0).expect("refill glyph");
    }
    assert_eq!(atlas.sparse.slab.as_ptr(), slab_ptr, "slab reused with zero realloc");
    assert_eq!(atlas.sparse.entries.as_ptr(), entries_ptr, "entries reused with zero realloc");
}

#[test]
fn oversized_sparse_mask_splits_into_256kib_row_bands_and_trim_frees_empty_cpu_slots() {
    let mut atlas = Atlas::new();
    // Record a CPU slot before switching to Gpu, then evict so `cpu_slots` is empty with capacity.
    assert!(atlas.put(8, 8, &[5u8; 64], 0, 0).is_some());
    atlas.evict_page(0);
    assert!(atlas.sparse.cpu_slots.is_empty() && atlas.sparse.cpu_slots.capacity() > 0);
    let res_before = atlas.sparse.residency_bytes();
    assert_eq!(res_before.3, res_before.0, "empty sparse page with empty cpu_slots is 100% evictable");
    atlas.trim_unused();
    assert_eq!(atlas.sparse.cpu_slots.capacity(), 0, "trim_unused frees empty cpu_slots capacity");
    assert_eq!(atlas.sparse.heap_bytes(), 0);

    // A single 1024x1024 mask (1026x1026 with 1-px gutters > 256 KiB) must stream in <= 256 KiB bands.
    atlas.set_backing(AtlasBacking::Gpu);
    let mut mask = vec![0u8; 1024 * 1024];
    for row in 0..1024usize {
        mask[row * 1024] = ((row % 251) + 1) as u8;
        mask[row * 1024 + 1023] = (((row + 7) % 251) + 1) as u8;
    }
    let g = atlas.put(1024, 1024, &mask, 0, 0).expect("1024x1024 placed");
    let mut scratch = Vec::new();
    let mut gpu_fb = vec![99u8; (ATLAS_SIZE * 1030) as usize];
    let mut bands = Vec::new();
    atlas.drain_sparse_uploads(0, false, &mut scratch, |x, y, w, h, bytes| {
        assert!(bytes.len() <= 256 * 1024, "each band must stay <= 256 KiB (got {})", bytes.len());
        bands.push((x, y, w, h));
        apply_rect(&mut gpu_fb, x, y, w, h, bytes);
    });
    assert!(bands.len() >= 4, "1026x1026 mask must split across multiple <= 256 KiB row bands");
    assert!(scratch.capacity() <= 256 * 1024, "scratch must never allocate past 256 KiB cap");
    let (gx, gy) = (u32::from(g.x) as usize, u32::from(g.y) as usize);
    // Verify top/bottom/side gutters are zeroed and interior rows match byte-for-byte.
    assert_eq!(gpu_fb[(gy - 1) * ATLAS_SIZE as usize + gx], 0);
    assert_eq!(gpu_fb[(gy + 1024) * ATLAS_SIZE as usize + gx], 0);
    for row in [0usize, 1, 255, 512, 1023] {
        let base = (gy + row) * ATLAS_SIZE as usize + gx;
        assert_eq!(gpu_fb[base - 1], 0, "left gutter row {row}");
        assert_eq!(gpu_fb[base], ((row % 251) + 1) as u8, "first pixel row {row}");
        assert_eq!(gpu_fb[base + 1023], (((row + 7) % 251) + 1) as u8, "last pixel row {row}");
        assert_eq!(gpu_fb[base + 1024], 0, "right gutter row {row}");
    }
}
