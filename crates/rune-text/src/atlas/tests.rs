use super::*;
use fill::{Fill, ResidencyEffect, ResidencyEvent};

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
        let at = ((g.y + g.h / 2) * ATLAS_SIZE + g.x + g.w / 2) as usize;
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
    assert_eq!(atlas.pages[0].data[((p1_a.y + 40) * ATLAS_SIZE + p1_a.x + 10) as usize], 211);
    assert_eq!(atlas.pages[0].data[((p1_b.y + 40) * ATLAS_SIZE + p1_b.x + 10) as usize], 222);

    // resend_rows() stays within each page's allocated CPU rows.
    atlas.resend_rows();
    let (_, p0_hi) = atlas.dirty.expect("page 0 dirty");
    assert!(p0_hi as usize * ATLAS_SIZE as usize <= atlas.data.len());
    let (_, p1_hi) = atlas.pages[0].dirty.expect("page 1 dirty");
    assert!(p1_hi as usize * ATLAS_SIZE as usize <= atlas.pages[0].data.len());
}

fn key(glyph: u32) -> GlyphKey {
    GlyphKey { font: 0, index: 0, glyph, size: 0, coords: 0, subpx: 0, subpy: 0, dilation: 0, apple: 0, skew: 0, bold: false }
}

fn fill() -> Fill {
    Fill { record: 0, hint: 0, scale: 1.0, radius: 0.0, pen: [0.0; 2], coverage: 0 }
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
    atlas.map.insert(key(u32::MAX), Residency::Uploaded(kept));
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
        assert!(matches!(atlas.map.get(&key(u32::MAX)), Some(Residency::Uploaded(g)) if g.page == 1), "another page's mask stays");
    }
    assert!(next as usize > 2 * MAX_BLANKS);
}

#[test]
fn cpu_row_uploads_skip_the_scan_until_a_mask_is_gpu_filled() {
    let mut atlas = Atlas::new();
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
    atlas.rows_uploaded(0, (g.y + g.h + 1, ATLAS_SIZE));
    atlas.rows_uploaded(1, (0, ATLAS_SIZE));
    assert!(!atlas.has_pending_fills());
    assert!(matches!(atlas.map[&key(3)], Residency::Filled(..)));
    // Rows over it bring the page's zeros back: it's filled again.
    atlas.rows_uploaded(0, (g.y, g.y + 1));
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
    for (key, entry) in atlas.map.iter_mut() {
        if entry.step(event).into_iter().any(|e| e == ResidencyEffect::Queue) { queued.push(*key); }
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
        };
        (k.glyph, tag, g.map_or([0; 3], |g| [g.page as u32, g.x, g.y]))
    }).collect();
    entries.sort_unstable();
    let fills = atlas.fills.iter().map(|q| q.iter().map(|k| k.glyph).collect()).collect();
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
        }
        let mut next = 0;
        let mut ops = Vec::new();
        for i in 0..LEN {
            let op = code / OPS.pow(i) % OPS;
            ops.push(op);
            for (atlas, scanning) in [(&mut fast, false), (&mut scan, true)] {
                match op {
                    0 => {
                        let g = atlas.put(8, 8, &[7; 64], 0, 0).unwrap();
                        atlas.map.insert(key(next), Residency::Uploaded(g));
                    }
                    1 => { atlas.map.insert(key(next), Residency::Blank); }
                    2 => { atlas.reserve(key(next), 8, 8, 0, 0, fill()).unwrap(); }
                    3 => { atlas.take_fills(); }
                    4 => { atlas.take_cpu_fills(); }
                    5 if scanning => rows_uploaded_scanning(atlas, 0, (0, ATLAS_SIZE)),
                    5 => atlas.rows_uploaded(0, (0, ATLAS_SIZE)),
                    6 => atlas.evict_page(0),
                    7 => atlas.forget_outline_masks(),
                    _ => atlas.refill_gpu_masks(),
                }
            }
            next += 1;
            assert!(summary(&fast) == summary(&scan), "ops {ops:?}");
            assert!(fast.outline_fills || !fast.map.values().any(Residency::outline_filled), "ops {ops:?}");
        }
    }
}
