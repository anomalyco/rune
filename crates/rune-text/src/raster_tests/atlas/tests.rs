use crate::*;
use crate::atlas::*;
use crate::atlas::fill::{Fill, Residency, ResidencyEffect, ResidencyEvent};

#[test]
fn small_menu_bar_label_allocates_at_most_256_kib_in_text_atlas() {
    let mut text = TextSystem::default();
    assert!(text.atlas.data.is_empty(), "unused atlas allocates zero bytes");
    let style = TextStyle::new(13.0, 400.0);
    let layout = text.layout_rich("12:34 PM  82%", &[], style, 2.0, None);
    let mut quads = Vec::new();
    text.glyphs_for_layout(&layout, 2.0, [0.0, 0.0], true, &mut quads);
    assert!(!quads.is_empty(), "label produced glyph quads");
    assert_eq!(
        text.atlas.data.len(),
        ATLAS_CPU_START_ROWS as usize * ATLAS_SIZE as usize,
        "small overlay label must allocate 256 KiB (128 rows), not 4 MiB (got {} bytes)",
        text.atlas.data.len(),
    );
    assert!(text.atlas.pages.is_empty());
}

#[test]
fn cpu_atlas_starts_small_and_grows_in_power_of_two_row_steps_with_intact_pixels() {
    let mut atlas = Atlas::new();
    assert!(atlas.data.is_empty());

    // Place a 2000x80 mask on row 1 -> stays in initial 128-row (256 KiB) allocation.
    let g0 = atlas.put(2000, 80, &vec![41u8; 2000 * 80], 0, 0).expect("first band");
    assert_eq!(g0.page, 0);
    assert_eq!(atlas.data.len(), 128 * ATLAS_SIZE as usize);

    // Next 2000x80 mask wraps to row 82 -> needs row 163 -> doubles to 256 rows (512 KiB).
    let g1 = atlas.put(2000, 80, &vec![82u8; 2000 * 80], 0, 0).expect("second band");
    assert_eq!(g1.page, 0);
    assert_eq!(atlas.data.len(), 256 * ATLAS_SIZE as usize);

    // Cross 256 -> 512 rows (1 MiB).
    let g2 = atlas.put(2000, 150, &vec![123u8; 2000 * 150], 0, 0).expect("third band");
    assert_eq!(g2.page, 0);
    assert_eq!(atlas.data.len(), 512 * ATLAS_SIZE as usize);

    // Cross 512 -> 1024 rows (2 MiB).
    let g3 = atlas.put(2000, 400, &vec![164u8; 2000 * 400], 0, 0).expect("fourth band");
    assert_eq!(g3.page, 0);
    assert_eq!(atlas.data.len(), 1024 * ATLAS_SIZE as usize);

    // Cross 1024 -> 2048 rows (4 MiB).
    let g4 = atlas.put(2000, 600, &vec![205u8; 2000 * 600], 0, 0).expect("fifth band");
    assert_eq!(g4.page, 0);
    assert_eq!(atlas.data.len(), 2048 * ATLAS_SIZE as usize);

    // Every earlier mask kept its exact pixels across all four resizes.
    for (g, want) in [(g0, 41u8), (g1, 82), (g2, 123), (g3, 164), (g4, 205)] {
        let at = ((u32::from(g.y) + u32::from(g.h) / 2) * ATLAS_SIZE + u32::from(g.x) + u32::from(g.w) / 2) as usize;
        assert_eq!(atlas.data[at], want, "mask at y={} corrupted after growth", g.y);
    }

    // Overflow onto secondary page 1: page 1 ALSO starts at 128 rows (256 KiB), not 4 MiB,
    // and grows cleanly to 256 rows (512 KiB) when a second band crosses row 128.
    let fill_tail = atlas.put(2000, 700, &vec![10u8; 2000 * 700], 0, 0).expect("fill page 0 tail");
    assert_eq!(fill_tail.page, 0);
    let p1_a = atlas.put(2000, 80, &vec![211u8; 2000 * 80], 0, 0).expect("page 1 first band");
    assert_eq!(p1_a.page, 1);
    assert_eq!(atlas.pages.len(), 1);
    assert_eq!(atlas.pages[0].data.len(), 128 * ATLAS_SIZE as usize, "secondary page starts at 256 KiB");

    let p1_b = atlas.put(2000, 80, &vec![222u8; 2000 * 80], 0, 0).expect("page 1 second band");
    assert_eq!(p1_b.page, 1);
    assert_eq!(atlas.pages[0].data.len(), 256 * ATLAS_SIZE as usize, "secondary page grows to 512 KiB");
    assert_eq!(atlas.pages[0].data[((u32::from(p1_a.y) + 40) * ATLAS_SIZE + u32::from(p1_a.x) + 10) as usize], 211);
    assert_eq!(atlas.pages[0].data[((u32::from(p1_b.y) + 40) * ATLAS_SIZE + u32::from(p1_b.x) + 10) as usize], 222);

    // resend_rows() stays within each page's allocated CPU rows.
    atlas.resend_rows();
    let (_, p0_hi) = atlas.dirty.expect("page 0 dirty");
    assert!(p0_hi as usize * ATLAS_SIZE as usize <= atlas.data.len());
    let (_, p1_hi) = atlas.pages[0].dirty.expect("page 1 dirty");
    assert!(p1_hi as usize * ATLAS_SIZE as usize <= atlas.pages[0].data.len());
}

fn key(glyph: u32) -> GlyphKey {
    GlyphKey::new(0, 0, glyph, 0, 0, 0, 0, 0, 0, 0, false)
}

fn fill() -> Fill {
    Fill { record: 1, hint: 0, scale: 1.0, radius: 0.0, pen: [0.0; 2], coverage: 0 }
}

fn blanks(atlas: &Atlas) -> usize {
    atlas.map.values().filter(|r| matches!(r, Residency::Blank)).count()
}

#[test]
fn page_evictions_bound_blank_entries() {
    let mut atlas = Atlas::new();
    assert_eq!(atlas.put(2040, 2040, &vec![1; 2040 * 2040], 0, 0).expect("fills page 0").page, 0);
    let kept = atlas.put(8, 8, &[2; 64], 0, 0).expect("page 1 mask");
    assert_eq!(kept.page, 1);
    atlas.map.insert(key(GlyphKey::MAX_GLYPH), Residency::Uploaded(kept));
    let per_round = MAX_BLANKS / 3;
    let mut next = 0;
    for round in 0..8 {
        for _ in 0..per_round {
            atlas.map.insert(key(next), Residency::Blank);
            next += 1;
        }
        atlas.evict_page(0);
        if round == 0 {
            assert_eq!(blanks(&atlas), per_round, "under the bound, an eviction keeps blanks");
        }
        assert!(blanks(&atlas) <= MAX_BLANKS, "round {round}: {} blanks", blanks(&atlas));
        assert!(matches!(atlas.map.get(&key(GlyphKey::MAX_GLYPH)), Some(Residency::Uploaded(g)) if g.page == 1), "another page's mask stays");
    }
    assert!(next as usize > 2 * MAX_BLANKS);
}

fn empty_icons(atlas: &Atlas) -> usize {
    atlas.icons.values().filter(|v| v.is_none()).count()
}

