//! Unit tests for GPU-backed sparse glyph atlas storage (`AtlasBacking::Gpu`) and zero-shadow
//! Windfoil GPU-filled reservations.

use super::*;
use crate::atlas::fill::{Fill, Residency};
use crate::atlas::{ATLAS_CPU_START_ROWS, GlyphKey};

fn key(glyph: u32) -> GlyphKey {
    GlyphKey {
        font: 1,
        index: 0,
        glyph,
        size: 16f32.to_bits(),
        coords: 0,
        subpx: 0,
        subpy: 0,
        dilation: 0,
        apple: 0,
        skew: 0,
        bold: false,
    }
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
    assert_eq!(rects.len(), 2, "uploaded two tight rects");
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

    // Evicting page 0 drops sparse bytes and gauge to 0 immediately.
    atlas.evict_page(0);
    assert_eq!(atlas.cpu_bytes(), 0);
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