#[test]
fn page_evictions_bound_empty_icon_entries() {
    let mut atlas = Atlas::new();
    assert_eq!(atlas.put(2040, 2040, &vec![1; 2040 * 2040], 0, 0).expect("fills page 0").page, 0);
    let kept = atlas.put(8, 8, &[2; 64], 0, 0).expect("page 1 mask");
    let ik = |icon, size| IconKey { icon: IconCacheKey::Static(icon), size, stroke_scale: crate::icon::stroke_scale::DEFAULT_STROKE_SCALE_Q };
    atlas.icons.insert(ik(usize::MAX, 0), Some(kept));
    atlas.icons.insert(ik(usize::MAX, 1), None);
    let per_round = MAX_EMPTY_ICONS / 3;
    let mut next = 0;
    for round in 0..8 {
        for _ in 0..per_round {
            atlas.icons.insert(ik(next, 0), None);
            next += 1;
        }
        atlas.evict_page(0);
        if round == 0 {
            assert_eq!(empty_icons(&atlas), per_round + 1, "under the bound, an eviction keeps empty icons");
        }
        assert!(empty_icons(&atlas) <= MAX_EMPTY_ICONS, "round {round}: {} empty icons", empty_icons(&atlas));
        assert!(matches!(atlas.icons.get(&ik(usize::MAX, 0)), Some(Some(g)) if g.page == 1), "another page's icon stays");
    }
    assert!(next > 2 * MAX_EMPTY_ICONS);
}

#[test]
fn resend_page_marks_that_page_and_leaves_the_others_clean() {
    let mut atlas = Atlas::new();
    assert_eq!(atlas.put(2040, 2040, &vec![1; 2040 * 2040], 0, 0).expect("fills page 0").page, 0);
    let p1 = atlas.put(16, 16, &[2; 256], 0, 0).expect("page 1 mask");
    assert_eq!(p1.page, 1);
    atlas.take_dirty_rect(0).expect("page 0 placed a mask");
    atlas.take_dirty_rect(1).expect("page 1 placed a mask");
    assert!(atlas.dirty.is_none() && atlas.pages[0].dirty.is_none(), "both uploaded");

    atlas.resend_page(0);
    let rect = atlas.take_dirty_rect(0).expect("page 0 resent");
    assert_eq!((rect.0, rect.2), (0, ATLAS_SIZE), "a new texture takes its rows at full width");
    assert_eq!((rect.1, rect.3), (0, atlas.page_rows(0)));
    assert!(atlas.pages[0].dirty.is_none(), "page 1 keeps what it uploaded");
    assert!(atlas.take_dirty_rect(1).is_none());

    atlas.resend_page(1);
    assert!(atlas.dirty.is_none(), "and the other way round");
    assert_eq!(atlas.pages[0].dirty, Some((0, atlas.page_rows(1))));
}

#[test]
fn a_page_zero_resend_refills_its_gpu_masks_and_leaves_other_pages_alone() {
    let mut atlas = Atlas::new();
    // A GPU-filled mask on page 0, a band of page 0 filled beside it, then page 1's room is gone
    // (a full-width mask and a small one), so the last GPU fill lands on page 1 too.
    let a = atlas.reserve(key(1), 8, 8, 0, 0, fill()).expect("page 0 mask");
    assert_eq!(a.page, 0);
    assert_eq!(atlas.put(2040, 2030, &vec![3; 2040 * 2030], 0, 0).expect("page 0 band").page, 0);
    assert_eq!(atlas.put(8, 8, &[4; 64], 0, 0).expect("page 1 mask").page, 1);
    let b = atlas.reserve(key(2), 8, 8, 0, 0, fill()).expect("page 1 mask");
    assert_eq!(b.page, 1);
    assert_eq!(atlas.take_fills().len(), 2, "both pages ran their fills");
    assert!(matches!(atlas.map[&key(1)], Residency::Filled(..)));
    assert!(matches!(atlas.map[&key(2)], Residency::Filled(..)));
    atlas.take_dirty_rect(0);
    atlas.take_dirty_rect(1);

    // Page 0's texture grows: its rows go up again, and the masks they hold are filled again.
    atlas.resend_page(0);
    let rect = atlas.take_dirty_rect(0).expect("page 0 resent");
    assert_eq!((rect.1, rect.3), (0, atlas.page_rows(0)));
    atlas.rows_uploaded(0, (rect.1, rect.3));
    assert!(matches!(atlas.map[&key(1)], Residency::Pending(..)), "page 0's mask is filled again");
    assert!(atlas.fills[0] == [key(1)]);
    assert!(matches!(atlas.map[&key(2)], Residency::Filled(..)), "page 1's mask keeps its texels");
    assert!(atlas.fills.get(1).is_none_or(Vec::is_empty));
    assert!(atlas.has_pending_fills());
}

#[test]
fn dirty_rects_track_the_written_columns_and_fall_back_to_full_rows() {
    let mut atlas = Atlas::new();
    let a = atlas.put(10, 6, &[1; 60], 0, 0).unwrap();
    assert_eq!(atlas.take_dirty_rect(0), Some((u32::from(a.x) - 1, u32::from(a.y) - 1, u32::from(a.x + a.w) + 1, u32::from(a.y + a.h) + 1)));
    assert!(atlas.dirty.is_none() && atlas.take_dirty_rect(0).is_none());

    let b = atlas.put(20, 4, &[2; 80], 0, 0).unwrap();
    let c = atlas.put(6, 8, &[3; 48], 0, 0).unwrap();
    let rect = atlas.take_dirty_rect(0).expect("both masks");
    assert_eq!((rect.0, rect.2), (u32::from(b.x.min(c.x)) - 1, u32::from((b.x + b.w).max(c.x + c.w)) + 1), "the union's columns");
    assert_eq!((rect.1, rect.3), (u32::from(b.y.min(c.y)) - 1, u32::from((b.y + b.h).max(c.y + c.h)) + 1), "and rows");

    let (slot, _) = atlas.put_bordered(12, &[4; 144]).unwrap();
    assert_eq!(
        atlas.take_dirty_rect(0),
        Some((u32::from(slot.x) - 1, u32::from(slot.y) - 1, u32::from(slot.x + slot.w) + 1, u32::from(slot.y + slot.h) + 1)),
        "an icon slot marks its apron too",
    );

    atlas.resend_rows();
    let rect = atlas.take_dirty_rect(0).expect("a new texture");
    assert_eq!((rect.0, rect.2, rect.1, rect.3), (0, ATLAS_SIZE, 0, atlas.page_rows(0)));

    // A caller replacing the CPU copy sets only the rows: they go up at full width.
    atlas.dirty = Some((5, 9));
    assert_eq!(atlas.take_dirty_rect(0), Some((0, 5, ATLAS_SIZE, 9)));

    // A renderer's first upload widens what is marked to every placed row, keeping a caller's
    // rows past them, and takes no rectangle for them.
    atlas.dirty = Some((5, 9));
    atlas.widen_dirty_rows();
    assert_eq!(atlas.take_dirty_rect(0), Some((0, 0, ATLAS_SIZE, atlas.page_rows(0))));
    atlas.dirty = Some((40, 90));
    atlas.widen_dirty_rows();
    assert_eq!(atlas.take_dirty_rect(0).map(|r| (r.1, r.3)), Some((0, 90)));
}

#[test]
fn direct_dirty_mutation_widens_to_full_width_on_both_pages() {
    let mut atlas = Atlas::new();
    // Fill page 0 and open page 1, then drain both.
    assert_eq!(atlas.put(2040, 2040, &vec![1; 2040 * 2040], 0, 0).unwrap().page, 0);
    assert_eq!(atlas.put(12, 12, &[2; 144], 0, 0).unwrap().page, 1);
    let _ = atlas.take_dirty_rect(0);
    let _ = atlas.take_dirty_rect(1);
    assert!(atlas.dirty.is_none() && atlas.pages[0].dirty.is_none());

    // Direct mutation on clean page 0 or page 1 widens to full width.
    atlas.dirty = Some((5, 9));
    assert_eq!(atlas.take_dirty_rect(0), Some((0, 5, ATLAS_SIZE, 9)));
    atlas.pages[0].dirty = Some((3, 11));
    assert_eq!(atlas.take_dirty_rect(1), Some((0, 3, ATLAS_SIZE, 11)));

    // Expanding dirty rows past a tracked put rect also widens to full width.
    let g = atlas.put(10, 6, &[3; 60], 0, 0).unwrap();
    let p = usize::from(g.page);
    let hi = u32::from(g.y + g.h) + 20;
    if p == 0 {
        atlas.dirty = Some((0, hi));
    } else {
        atlas.pages[p - 1].dirty = Some((0, hi));
    }
    assert_eq!(atlas.take_dirty_rect(p), Some((0, 0, ATLAS_SIZE, hi)));
}

#[test]
fn put_after_resend_or_direct_dirty_keeps_full_width() {
    let mut atlas = Atlas::new();
    let _ = atlas.put(10, 10, &[1; 100], 0, 0).unwrap();
    let _ = atlas.take_dirty_rect(0);

    // resend_rows() marks full width with dirty_rect = None. A subsequent narrow put whose rows
    // cover the resent rows must NOT narrow the upload back to only the put's columns.
    atlas.resend_rows();
    let g = atlas.put(10, 20, &[2; 200], 0, 0).unwrap();
    assert_eq!(g.page, 0);
    let rect = atlas.take_dirty_rect(0).expect("dirty");
    assert_eq!((rect.0, rect.2), (0, ATLAS_SIZE), "put after resend_rows must stay full width: {rect:?}");

    // Same when an external caller sets atlas.dirty directly before a put covering those rows.
    atlas.dirty = Some((2, 6));
    let _ = atlas.put(10, 30, &[3; 300], 0, 0).unwrap();
    let rect = atlas.take_dirty_rect(0).expect("dirty");
    assert_eq!((rect.0, rect.2), (0, ATLAS_SIZE), "put after direct dirty must stay full width: {rect:?}");

    // Same when an external caller widens dirty after a narrow put, then another put covers those rows.
    let _ = atlas.put(8, 8, &[4; 64], 0, 0).unwrap();
    atlas.dirty = Some((0, 80));
    let _ = atlas.put(8, 80, &[5; 640], 0, 0).unwrap();
    let rect = atlas.take_dirty_rect(0).expect("dirty");
    assert_eq!((rect.0, rect.2), (0, ATLAS_SIZE), "put after external dirty expansion must stay full width: {rect:?}");
}

#[test]
fn mark_dirty_rect_tracks_columns_across_pages_and_clamps_bounds() {
    let mut atlas = Atlas::new();
    // Empty/inverted rect or out-of-range page is a no-op.
    atlas.mark_dirty_rect(0, (20, 4, 20, 12));
    atlas.mark_dirty_rect(0, (30, 4, 10, 12));
    atlas.mark_dirty_rect(0, (10, 12, 20, 12));
    atlas.mark_dirty_rect(1, (10, 4, 20, 12));
    assert!(atlas.dirty.is_none());

    // Tracks columns on page 0 and unions with put().
    atlas.mark_dirty_rect(0, (100, 10, 140, 24));
    assert_eq!(atlas.dirty, Some((10, 24)));
    let g = atlas.put(10, 6, &[1; 60], 0, 0).unwrap();
    assert_eq!(g.page, 0);
    assert_eq!(
        atlas.take_dirty_rect(0),
        Some(((u32::from(g.x) - 1).min(100), (u32::from(g.y) - 1).min(10), (u32::from(g.x + g.w) + 1).max(140), (u32::from(g.y + g.h) + 1).max(24))),
    );

    // Clamps out-of-bounds coordinates to ATLAS_SIZE.
    atlas.mark_dirty_rect(0, (1900, 5, ATLAS_SIZE + 50, ATLAS_SIZE + 50));
    assert_eq!(atlas.take_dirty_rect(0), Some((1900, 5, ATLAS_SIZE, ATLAS_SIZE)));

    // Direct clearing of atlas.dirty = None resets stale dirty_rect on the next mark_dirty_rect.
    atlas.mark_dirty_rect(0, (2, 2, 10, 10));
    atlas.dirty = None;
    atlas.mark_dirty_rect(0, (40, 20, 60, 30));
    assert_eq!(atlas.take_dirty_rect(0), Some((40, 20, 60, 30)));

    // Secondary page 1 tracks its own dirty_rect independently.
    let mut atlas = Atlas::new();
    assert_eq!(atlas.put(2040, 2040, &vec![1; 2040 * 2040], 0, 0).unwrap().page, 0);
    assert_eq!(atlas.put(12, 12, &[2; 144], 0, 0).unwrap().page, 1);
    let _ = atlas.take_dirty_rect(0);
    let _ = atlas.take_dirty_rect(1);
    atlas.mark_dirty_rect(1, (50, 8, 90, 22));
    assert!(atlas.dirty.is_none());
    assert_eq!(atlas.pages[0].dirty, Some((8, 22)));
    assert_eq!(atlas.take_dirty_rect(1), Some((50, 8, 90, 22)));

    // mark_dirty_rect after resend_page keeps full width.
    atlas.resend_page(1);
    atlas.mark_dirty_rect(1, (50, 0, 90, 40));
    assert_eq!(atlas.take_dirty_rect(1), Some((0, 0, ATLAS_SIZE, 40)));
}

/// Applying each page's tracked rectangle to a shadow copy of the page leaves the same texels as
/// the full-width row uploads it replaced, through masks, icon rewrites, evictions and resends.
#[test]
fn rectangle_uploads_leave_the_same_texels_as_full_width_rows() {
    const PAGE: usize = ATLAS_SIZE as usize;
    fn grow(atlas: &Atlas, page: usize, shadow: &mut Vec<u8>) {
        let len = if page == 0 { atlas.data.len() } else { atlas.pages[page - 1].data.len() };
        if shadow.len() < len { shadow.resize(len, 0); }
    }
    /// dev's upload: each page's dirty rows, at full width.
    fn upload_rows(atlas: &mut Atlas, page: usize, shadow: &mut Vec<u8>) {
        grow(atlas, page, shadow);
        let dirty = if page == 0 { atlas.dirty.take() } else { atlas.pages[page - 1].dirty.take() };
        let data = atlas.page_data(page).expect("page");
        if let Some((y0, y1)) = dirty {
            shadow[y0 as usize * PAGE..y1 as usize * PAGE].copy_from_slice(&data[y0 as usize * PAGE..y1 as usize * PAGE]);
        }
    }
    fn upload_rects(atlas: &mut Atlas, page: usize, shadow: &mut Vec<u8>) {
        grow(atlas, page, shadow);
        let rect = atlas.take_dirty_rect(page);
        let data = atlas.page_data(page).expect("page");
        if let Some((x0, y0, x1, y1)) = rect {
            for y in y0..y1 {
                let start = y as usize * PAGE + x0 as usize;
                shadow[start..start + (x1 - x0) as usize].copy_from_slice(&data[start..start + (x1 - x0) as usize]);
            }
        }
    }

    let (mut rects, mut rows) = (Atlas::new(), Atlas::new());
    let (mut rect_shadow, mut row_shadow) = (Vec::new(), Vec::new());
    type AtlasOp = fn(&mut Atlas, &mut Option<(AtlasGlyph, u64)>);
    let (mut rect_slot, mut row_slot): (Option<(AtlasGlyph, u64)>, Option<(AtlasGlyph, u64)>) = (None, None);
    let ops: [AtlasOp; 8] = [
        |a, _| { a.put(9, 7, &[1; 63], 0, 0).unwrap(); },
        |a, _| { a.put(120, 5, &[2; 600], 0, 0).unwrap(); },
        |a, slot| { *slot = Some(a.put_bordered(12, &[3; 144]).unwrap()); },
        |a, slot| {
            let (s, epoch) = slot.expect("a slot");
            let _ = a.write_bordered(s, epoch, 12, &[5; 144]);
        },
        |a, _| a.evict_page(0),
        |a, _| a.resend_page(0),
        |a, _| a.resend_rows(),
        |a, _| a.dirty = Some((0, 40)),
    ];
    for round in 0..2 {
        for (i, op) in ops.iter().enumerate() {
            // Each side keeps its own slot and page generation so `write_bordered` matches.
            op(&mut rects, &mut rect_slot);
            op(&mut rows, &mut row_slot);
            for page in 0..rects.page_count() {
                upload_rows(&mut rows, page, &mut row_shadow);
                upload_rects(&mut rects, page, &mut rect_shadow);
            }
            assert_eq!(rect_shadow, row_shadow, "round {round} op {i}");
        }
    }
}

#[test]
fn cpu_row_uploads_skip_the_scan_until_a_mask_is_gpu_filled() {
    let mut atlas = Atlas::new();
    atlas.outlines = crate::outline::OutlineStore::from_texels(vec![[0; 4], [1, 0, 0, 0]]);
    let a = atlas.put(8, 8, &[7; 64], 0, 0).unwrap();
    atlas.map.insert(key(1), Residency::Uploaded(a));
    atlas.map.insert(key(2), Residency::Blank);
    let gen0 = atlas.upload_gen;
    atlas.rows_uploaded(0, (0, ATLAS_SIZE));
    assert!(!atlas.outline_fills, "CPU masks only: nothing to scan for");
    assert_eq!(atlas.upload_gen, gen0 + 1, "an upload still counts");
    assert!(!atlas.has_pending_fills());

    let g = atlas.reserve(key(3), 8, 8, 0, 0, fill()).unwrap();
    assert!(atlas.outline_fills);
    assert_eq!(atlas.take_fills().len(), 1);
    assert!(matches!(atlas.map[&key(3)], Residency::Filled(..)));
    // Rows below it, or another page, leave it filled.
    atlas.rows_uploaded(0, (u32::from(g.y + g.h) + 1, ATLAS_SIZE));
    atlas.rows_uploaded(1, (0, ATLAS_SIZE));
    assert!(!atlas.has_pending_fills());
    assert!(matches!(atlas.map[&key(3)], Residency::Filled(..)));
    // Rows over it bring the page's zeros back: it's filled again.
    atlas.rows_uploaded(0, (u32::from(g.y), u32::from(g.y) + 1));
    assert!(matches!(atlas.map[&key(3)], Residency::Pending(..)));
    assert!(atlas.fills[0] == [key(3)]);
    assert!(matches!(atlas.map[&key(1)], Residency::Uploaded(_)));

    // Filled on the CPU it uploads like any other mask: the next scan finds none and stops.
    assert_eq!(atlas.take_cpu_fills().len(), 1);
    atlas.rows_uploaded(0, (0, ATLAS_SIZE));
    assert!(!atlas.outline_fills);
    assert!(matches!(atlas.map[&key(3)], Residency::Uploaded(_)));
    assert!(!atlas.has_pending_fills());
}

#[test]
fn evicting_or_forgetting_the_last_gpu_fill_stops_the_scan() {
    let mut atlas = Atlas::new();
    atlas.reserve(key(1), 8, 8, 0, 0, fill()).unwrap();
    atlas.evict_page(1);
    assert!(atlas.outline_fills, "another page's eviction keeps it");
    atlas.evict_page(0);
    assert!(!atlas.outline_fills);
    assert!(atlas.map.is_empty());

    atlas.reserve(key(2), 8, 8, 0, 0, fill()).unwrap();
    let a = atlas.put(8, 8, &[7; 64], 0, 0).unwrap();
    atlas.map.insert(key(3), Residency::Uploaded(a));
    atlas.forget_outline_masks();
    assert!(!atlas.outline_fills);
    assert_eq!(atlas.map.len(), 1);
}

/// `rows_uploaded` as it was before it could skip: every entry stepped on every upload.
fn rows_uploaded_scanning(atlas: &mut Atlas, page: usize, rows: (u32, u32)) {
    atlas.upload_gen = atlas.upload_gen.wrapping_add(1).max(1);
    let event = ResidencyEvent::RowsUploaded { page: page as u16, rows };
    let mut queued = Vec::new();
    let mut evicted = Vec::new();
    for (key, entry) in atlas.map.iter_mut() {
        for effect in entry.step(event) {
            match effect {
                ResidencyEffect::Queue => queued.push(*key),
                ResidencyEffect::Evict => evicted.push(*key),
            }
        }
    }
    if !evicted.is_empty() {
        for key in evicted {
            atlas.map.remove(&key);
        }
        atlas.clock += 1;
    }
    for key in queued {
        if atlas.fills.len() <= page {
            atlas.fills.resize_with(page + 1, Vec::new);
        }
        atlas.fills[page].push(key);
    }
}

type Summary = (Vec<(u32, u8, [u32; 3])>, Vec<Vec<u32>>, u64);

fn summary(atlas: &Atlas) -> Summary {
    let mut entries: Vec<_> = atlas.map.iter().map(|(k, r)| {
        let (tag, g) = match *r {
            Residency::Blank => (0, None),
            Residency::Uploaded(g) => (1, Some(g)),
            Residency::Pending(g, _) => (2, Some(g)),
            Residency::Filled(g, _) => (3, Some(g)),
            Residency::GpuMask(g) => (4, Some(g)),
        };
        (k.glyph(), tag, g.map_or([0; 3], |g| [u32::from(g.page), u32::from(g.x), u32::from(g.y)]))
    }).collect();
    entries.sort_unstable();
    let fills = atlas.fills.iter().map(|q| { let mut g: Vec<u32> = q.iter().map(|k| k.glyph()).collect(); g.sort_unstable(); g }).collect();
    (entries, fills, atlas.upload_gen)
}

/// Every sequence of up to five atlas operations: uploads that may skip their scan leave the
/// atlas as uploads that always scan do, and the scan is skipped only with no GPU fill in it.
#[test]
fn skipping_upload_scans_matches_scanning_every_upload() {
    const OPS: u32 = 9;
    const LEN: u32 = 5;
    for code in 0..OPS.pow(LEN) {
        let (mut fast, mut scan) = (Atlas::new(), Atlas::new());
        // Zeroed by the allocator rather than grown a byte at a time in a debug build.
        for atlas in [&mut fast, &mut scan] {
            atlas.data = vec![0; (ATLAS_CPU_START_ROWS * ATLAS_SIZE) as usize];
            atlas.outlines = crate::outline::OutlineStore::from_texels(vec![[0; 4], [1, 0, 0, 0]]);
        }
        let mut ops = Vec::new();
        for i in 0..LEN {
            let op = code / OPS.pow(i) % OPS;
            ops.push(op);
            for (atlas, scanning) in [(&mut fast, false), (&mut scan, true)] {
                match op {
                    0 => {
                        let g = atlas.put(8, 8, &[7; 64], 0, 0).unwrap();
                        atlas.map.insert(key(i), Residency::Uploaded(g));
                    }
                    1 => { atlas.map.insert(key(i), Residency::Blank); }
                    2 => { atlas.reserve(key(i), 8, 8, 0, 0, fill()).unwrap(); }
                    3 => { atlas.take_fills(); }
                    4 => { atlas.take_cpu_fills(); }
                    5 if scanning => rows_uploaded_scanning(atlas, 0, (0, ATLAS_SIZE)),
                    5 => atlas.rows_uploaded(0, (0, ATLAS_SIZE)),
                    6 => atlas.evict_page(0),
                    7 => atlas.forget_outline_masks(),
                    _ => atlas.refill_gpu_masks(),
                }
            }
            assert!(summary(&fast) == summary(&scan), "ops {ops:?}");
            assert!(fast.outline_fills || !fast.map.values().any(Residency::outline_filled), "ops {ops:?}");
        }
    }
}

#[test]
fn released_masks_free_every_page_and_no_old_slot_matches_again() {
    let mut atlas = Atlas::new();
    atlas.outlines.set_support(crate::outline::Support::Drawn);
    atlas.outlines.limit_rows(64);
    let _ = atlas.outlines.hint([1.0; 11]);
    assert!(atlas.outlines.has_records());

    // Place bordered slots and entries on page 0 and page 1.
    let (slot0, gen0) = atlas.put_bordered(12, &[7; 144]).expect("page 0 slot");
    assert_eq!(slot0.page, 0);
    let g0 = atlas.reserve(key(1), 8, 8, 0, 0, fill()).expect("page 0 gpu fill");
    assert_eq!(g0.page, 0);
    let fill0 = atlas.put(2040, 2020, &vec![3; 2040 * 2020], 0, 0).expect("fills page 0");
    assert_eq!(fill0.page, 0);
    let (slot1, gen1) = atlas.put_bordered(12, &[9; 144]).expect("page 1 slot");
    assert_eq!(slot1.page, 1);
    let ik = IconKey { icon: IconCacheKey::Static(1), size: 12, stroke_scale: crate::icon::stroke_scale::DEFAULT_STROKE_SCALE_Q };
    atlas.icons.insert(ik, Some(slot1));
    assert_eq!(atlas.page_count(), 2);
    assert!(atlas.has_pending_fills());

    let clock_before = atlas.clock();
    atlas.release_masks();

    // One empty page left; every backing allocation and map is freed while outline config stays.
    assert_eq!(atlas.page_count(), 1);
    assert!(atlas.data.is_empty() && atlas.data.capacity() == 0);
    assert!(atlas.pages.is_empty() && atlas.pages.capacity() == 0);
    assert!(atlas.dirty.is_none());
    assert!(atlas.take_dirty_rect(0).is_none());
    assert_eq!(atlas.glyph_entries(), 0);
    assert!(atlas.icons.is_empty());
    assert!(!atlas.has_pending_fills());
    assert!(!atlas.outline_fills);
    assert!(!atlas.outlines.has_records());
    assert_eq!(atlas.outlines.rows(), 0);
    assert!(atlas.outlines.used_texels().is_empty());
    assert_eq!(atlas.outlines.support(), crate::outline::Support::Drawn);
    assert!(atlas.clock() > clock_before);

    // Invalidating an empty released atlas leaves no bogus zero-row dirty uploads.
    atlas.invalidate();
    assert!(atlas.take_dirty_rect(0).is_none());
    assert!(atlas.outlines.take_dirty().is_none());

    // Stale slots on both pages are refused before the pages exist again.
    assert!(!atlas.write_bordered(slot0, gen0, 12, &[1; 144]), "stale page 0 slot refused while empty");
    assert!(!atlas.write_bordered(slot1, gen1, 12, &[1; 144]), "stale page 1 slot refused while absent");

    // Re-populate page 0 and open page 1 again.
    let (fresh0, fresh_gen0) = atlas.put_bordered(12, &[5; 144]).expect("fresh page 0 slot");
    assert_eq!(fresh0.page, 0);
    assert_ne!(fresh_gen0, gen0);
    assert_eq!(atlas.put(2040, 2020, &vec![4; 2040 * 2020], 0, 0).expect("refills page 0").page, 0);
    let (fresh1, fresh_gen1) = atlas.put_bordered(12, &[6; 144]).expect("fresh page 1 slot");
    assert_eq!(fresh1.page, 1);
    assert_ne!(fresh_gen1, gen1);
    assert_eq!(atlas.page_count(), 2);

    // Stale slots from before release are still refused after both pages exist again.
    assert!(!atlas.write_bordered(slot0, gen0, 12, &[2; 144]), "stale page 0 slot refused after recreation");
    assert!(!atlas.write_bordered(slot1, gen1, 12, &[2; 144]), "stale page 1 slot refused after recreation");
    assert!(atlas.write_bordered(fresh0, fresh_gen0, 12, &[8; 144]), "fresh page 0 slot writes in place");
    assert!(atlas.write_bordered(fresh1, fresh_gen1, 12, &[8; 144]), "fresh page 1 slot writes in place");

    // Pushing into the released outline store starts at record 1 (never 0) and marks dirty rows.
    let hint = atlas.outlines.hint([2.0; 11]);
    assert_eq!(hint, 1);
    assert!(atlas.outlines.has_records());
    assert!(atlas.outlines.take_dirty().is_some());
}

#[test]
fn text_system_release_masks_frees_caches_and_keeps_compiled_icon_animations() {
    static ANIM_ICON: Icon = Icon {
        name: "release-test-spinner",
        view: 24.0,
        body: r#"<svg viewBox="0 0 24 24"><circle cx="12" cy="12" r="6" fill="currentColor"><animate attributeName="opacity" values="0.2;1;0.2" dur="1s" repeatCount="indefinite"/></circle></svg>"#,
    };

    let mut text = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);
    let layout = text.layout_rich("Release masks test", &[], style, 2.0, None);
    let mut quads = Vec::new();
    text.glyphs_in_band_cached(&layout, [0.0, 0.0], 1.0, false, 0.0..100.0, &mut quads);
    assert!(!quads.is_empty());
    assert!(!text.atlas.data.is_empty());
    assert!(layout.has_inline_mask_stamp());

    // Seed a colour glyph entry and an animated icon slot.
    let px = rune_image::pixels::Pixels::new();
    px.set(4, 4, vec![255; 64]);
    text.raster.color_pixels.push(px);
    text.raster.color_glyphs.insert(key(77), ColorGlyph { index: 1, used: true, left: 0, top: 0, w: 4, h: 4 });
    text.raster.color_bytes = 64;

    assert_eq!(text.icon_kind(&ANIM_ICON), IconKind::AnimatedMono);
    assert!(text.has_animated_icons());
    let first_anim = text
        .animated_icon_quad(&ANIM_ICON, (24, 24.0), [0.0, 0.0], Facing::Upright, 0.0, 0.0, 1)
        .expect("animated icon placed");
    assert!(text.icon_anim_slots_ready(&ANIM_ICON, (24, 24.0), Facing::Upright, 1));

    text.release_masks();

    assert!(text.atlas.data.is_empty());
    assert_eq!(text.atlas.glyph_entries(), 0);
    // Next paint invalidates stale inline masks via bumped global_clock.
    assert!(text.raster.color_glyphs.is_empty());
    assert!(text.raster.color_pixels.is_empty());
    assert_eq!(text.raster.color_bytes, 0);
    assert!(!text.icon_anim_slots_ready(&ANIM_ICON, (24, 24.0), Facing::Upright, 1));
    // Compiled icon animation and classification stay intact.
    assert!(text.has_animated_icons());
    assert_eq!(text.icon_kind(&ANIM_ICON), IconKind::AnimatedMono);

    // Next draw re-populates glyphs and animated icon slots cleanly.
    quads.clear();
    text.glyphs_in_band_cached(&layout, [0.0, 0.0], 1.0, false, 0.0..100.0, &mut quads);
    assert!(!quads.is_empty());
    assert!(!text.atlas.data.is_empty());
    let second_anim = text
        .animated_icon_quad(&ANIM_ICON, (24, 24.0), [0.0, 0.0], Facing::Upright, 0.0, 0.0, 1)
        .expect("animated icon re-placed");
    assert_eq!(second_anim.quad.rect, first_anim.quad.rect);
    assert!(text.icon_anim_slots_ready(&ANIM_ICON, (24, 24.0), Facing::Upright, 1));
}

#[test]
fn explicit_dirty_rows_survive_invalidate_resend_rows_and_resend_page() {
    // 1. Explicit rows only, no shelf placement (repro from #4076).
    let mut atlas = Atlas::new();
    atlas.data.resize((ATLAS_SIZE * ATLAS_SIZE) as usize, 0);
    for y in 300..320usize {
        atlas.data[y * ATLAS_SIZE as usize..][..8].fill(255);
    }
    assert!(atlas.resident_caches.insert(7, 42).is_none());
    atlas.outlines.set_support(crate::outline::Support::Drawn);
    assert_eq!(atlas.outlines.hint([1.0; 11]), 1);
    assert!(atlas.outlines.take_dirty().is_some());

    atlas.dirty = Some((300, 320));
    assert_eq!(atlas.page_rows(0), 320);
    atlas.invalidate();
    assert_eq!(atlas.dirty, Some((300, 320)));
    assert_eq!(atlas.page_rows(0), 320);
    assert!(atlas.resident_caches.is_empty(), "invalidate still clears resident caches");
    assert!(atlas.outlines.take_dirty().is_some(), "invalidate still marks outlines dirty");
    assert_eq!(atlas.take_dirty_rect(0), Some((0, 300, ATLAS_SIZE, 320)));
    assert_eq!(atlas.page_rows(0), 0);

    // 2. Same for resend_rows() and resend_page(0) without shelf placements.
    atlas.dirty = Some((300, 320));
    atlas.resend_rows();
    assert_eq!(atlas.dirty, Some((300, 320)));
    assert_eq!(atlas.take_dirty_rect(0), Some((0, 300, ATLAS_SIZE, 320)));

    atlas.dirty = Some((300, 320));
    atlas.resend_page(0);
    assert_eq!(atlas.dirty, Some((300, 320)));
    assert_eq!(atlas.take_dirty_rect(0), Some((0, 300, ATLAS_SIZE, 320)));

    // 3. Consecutive calls are idempotent and preserve full-width upload.
    atlas.dirty = Some((300, 320));
    atlas.invalidate();
    atlas.invalidate();
    atlas.resend_rows();
    atlas.resend_rows();
    atlas.resend_page(0);
    assert_eq!(atlas.dirty, Some((300, 320)));
    assert_eq!(atlas.take_dirty_rect(0), Some((0, 300, ATLAS_SIZE, 320)));

    // 4. Explicit rows combined with shelf placement union cleanly (both above and inside shelf).
    let mut mixed = Atlas::new();
    let g = mixed.put(12, 10, &[9; 120], 0, 0).expect("shelf mask");
    let shelf_hi = u32::from(g.y + g.h) + 1;
    assert_eq!(mixed.take_dirty_rect(0), Some((0, 0, 14, shelf_hi)));

    mixed.dirty = Some((300, 320));
    assert_eq!(mixed.page_rows(0), 320);
    mixed.invalidate();
    assert_eq!(mixed.dirty, Some((0, 320)));
    assert_eq!(mixed.take_dirty_rect(0), Some((0, 0, ATLAS_SIZE, 320)));

    mixed.dirty = Some((2, 6));
    assert_eq!(mixed.page_rows(0), shelf_hi);
    mixed.resend_rows();
    assert_eq!(mixed.dirty, Some((0, shelf_hi)));
    assert_eq!(mixed.take_dirty_rect(0), Some((0, 0, ATLAS_SIZE, shelf_hi)));

    // Narrow put followed by external dirty overwrite and resend_page(0) uploads full union.
    let g2 = mixed.put(8, 8, &[5; 64], 0, 0).expect("second shelf mask");
    assert_eq!(g2.page, 0);
    mixed.dirty = Some((400, 440));
    mixed.resend_page(0);
    assert_eq!(mixed.dirty, Some((0, 440)));
    assert_eq!(mixed.take_dirty_rect(0), Some((0, 0, ATLAS_SIZE, 440)));
}

#[test]
fn empty_atlas_stays_clean_and_lazy_across_invalidate_and_resend() {
    let mut atlas = Atlas::new();
    atlas.invalidate();
    atlas.resend_rows();
    atlas.resend_page(0);
    atlas.resend_page(99);
    assert!(atlas.dirty.is_none());
    assert!(atlas.data.is_empty(), "lazy first-page CPU allocation must stay untouched");
    assert_eq!(atlas.page_rows(0), 0);
    assert_eq!(atlas.page_rows(99), 0);
    assert!(atlas.take_dirty_rect(0).is_none());
}

#[test]
fn multipage_explicit_dirty_rows_survive_invalidate_and_resend_page_is_scoped() {
    let mut atlas = Atlas::new();
    assert_eq!(atlas.put(2040, 2040, &vec![1; 2040 * 2040], 0, 0).expect("page 0").page, 0);
    let p1 = atlas.put(16, 16, &[2; 256], 0, 0).expect("page 1");
    assert_eq!(p1.page, 1);
    let p0_hi = atlas.page_rows(0);
    let p1_hi = atlas.page_rows(1);
    assert!(atlas.take_dirty_rect(0).is_some());
    assert!(atlas.take_dirty_rect(1).is_some());

    // resend_page(1) widens page 1 with its explicit rows and leaves page 0's narrow rect intact.
    atlas.mark_dirty_rect(0, (10, 4, 24, 12));
    atlas.pages[0].dirty = Some((500, 560));
    assert_eq!(atlas.page_rows(1), 560);
    atlas.resend_page(1);
    assert_eq!(atlas.pages[0].dirty, Some((0, 560)));
    assert_eq!(atlas.take_dirty_rect(0), Some((10, 4, 24, 12)));
    assert_eq!(atlas.take_dirty_rect(1), Some((0, 0, ATLAS_SIZE, 560)));

    // resend_page(0) widens page 0 and leaves page 1's narrow rect intact.
    atlas.dirty = Some((20, 40));
    atlas.mark_dirty_rect(1, (30, 6, 50, 14));
    atlas.resend_page(0);
    assert_eq!(atlas.dirty, Some((0, p0_hi)));
    assert_eq!(atlas.take_dirty_rect(1), Some((30, 6, 50, 14)));
    assert_eq!(atlas.take_dirty_rect(0), Some((0, 0, ATLAS_SIZE, p0_hi)));

    // invalidate() preserves explicit rows past shelf on page 1 alongside page 0's used rows.
    atlas.pages[0].dirty = Some((700, 740));
    atlas.invalidate();
    assert_eq!(atlas.dirty, Some((0, p0_hi)));
    assert_eq!(atlas.pages[0].dirty, Some((0, 740)));
    assert_eq!(atlas.take_dirty_rect(0), Some((0, 0, ATLAS_SIZE, p0_hi)));
    assert_eq!(atlas.take_dirty_rect(1), Some((0, 0, ATLAS_SIZE, 740)));
    assert_eq!(atlas.page_rows(1), p1_hi);
    assert_eq!(atlas.page_rows(2), 0);
}

#[test]
fn out_of_range_empty_and_inverted_dirty_rows_are_clamped_or_dropped() {
    // Empty atlas (no shelf placement): partially out-of-range clamps to ATLAS_SIZE.
    let mut atlas = Atlas::new();
    atlas.dirty = Some((300, ATLAS_SIZE + 500));
    assert_eq!(atlas.page_rows(0), ATLAS_SIZE);
    atlas.invalidate();
    assert_eq!(atlas.dirty, Some((300, ATLAS_SIZE)));
    assert_eq!(atlas.take_dirty_rect(0), Some((0, 300, ATLAS_SIZE, ATLAS_SIZE)));

    atlas.dirty = Some((0, u32::MAX));
    assert_eq!(atlas.page_rows(0), ATLAS_SIZE);
    atlas.resend_rows();
    assert_eq!(atlas.dirty, Some((0, ATLAS_SIZE)));
    assert_eq!(atlas.take_dirty_rect(0), Some((0, 0, ATLAS_SIZE, ATLAS_SIZE)));

    // Entirely out-of-range, empty, or inverted bands drop cleanly to None / 0.
    for bad in [(ATLAS_SIZE, ATLAS_SIZE + 50), (ATLAS_SIZE + 10, ATLAS_SIZE + 20), (50, 50), (80, 20)] {
        atlas.dirty = Some(bad);
        assert_eq!(atlas.page_rows(0), 0, "bad range {bad:?} page_rows");
        atlas.invalidate();
        assert_eq!(atlas.dirty, None, "bad range {bad:?} after invalidate");

        atlas.dirty = Some(bad);
        atlas.resend_page(0);
        assert_eq!(atlas.dirty, None, "bad range {bad:?} after resend_page");

        atlas.dirty = Some(bad);
        assert_eq!(atlas.take_dirty_rect(0), None, "bad range {bad:?} take_dirty_rect");
        assert_eq!(atlas.dirty, None);
    }

    // With shelf placement, empty/inverted/past-end bands must not inflate dirty past shelf rows.
    let g = atlas.put(10, 8, &[3; 80], 0, 0).expect("mask");
    let shelf_hi = u32::from(g.y + g.h) + 1;
    assert!(atlas.take_dirty_rect(0).is_some());
    for bad in [(50, 50), (80, 20), (ATLAS_SIZE + 5, ATLAS_SIZE + 40)] {
        atlas.dirty = Some(bad);
        assert_eq!(atlas.page_rows(0), shelf_hi, "bad range {bad:?} with shelf");
        atlas.resend_rows();
        assert_eq!(atlas.dirty, Some((0, shelf_hi)), "bad range {bad:?} must not inflate");
        assert_eq!(atlas.take_dirty_rect(0), Some((0, 0, ATLAS_SIZE, shelf_hi)));
    }

    // External expansion past ATLAS_SIZE after a narrow rect reaching ATLAS_SIZE still widens.
    atlas.mark_dirty_rect(0, (10, 0, 20, ATLAS_SIZE));
    atlas.dirty = Some((0, ATLAS_SIZE + 10));
    assert_eq!(atlas.take_dirty_rect(0), Some((0, 0, ATLAS_SIZE, ATLAS_SIZE)));
}

#[test]
fn trim_unused_reclaims_empty_and_post_reset_cpu_atlas_pages_with_hysteresis() {
    let mut atlas = Atlas::new();
    let full_bytes = (ATLAS_SIZE * ATLAS_SIZE) as usize;
    let strip = vec![17u8; (ATLAS_SIZE - 2) as usize * 300];
    for _ in 0..5 {
        assert!(atlas.put(ATLAS_SIZE - 2, 300, &strip, 0, 0).is_some());
    }
    assert_eq!(atlas.data.len(), full_bytes, "page 0 grew to full 4 MiB");

    // Evicting page 0 leaves an empty shelf; trim_unused drops the 4 MiB CPU buffer completely.
    atlas.evict_page(0);
    assert_eq!(atlas.data.capacity(), full_bytes);
    atlas.trim_unused();
    assert_eq!(atlas.data.capacity(), 0, "empty page frees full 4 MiB shadow buffer");

    // Re-grow page 0 to 4 MiB, reset, then place one small glyph (uses <= 128 rows = 256 KiB).
    for _ in 0..5 {
        assert!(atlas.put(ATLAS_SIZE - 2, 300, &strip, 0, 0).is_some());
    }
    assert_eq!(atlas.data.len(), full_bytes);
    atlas.evict_page(0);
    let g = atlas.put(8, 8, &[99u8; 64], 0, 0).expect("small glyph after reset");
    atlas.trim_unused();
    let start_bytes = (ATLAS_CPU_START_ROWS * ATLAS_SIZE) as usize;
    assert_eq!(atlas.data.len(), start_bytes, "post-reset page truncates to 128 rows");
    assert!(
        atlas.data.capacity() <= start_bytes * 2,
        "post-reset page shrinks with 2x hysteresis: cap={}",
        atlas.data.capacity(),
    );
    let px = g.y as usize * ATLAS_SIZE as usize + g.x as usize;
    assert_eq!(atlas.data[px], 99, "live glyph pixel preserved across trim_unused");

    // Explicit external dirty rows on an empty shelf prevent premature truncation.
    atlas.evict_page(0);
    atlas.data.resize(full_bytes, 0);
    atlas.dirty = Some((0, 1500));
    atlas.trim_unused();
    assert_eq!(atlas.data.len(), full_bytes, "explicit dirty rows remain intact");

    // External-only direct write on a fresh atlas survives trim_unused even after take_dirty_rect.
    let mut external = Atlas::new();
    external.data = vec![0u8; full_bytes];
    external.data[42 * ATLAS_SIZE as usize + 7] = 205;
    external.dirty = Some((42, 43));
    assert_eq!(external.take_dirty_rect(0), Some((0, 42, ATLAS_SIZE, 43)));
    external.trim_unused();
    assert_eq!(external.data.len(), full_bytes, "external-only page must not be dropped");
    assert_eq!(external.data[42 * ATLAS_SIZE as usize + 7], 205);

    // External direct write after evict_page + take_dirty_rect also survives trim_unused.
    atlas.evict_page(0);
    atlas.data.resize(full_bytes, 0);
    atlas.data[10 * ATLAS_SIZE as usize + 3] = 188;
    atlas.dirty = Some((10, 11));
    assert_eq!(atlas.take_dirty_rect(0), Some((0, 10, ATLAS_SIZE, 11)));
    atlas.trim_unused();
    assert_eq!(atlas.data.len(), full_bytes, "external write after eviction must stay intact");
    assert_eq!(atlas.data[10 * ATLAS_SIZE as usize + 3], 188);
}

#[test]
fn text_system_release_hidden_frees_atlas_and_shaped_caches_and_reshapes_cleanly() {
    let mut text = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);
    let layout = text.layout_rich("Release hidden caches", &[], style, 2.0, None);
    let mut quads = Vec::new();
    text.glyphs_in_band_cached(&layout, [0.0, 0.0], 1.0, false, 0.0..100.0, &mut quads);
    assert!(!quads.is_empty());
    assert!(text.atlas.data.capacity() > 0);
    assert!(text.cached_layout_count() > 0);
    assert!(layout.has_inline_mask_stamp());
    let epoch_before = text.text_epoch();
    drop(layout);

    text.release_hidden();
    assert_eq!(text.atlas.data.capacity(), 0);
    assert_eq!(text.atlas.pages.capacity(), 0);
    assert_eq!(text.atlas.map.capacity(), 0);
    assert_eq!(text.atlas.icons.capacity(), 0);
    assert_eq!(text.cached_layout_count(), 0);
    assert_eq!(text.cached_elision_count(), 0);
    assert_ne!(text.text_epoch(), epoch_before);

    let rebuilt = text.layout_rich("Release hidden caches", &[], style, 2.0, None);
    let mut rebuilt_quads = Vec::new();
    text.glyphs_in_band_cached(&rebuilt, [0.0, 0.0], 1.0, false, 0.0..100.0, &mut rebuilt_quads);
    assert_eq!(rebuilt_quads.len(), quads.len());
}

#[test]
fn glyph_key_is_32b_roundtrips_all_fields_and_hashes_as_four_u64s() {
    use std::hash::{Hash, Hasher};
    assert_eq!(size_of::<GlyphKey>(), 32);

    let full = GlyphKey::new(
        0x1122_3344_5566_7788,
        u32::from(u16::MAX),
        GlyphKey::MAX_GLYPH,
        0xDEAD_BEEF,
        0x99AA_BBCC_DDEE_FF00,
        GlyphKey::MAX_SUBPX,
        GlyphKey::MAX_SUBPY,
        0xCAFE_BABE,
        0xE7,
        GlyphKey::MAX_SKEW,
        true,
    );
    assert_eq!(full.font, 0x1122_3344_5566_7788);
    assert_eq!(full.coords, 0x99AA_BBCC_DDEE_FF00);
    assert_eq!(full.size, 0xDEAD_BEEF);
    assert_eq!(full.dilation, 0xCAFE_BABE);
    assert_eq!(full.index(), u32::from(u16::MAX));
    assert_eq!(full.glyph(), GlyphKey::MAX_GLYPH);
    assert_eq!(full.subpx(), GlyphKey::MAX_SUBPX);
    assert_eq!(full.subpy(), GlyphKey::MAX_SUBPY);
    assert_eq!(full.apple(), 0xE7);
    assert_eq!(full.skew(), GlyphKey::MAX_SKEW);
    assert!(full.bold());

    let color = full.for_color();
    assert_eq!(color.font, full.font);
    assert_eq!(color.coords, full.coords);
    assert_eq!(color.size, full.size);
    assert_eq!(color.index(), full.index());
    assert_eq!(color.glyph(), full.glyph());
    assert_eq!((color.dilation, color.subpx(), color.subpy(), color.apple(), color.skew(), color.bold()), (0, 0, 0, 0, 0, false));

    let changed = full.with_glyph(42);
    assert_eq!(changed.glyph(), 42);
    assert_eq!((changed.index(), changed.subpx(), changed.subpy(), changed.apple(), changed.skew(), changed.bold()), (full.index(), full.subpx(), full.subpy(), full.apple(), full.skew(), full.bold()));

    #[derive(Default)]
    struct CountHasher { u64s: usize, bytes: usize, acc: u64 }
    impl Hasher for CountHasher {
        fn write(&mut self, bytes: &[u8]) { self.bytes += bytes.len(); }
        fn write_u64(&mut self, i: u64) { self.u64s += 1; self.acc ^= i; }
        fn finish(&self) -> u64 { self.acc }
    }
    let mut h = CountHasher::default();
    full.hash(&mut h);
    assert_eq!((h.u64s, h.bytes), (4, 0), "GlyphKey must hash in exactly 4 write_u64 calls");

    let fx = |k: GlyphKey| { let mut f = rune_motion::Fx::default(); k.hash(&mut f); f.finish() };
    let k0 = GlyphKey::new(1, 0, 42, 16.0f32.to_bits(), 0, 0, 0, 0, 0, 0, false);
    let k_subpx = GlyphKey::new(1, 0, 42, 16.0f32.to_bits(), 0, 15, 0, 0, 0, 0, false);
    let k_subpy = GlyphKey::new(1, 0, 42, 16.0f32.to_bits(), 0, 0, 1, 0, 0, 0, false);
    assert_ne!(fx(k0) & 0xFFFF, fx(k_subpx) & 0xFFFF, "subpx must diffuse into Fx low 16 bits");
    assert_ne!(fx(k0) & 0xFFFF, fx(k_subpy) & 0xFFFF, "subpy must diffuse into Fx low 16 bits");

    let (_, [subpx, subpy]) = crate::atlas::glyph_emit::place([1.0e7, 1.0e7], 16.0, [0.5, 0.5], true);
    assert!(subpx <= GlyphKey::MAX_SUBPX && subpy <= GlyphKey::MAX_SUBPY);
}
