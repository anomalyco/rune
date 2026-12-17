//! Baseline "must not change" and bounded-cache tests for `OutlineStore`.

use crate::outline::store::*;
use crate::outline::build::Built;

fn bytes_to_texels(bytes: &[u8]) -> Vec<[u32; 4]> {
    let (chunks, rem) = bytes.as_chunks::<16>();
    assert!(rem.is_empty());
    chunks
        .iter()
        .map(|c| {
            [
                u32::from_ne_bytes([c[0], c[1], c[2], c[3]]),
                u32::from_ne_bytes([c[4], c[5], c[6], c[7]]),
                u32::from_ne_bytes([c[8], c[9], c[10], c[11]]),
                u32::from_ne_bytes([c[12], c[13], c[14], c[15]]),
            ]
        })
        .collect()
}

fn key(glyph: u32) -> Key {
    Key { font: 1, index: 0, glyph, coords: 0, skew: 0, hinted: 0 }
}

fn built_dummy(tag: u32) -> Built {
    // Minimal valid-shaped record: header texel + 1 band entry + 2 curve texels = 4 texels.
    Built {
        texels: vec![[1, 1, 0, 0], [2, 1, 0, 0], [tag, 0, 0, 0], [0, 0, 0, 0]],
        bbox: [0.0, 0.0, 100.0, 100.0],
        upem: 1000.0,
    }
}

#[test]
fn outlines_and_empty_glyphs_cache_and_reset_when_unpinned() {
    let mut store = OutlineStore::default();
    let mut calls = 0usize;

    // Real outline builds once and stays cached.
    let g1 = match store.glyph(key(1), || { calls += 1; Some(built_dummy(42)) }) {
        Found::Outline(g) => g,
        _ => panic!("expected Outline"),
    };
    let g1_again = match store.glyph(key(1), || { calls += 1; Some(built_dummy(99)) }) {
        Found::Outline(g) => g,
        _ => panic!("expected cached Outline"),
    };
    assert_eq!(calls, 1);
    assert_eq!(g1.record, g1_again.record);
    assert_eq!(g1.bbox, g1_again.bbox);

    // Empty glyph (None) caches so repeated lookups do not rebuild.
    assert!(matches!(store.glyph(key(2), || { calls += 1; None }), Found::Empty));
    assert!(matches!(store.glyph(key(2), || { calls += 1; None }), Found::Empty));
    assert_eq!(calls, 2);

    // Limit to 1 row (1024 texels), fill it until Found::Full, then verify pinned vs unpinned begin_frame.
    store.limit_rows(1);
    let mut hit_full = false;
    for i in 10..400u32 {
        if matches!(store.glyph(key(i), || Some(built_dummy(i))), Found::Full) {
            hit_full = true;
            break;
        }
    }
    assert!(hit_full, "store must report Full once row limit is exhausted");
    assert!(!store.begin_frame(true), "pinned frame must not reset full store");
    assert!(store.begin_frame(false), "unpinned frame must reset full store");
    assert!(!store.has_records(), "reset store has no records");
    assert_eq!(store.empty_glyphs, 0);
    assert!(matches!(store.glyph(key(1), || Some(built_dummy(7))), Found::Outline(_)));
}

#[test]
fn failed_none_glyph_lookups_stay_bounded_without_evicting_live_outlines() {
    let mut store = OutlineStore::default();

    // Insert a handful of real GPU outlines first.
    let mut live_records = Vec::new();
    for i in 0..8u32 {
        let Found::Outline(g) = store.glyph(key(i), || Some(built_dummy(i + 1))) else {
            panic!("expected Outline for {i}");
        };
        live_records.push((i, g.record));
    }

    // Flood with far more distinct None lookups than MAX_EMPTY_GLYPHS.
    for i in 0..(MAX_EMPTY_GLYPHS as u32 * 3 + 123) {
        assert!(matches!(store.glyph(key(100_000 + i), || None), Found::Empty));
        assert!(store.empty_glyphs <= MAX_EMPTY_GLYPHS, "empty_glyphs exceeded cap: {}", store.empty_glyphs);
        assert!(store.glyphs.len() <= MAX_GLYPHS, "glyphs.len() exceeded MAX_GLYPHS: {}", store.glyphs.len());
    }

    // None pruning must never set full or invalidate live GPU outlines.
    assert!(!store.full, "pruning None misses must not force a full GPU texture reset");
    for &(i, record) in &live_records {
        let mut rebuilt = false;
        let Found::Outline(g) = store.glyph(key(i), || { rebuilt = true; Some(built_dummy(999)) }) else {
            panic!("live outline {i} disappeared");
        };
        assert!(!rebuilt, "live outline {i} must remain cached");
        assert_eq!(g.record, record);
    }

    // Fresh None lookup after pruning is still cached on repeat.
    let mut misses = 0usize;
    let fresh = key(9_999_999);
    assert!(matches!(store.glyph(fresh, || { misses += 1; None }), Found::Empty));
    assert!(matches!(store.glyph(fresh, || { misses += 1; None }), Found::Empty));
    assert_eq!(misses, 1, "fresh None lookup must still be cached");
}

#[test]
fn total_glyph_entry_cap_stops_unbounded_growth_and_resets_cleanly() {
    let mut store = OutlineStore::default();
    // Fill store up to MAX_GLYPHS using compact 4-texel dummy outlines (32768 * 4 = 131072 texels < 2M budget).
    for i in 0..MAX_GLYPHS as u32 {
        assert!(
            matches!(store.glyph(key(i), || Some(built_dummy(i))), Found::Outline(_)),
            "outline {i} must fit below MAX_GLYPHS"
        );
    }
    assert_eq!(store.glyphs.len(), MAX_GLYPHS);
    let used_before = store.used;

    // A None lookup at MAX_GLYPHS returns Empty without exceeding MAX_GLYPHS.
    assert!(matches!(store.glyph(key(MAX_GLYPHS as u32 + 1), || None), Found::Empty));
    assert_eq!(store.glyphs.len(), MAX_GLYPHS);

    // An Outline lookup at MAX_GLYPHS returns Full without leaking texels, and marks full.
    assert!(matches!(store.glyph(key(MAX_GLYPHS as u32 + 2), || Some(built_dummy(1))), Found::Full));
    assert_eq!(store.used, used_before, "rejected outline at MAX_GLYPHS must not leak texels");
    assert!(store.begin_frame(false), "next unpinned frame resets full store");
    assert_eq!(store.glyphs.len(), 0);
}

#[test]
fn trim_unused_shrinks_post_overflow_outline_texels_and_tables() {
    let mut store = OutlineStore::default();
    let big = Built {
        texels: vec![[1, 0, 0, 0]; WIDTH as usize * 64],
        bbox: [0.0, 0.0, 10.0, 10.0],
        upem: 1000.0,
    };
    for i in 0..4u32 {
        assert!(matches!(
            store.glyph(key(i), || Some(Built { texels: big.texels.clone(), ..big })),
            Found::Outline(_),
        ));
    }
    let peak_cap = store.texels.capacity();
    assert!(peak_cap >= WIDTH as usize * 256);

    // Simulate overflow reset leaving texels allocated at peak capacity with used == 1.
    store.full = true;
    assert!(store.begin_frame(false));
    store.clear_dirty();
    store.trim_unused();
    assert_eq!(store.texels.capacity(), 0, "empty post-reset outline store frees texels");
    assert_eq!(store.used, 0);

    // Re-grow, reset, add one tiny glyph, and verify 2x-hysteresis shrink preserves the glyph.
    for i in 0..4u32 {
        assert!(matches!(
            store.glyph(key(10 + i), || Some(Built { texels: big.texels.clone(), ..big })),
            Found::Outline(_),
        ));
    }
    store.full = true;
    assert!(store.begin_frame(false));
    store.clear_dirty();
    let Found::Outline(g) = store.glyph(key(99), || Some(built_dummy(7))) else {
        panic!("small glyph must fit after reset");
    };
    let expected = store.texel(g.record);
    store.trim_unused();
    assert!(
        store.texels.capacity() <= 32 * WIDTH as usize * 2,
        "post-reset outline texels shrunk: cap={}",
        store.texels.capacity(),
    );
    assert_eq!(store.texel(g.record), expected);

    // Lowering max_rows + begin_frame clamps pending dirty rows so take_dirty cannot out-of-bounds.
    let mut limited = OutlineStore::default();
    assert!(matches!(
        limited.glyph(key(200), || Some(Built { texels: big.texels.clone(), ..big })),
        Found::Outline(_),
    ));
    limited.limit_rows(16);
    assert!(limited.begin_frame(false));
    if let Some((y0, bytes)) = limited.take_dirty() {
        assert_eq!(y0, 0);
        assert!(bytes.len() <= 16 * WIDTH as usize * 16);
    }
}

#[test]
fn outline_gauge_tracks_texel_capacity_across_grow_and_release() {
    let mut store = OutlineStore::default();
    assert_eq!(store.gauge.bytes(), 0);
    let built = Built { texels: vec![[1, 0, 0, 0]; 16], bbox: [0.0; 4], upem: 1000.0 };
    assert!(matches!(store.glyph(key(900), || Some(built)), Found::Outline(_)));
    let expected = store.cpu_heap_bytes();
    assert!(store.cpu_texel_bytes() > 0);
    assert!(store.cpu_table_bytes() > 0);
    assert_eq!(store.gauge.bytes(), expected);
    if procwatch::gauges_enabled() {
        assert!(OUTLINE_GAUGE.get() >= expected as i64);
    }

    store.release();
    assert_eq!(store.gauge.bytes(), 0);
}

#[test]
fn bounded_chunk_growth_avoids_geometric_doubling_and_trim_unused_reclaims_spare_capacity() {
    let mut store = OutlineStore::default();
    let one_row = Built {
        texels: vec![[1, 0, 0, 0]; WIDTH as usize],
        bbox: [0.0; 4],
        upem: 1000.0,
    };
    // Push 65 rows (1,040 KiB of texels): bounded proportional growth (+25%, clamped 4..=64 rows)
    // stays well below Vec's 2x doubling to 128 rows (2 MiB).
    for i in 0..65u32 {
        assert!(matches!(
            store.glyph(key(1000 + i), || Some(Built { texels: one_row.texels.clone(), ..one_row })),
            Found::Outline(_),
        ));
    }
    let rows = store.rows() as usize;
    assert_eq!(rows, 66);
    let max_rows = rows + (rows / 4).clamp(OUTLINE_GROW_ROWS, OUTLINE_MAX_GROW_ROWS) + 1;
    assert!(
        store.texels.capacity() <= max_rows * WIDTH as usize,
        "proportional bounded growth must cap spare capacity <= 25%: cap={} rows={rows}",
        store.texels.capacity(),
    );
    assert_eq!(store.gauge.bytes(), store.cpu_heap_bytes());

    // Artificially over-reserved store shrinks down to active rows at rest.
    store.texels.reserve(64 * WIDTH as usize);
    let bloated = store.texels.capacity();
    assert!(bloated > rows * WIDTH as usize + OUTLINE_GROW_ROWS * WIDTH as usize);
    store.trim_unused();
    assert!(
        store.texels.capacity() <= rows * WIDTH as usize + OUTLINE_GROW_ROWS * WIDTH as usize,
        "trim_unused must reclaim excess spare capacity: before={bloated}, after={}",
        store.texels.capacity(),
    );
    assert_eq!(store.gauge.bytes(), store.cpu_heap_bytes());
}

#[test]
fn drain_dirty_rects_uploads_exact_sub_row_and_multi_row_deltas() {
    let mut store = OutlineStore::default();
    let mut gpu = vec![[0u32; 4]; WIDTH as usize * 4];
    fn apply(gpu: &mut [[u32; 4]], x: u32, y: u32, w: u32, h: u32, bytes: &[u8]) {
        let src = bytes_to_texels(bytes);
        assert_eq!(src.len(), (w * h) as usize);
        for row in 0..h as usize {
            let dst = (y as usize + row) * WIDTH as usize + x as usize;
            gpu[dst..dst + w as usize].copy_from_slice(&src[row * w as usize..(row + 1) * w as usize]);
        }
    }

    // 1. Small mid-row glyph uploads a single 4-texel rect (64 B instead of 16 KiB full row).
    assert!(matches!(store.glyph(key(1), || Some(built_dummy(11))), Found::Outline(_)));
    let mut rects = Vec::new();
    store.drain_dirty_rects(|x, y, w, h, bytes| {
        rects.push((x, y, w, h, bytes.len()));
        apply(&mut gpu, x, y, w, h, bytes);
    });
    assert_eq!(rects, vec![(1, 0, 4, 1, 64)]);
    assert_eq!(&gpu[..store.used_texels().len()], store.used_texels());

    // Second drain emits nothing.
    let mut again = 0usize;
    store.drain_dirty_rects(|_, _, _, _, _| again += 1);
    assert_eq!(again, 0);

    // 2. Large append spanning partial row 0 + full row 1 + partial row 2 emits 3 exact rects.
    let span = Built {
        texels: (0..(WIDTH as usize * 2 + 17)).map(|i| [i as u32, 0, 0, 0]).collect(),
        bbox: [0.0; 4],
        upem: 1000.0,
    };
    assert!(matches!(store.glyph(key(2), || Some(span)), Found::Outline(_)));
    rects.clear();
    store.drain_dirty_rects(|x, y, w, h, bytes| {
        rects.push((x, y, w, h, bytes.len()));
        apply(&mut gpu, x, y, w, h, bytes);
    });
    assert_eq!(rects.len(), 3, "partial first + full middle + partial last: {rects:?}");
    assert_eq!(&gpu[..store.used_texels().len()], store.used_texels());

    // 3. invalidate() re-uploads everything into a fresh zeroed GPU texture.
    gpu.fill([0; 4]);
    store.invalidate();
    rects.clear();
    store.drain_dirty_rects(|x, y, w, h, bytes| {
        rects.push((x, y, w, h, bytes.len()));
        apply(&mut gpu, x, y, w, h, bytes);
    });
    assert!(!rects.is_empty());
    assert_eq!(&gpu[..store.used_texels().len()], store.used_texels());

    // 4. Unpadded partial-row from_texels rounds rows() up and never panics in take_dirty/drain.
    let mut partial = OutlineStore::from_texels(vec![[9, 8, 7, 6]; 50]);
    assert_eq!(partial.rows(), 1, "50 texels needs 1 texture row");
    partial.invalidate();
    let mut partial_rects = Vec::new();
    partial.drain_dirty_rects(|x, y, w, h, b| partial_rects.push((x, y, w, h, b.len())));
    assert_eq!(partial_rects, vec![(0, 0, 50, 1, 50 * 16)]);
    partial.invalidate();
    let (y0, bytes) = partial.take_dirty().expect("partial take_dirty");
    assert_eq!((y0, bytes.len()), (0, 50 * 16));
}

#[test]
fn gpu_backing_retains_only_pending_tail_and_drops_gauge_to_zero_after_drain() {
    let mut cpu = OutlineStore::default();
    let mut gpu = OutlineStore::default();
    let mut vram = vec![[0u32; 4]; WIDTH as usize * 4];
    fn apply(vram: &mut [[u32; 4]], x: u32, y: u32, w: u32, h: u32, bytes: &[u8]) {
        let src = bytes_to_texels(bytes);
        assert_eq!(src.len(), (w * h) as usize);
        for row in 0..h as usize {
            let dst = (y as usize + row) * WIDTH as usize + x as usize;
            vram[dst..dst + w as usize].copy_from_slice(&src[row * w as usize..(row + 1) * w as usize]);
        }
    }

    // Frame 1: initial upload in Cpu mode, then transition to Gpu drops CPU shadow & gauge to 0 B.
    let g1_cpu = match cpu.glyph(key(1), || Some(built_dummy(11))) { Found::Outline(g) => g, _ => panic!() };
    let g1_gpu = match gpu.glyph(key(1), || Some(built_dummy(11))) { Found::Outline(g) => g, _ => panic!() };
    assert_eq!(g1_cpu.record, g1_gpu.record);
    assert!(gpu.cpu_texel_bytes() > 0);
    assert!(gpu.gauge.bytes() > 0);

    gpu.drain_dirty_rects(|x, y, w, h, b| apply(&mut vram, x, y, w, h, b));
    assert!(!gpu.set_backing(OutlineBacking::Gpu));
    assert_eq!(gpu.backing(), OutlineBacking::Gpu);
    assert_eq!(gpu.cpu_texel_bytes(), 0, "GPU backing drops retained CPU texels to 0 B");
    assert_eq!(gpu.gauge.bytes(), gpu.cpu_table_bytes(), "rune.text.outline gauge retains only glyphs/hints tables");
    assert!(!gpu.has_full_cpu_texels());
    assert_eq!(gpu.gpu_uploaded_texels(), cpu.used_len());
    assert!(gpu.used_texels().is_empty());
    assert_eq!(&vram[..cpu.used_len()], cpu.used_texels());

    // Frame 2: incremental appends in Gpu mode keep only the small pending delta, preserve
    // monotonic offsets, upload exact sub-row rects, and drop back to 0 B after drain.
    let g2_cpu = match cpu.glyph(key(2), || Some(built_dummy(22))) { Found::Outline(g) => g, _ => panic!() };
    let g2_gpu = match gpu.glyph(key(2), || Some(built_dummy(22))) { Found::Outline(g) => g, _ => panic!() };
    let h_cpu = cpu.hint([1.5; 11]);
    let h_gpu = gpu.hint([1.5; 11]);
    assert_eq!(g2_cpu.record, g2_gpu.record);
    assert_eq!(h_cpu, h_gpu);
    assert!(gpu.cpu_texel_bytes() > 0 && gpu.cpu_texel_bytes() < WIDTH as usize * 16);
    assert_eq!(gpu.gauge.bytes(), gpu.cpu_heap_bytes());

    let mut rects = Vec::new();
    gpu.drain_dirty_rects(|x, y, w, h, b| {
        rects.push((x, y, w, h, b.len()));
        apply(&mut vram, x, y, w, h, b);
    });
    assert_eq!(rects, vec![(5, 0, 7, 1, 7 * 16)]);
    assert_eq!(gpu.cpu_texel_bytes(), 0);
    assert_eq!(gpu.gauge.bytes(), gpu.cpu_table_bytes());
    assert_eq!(&vram[..cpu.used_len()], cpu.used_texels());

    // Cached lookup for already-uploaded glyph hits without allocating CPU texels.
    let mut calls = 0usize;
    let Found::Outline(cached) = gpu.glyph(key(1), || { calls += 1; Some(built_dummy(99)) }) else { panic!() };
    assert_eq!(calls, 0);
    assert_eq!(cached.record, g1_gpu.record);
    assert_eq!(gpu.cpu_texel_bytes(), 0);
    assert_eq!(gpu.gauge.bytes(), gpu.cpu_table_bytes());
}

#[test]
fn gpu_backing_growth_copy_rows_and_delta_upload_match_cpu_reference_bit_for_bit() {
    let mut cpu = OutlineStore::default();
    let mut gpu = OutlineStore::default();
    let mut tex_rows = 2u32;
    let mut vram = vec![[0u32; 4]; WIDTH as usize * tex_rows as usize];

    fn apply(vram: &mut [[u32; 4]], x: u32, y: u32, w: u32, h: u32, bytes: &[u8]) {
        let src = bytes_to_texels(bytes);
        assert_eq!(src.len(), (w * h) as usize);
        for row in 0..h as usize {
            let dst = (y as usize + row) * WIDTH as usize + x as usize;
            vram[dst..dst + w as usize].copy_from_slice(&src[row * w as usize..(row + 1) * w as usize]);
        }
    }

    // Fill 1.5 rows (1536 texels), upload, switch to Gpu mode (dropping CPU prefix).
    let first = Built {
        texels: (0..1536usize).map(|i| [i as u32, 0, 0xA5, i as u32 ^ 0x5A]).collect(),
        bbox: [0.0; 4],
        upem: 1000.0,
    };
    assert!(matches!(cpu.glyph(key(10), || Some(Built { texels: first.texels.clone(), ..first })), Found::Outline(_)));
    assert!(matches!(gpu.glyph(key(10), || Some(first)), Found::Outline(_)));
    gpu.drain_dirty_rects(|x, y, w, h, b| apply(&mut vram, x, y, w, h, b));
    gpu.set_backing(OutlineBacking::Gpu);
    assert_eq!(gpu.gpu_uploaded_rows(), 2);
    assert_eq!(gpu.cpu_texel_bytes(), 0);

    // Push 2.5 more rows (crossing row 1 mid-row -> rows 2, 3 -> row 4), forcing texture growth
    // from 2 rows -> 8 rows via GPU-to-GPU copy of `0..gpu_uploaded_rows()` + delta upload.
    let second = Built {
        texels: (0..2560usize).map(|i| [10_000 + i as u32, 0, 0x3C, i as u32]).collect(),
        bbox: [0.0; 4],
        upem: 1000.0,
    };
    let g2_cpu = match cpu.glyph(key(11), || Some(Built { texels: second.texels.clone(), ..second })) {
        Found::Outline(g) => g,
        _ => panic!(),
    };
    let g2_gpu = match gpu.glyph(key(11), || Some(second)) {
        Found::Outline(g) => g,
        _ => panic!(),
    };
    assert_eq!(g2_cpu.record, g2_gpu.record);
    assert!(gpu.rows() > tex_rows);

    // Simulate Renderer::upload_outlines growth path: allocate taller texture, GPU-copy old rows,
    // then drain only the pending delta rects.
    let new_rows = gpu.rows().next_power_of_two();
    let mut grown = vec![[0u32; 4]; WIDTH as usize * new_rows as usize];
    let copy_rows = gpu.gpu_uploaded_rows().min(tex_rows);
    let copy_len = copy_rows as usize * WIDTH as usize;
    grown[..copy_len].copy_from_slice(&vram[..copy_len]);
    vram = grown;
    tex_rows = new_rows;
    assert_eq!(tex_rows, 8);

    let mut rects = Vec::new();
    gpu.drain_dirty_rects(|x, y, w, h, b| {
        rects.push((x, y, w, h));
        apply(&mut vram, x, y, w, h, b);
    });
    assert_eq!(rects.len(), 3, "partial row 1 + full rows 2..3 + partial row 4: {rects:?}");
    assert_eq!(gpu.cpu_texel_bytes(), 0);
    assert_eq!(gpu.gauge.bytes(), gpu.cpu_table_bytes());
    assert_eq!(&vram[..cpu.used_len()], cpu.used_texels(), "GPU copy + delta matches full CPU shadow bit-for-bit");
}

#[test]
fn gpu_backing_invalidate_and_cpu_fallback_reset_cleanly_and_reextract() {
    let mut store = OutlineStore::default();
    // Switching to Gpu while dirty texels are still pending preserves them until drained.
    let Found::Outline(g0) = store.glyph(key(1), || Some(built_dummy(5))) else { panic!() };
    assert!(!store.set_backing(OutlineBacking::Gpu));
    assert!(store.has_records());
    // Before first drain (`texel_base == 0`), invalidate & set_backing(Cpu) do NOT discard pending records.
    assert!(!store.invalidate());
    assert!(store.has_records());
    assert!(!store.set_backing(OutlineBacking::Cpu));
    assert_eq!(store.backing(), OutlineBacking::Cpu);
    assert_eq!(store.texel(g0.record)[0], g0.record + 1);

    // Now upload & switch to Gpu so CPU prefix is dropped (`texel_base > 0`).
    store.drain_dirty_rects(|_, _, _, _, _| {});
    assert!(!store.set_backing(OutlineBacking::Gpu));
    assert_eq!(store.cpu_texel_bytes(), 0);
    assert!(store.gpu_uploaded_texels() > 0);
    let gen_before = store.generation();

    // Device loss / lost staging: invalidate() resets store cleanly and returns true.
    assert!(store.invalidate(), "Gpu invalidate with dropped prefix must reset and return true");
    assert!(!store.has_records());
    assert_eq!(store.used_len(), 0);
    assert_eq!(store.gpu_uploaded_texels(), 0);
    assert_eq!(store.cpu_texel_bytes(), 0);
    assert_eq!(store.gauge.bytes(), store.cpu_table_bytes());
    assert!(store.generation() > gen_before);
    assert_eq!(store.backing(), OutlineBacking::Gpu);

    // Re-extracting after device loss starts cleanly at record 1 with valid pending texels.
    let Found::Outline(rebuilt) = store.glyph(key(1), || Some(built_dummy(7))) else { panic!() };
    assert_eq!(rebuilt.record, 1);
    assert!(store.has_cpu_record(rebuilt.record, 0));
    store.drain_dirty_rects(|_, _, _, _, _| {});
    assert_eq!(store.cpu_texel_bytes(), 0);
    assert_eq!(store.gauge.bytes(), store.cpu_table_bytes());

    // CPU fallback (Gpu -> Cpu after drop) resets cleanly, returns true, and restores full Cpu mode.
    let gen_before_fallback = store.generation();
    assert!(store.set_backing(OutlineBacking::Cpu), "Gpu -> Cpu with dropped prefix must reset and return true");
    assert_eq!(store.backing(), OutlineBacking::Cpu);
    assert!(!store.has_records());
    assert!(store.has_full_cpu_texels());
    assert!(store.generation() > gen_before_fallback);
    let Found::Outline(cpu_again) = store.glyph(key(1), || Some(built_dummy(9))) else { panic!() };
    assert_eq!(cpu_again.record, 1);
    assert!(store.has_cpu_record(cpu_again.record, 0));
    assert_eq!(store.used_texels().len(), 5);
}

#[test]
fn gpu_backing_reextracts_on_demand_for_copy_glyph_mask_and_mask_cache() {
    use crate::{FontSmoothing, TextStyle, TextSystem};

    // Build two identical Windfoil TextSystems with Drawn support: keep one in Cpu mode as ground
    // truth, and drop CPU outline texels in the other (`OutlineBacking::Gpu`).
    let mut cpu_ts = TextSystem::default();
    let mut gpu_ts = TextSystem::default();
    for ts in [&mut cpu_ts, &mut gpu_ts] {
        ts.set_font_smoothing(FontSmoothing::WindfoilChromium);
        ts.atlas.outlines.set_support(Support::Drawn);
    }
    let style = TextStyle::new(16.0, 400.0);
    let layout_cpu = cpu_ts.layout_rich("Gradient & Cache 42", &[], style, 1.0, None);
    let layout_gpu = gpu_ts.layout_rich("Gradient & Cache 42", &[], style, 1.0, None);
    let mut quads_cpu = Vec::new();
    let mut quads_gpu = Vec::new();
    cpu_ts.glyphs_for_layout(&layout_cpu, 1.0, [0.0, 0.0], true, &mut quads_cpu);
    gpu_ts.glyphs_for_layout(&layout_gpu, 1.0, [0.0, 0.0], true, &mut quads_gpu);
    assert!(!quads_gpu.is_empty());
    assert!(gpu_ts.atlas.outlines.has_records());

    // Simulate GPU upload + CPU shadow drop on `gpu_ts`.
    gpu_ts.atlas.outlines.drain_dirty_rects(|_, _, _, _, _| {});
    gpu_ts.atlas.outlines.set_backing(OutlineBacking::Gpu);
    assert_eq!(gpu_ts.atlas.outlines.cpu_texel_bytes(), 0);
    assert_eq!(gpu_ts.atlas.outlines.gauge.bytes(), gpu_ts.atlas.outlines.cpu_table_bytes());

    // 1. `TextSystem::copy_glyph_mask` (gradient text path) matches CPU ground truth byte-for-byte.
    let mut mask_cpu = Vec::new();
    let mut mask_gpu = Vec::new();
    let mut compared = 0usize;
    for (qc, qg) in quads_cpu.iter().zip(&quads_gpu) {
        let dc = cpu_ts.copy_glyph_mask(qc, &mut mask_cpu);
        let dg = gpu_ts.copy_glyph_mask(qg, &mut mask_gpu);
        assert_eq!(dg, dc, "copy_glyph_mask dimensions must match in Gpu outline mode");
        if dc.is_some() {
            assert_eq!(mask_gpu, mask_cpu, "copy_glyph_mask bytes must match CPU reference");
            assert!(mask_gpu.iter().any(|&b| b > 0), "re-extracted mask must not be blank");
            compared += 1;
        }
    }
    assert!(compared > 0, "expected at least one non-empty Windfoil glyph mask");
    // On-demand re-extraction must leave the store's steady-state CPU texels at 0 B.
    assert_eq!(gpu_ts.atlas.outlines.cpu_texel_bytes(), 0);

    // 2. `Atlas::invalidate_outlines` in Gpu mode forgets stale GPU-filled masks cleanly.
    assert!(gpu_ts.atlas.has_pending_fills());
    gpu_ts.atlas.invalidate_outlines();
    assert!(!gpu_ts.atlas.outlines.has_records());
    assert!(!gpu_ts.atlas.has_pending_fills());
}
#[test]
fn from_texels_preserves_unuploaded_data_on_gpu_switch_and_take_dirty_keeps_gpu_pending() {
    // 1. Fresh `from_texels` followed immediately by `set_backing(Gpu)` must preserve all texels
    // until `drain_dirty_rects` actually consumes them.
    let mut store = OutlineStore::from_texels(vec![[0, 0, 0, 0], [1, 2, 3, 4], [5, 6, 7, 8]]);
    assert!(!store.set_backing(OutlineBacking::Gpu));
    assert!(store.has_full_cpu_texels());
    let mut uploaded = Vec::new();
    store.drain_dirty_rects(|x, y, w, h, b| uploaded.push((x, y, w, h, b.len())));
    assert_eq!(uploaded, vec![(0, 0, 3, 1, 3 * 16)]);
    assert_eq!(store.cpu_texel_bytes(), 0);
    assert_eq!(store.gpu_uploaded_texels(), 3);

    // 2. `take_dirty()` in Gpu mode after drop (`texel_base > 0`) must return None WITHOUT wiping
    // pending `dirty_texels` needed by `drain_dirty_rects`.
    let Found::Outline(_) = store.glyph(key(77), || Some(built_dummy(77))) else { panic!() };
    assert!(store.take_dirty().is_none());
    uploaded.clear();
    store.drain_dirty_rects(|x, y, w, h, b| uploaded.push((x, y, w, h, b.len())));
    assert_eq!(uploaded, vec![(3, 0, 4, 1, 4 * 16)]);
    assert_eq!(store.cpu_texel_bytes(), 0);
}

#[test]
fn active_soft_ceiling_signals_gpu_compaction_without_evicting_cpu_stores() {
    assert_eq!(OutlineStore::MIN_ROWS, 4);
    assert_eq!(OutlineStore::ACTIVE_SOFT_ROWS, 256);

    let mut store = OutlineStore::default();
    let chunk = Built {
        texels: vec![[1, 0, 0, 0]; WIDTH as usize * 64],
        bbox: [0.0, 0.0, 10.0, 10.0],
        upem: 1000.0,
    };
    // Single-frame burst past ACTIVE_SOFT_ROWS (5 * 64 = 320 rows < MAX_ROWS) succeeds without
    // setting `full`, flags `exceeds_active_soft_rows()`, and does NOT force a hard CPU reset.
    for i in 0..5u32 {
        assert!(
            matches!(
                store.glyph(key(500 + i), || Some(Built { texels: chunk.texels.clone(), ..chunk })),
                Found::Outline(_),
            ),
            "single-frame burst chunk {i} must fit under MAX_ROWS",
        );
    }
    assert!(!store.full);
    assert!(store.rows() > OutlineStore::ACTIVE_SOFT_ROWS);
    assert!(store.exceeds_active_soft_rows());
    let gen0 = store.generation();

    // Neither pinned nor unpinned `OutlineStore::begin_frame` discards CPU-backed records at
    // ACTIVE_SOFT_ROWS (preventing every-frame thrash on Apple Silicon / wasm32); GPU-backed
    // `Atlas::begin_outline_frame` promotes settled fills without eviction instead.
    assert!(!store.begin_frame(true));
    assert!(!store.begin_frame(false));
    assert_eq!(store.generation(), gen0);
    assert_eq!(store.glyph_entries(), 5);

    // Hard overflow (`self.full`) still resets on unpinned `begin_frame(false)`.
    store.full = true;
    assert!(!store.begin_frame(true), "pinned frame must not reset hard-full store");
    assert!(store.begin_frame(false), "unpinned frame must reset hard-full store");
    assert!(store.generation() > gen0);
    assert!(!store.has_records());
    assert!(!store.exceeds_active_soft_rows());
    assert_eq!(store.glyph_entries(), 0);
}

#[test]
fn support_masks_only_queues_fills_without_drawing_outlines() {
    use crate::outline::Emit;
    use crate::{FontSmoothing, TextStyle, TextSystem};

    assert!(Support::Untried.draws_outlines());
    assert!(!Support::Untried.queues_fills());
    assert!(!Support::MasksOnly.draws_outlines());
    assert!(Support::MasksOnly.queues_fills());
    assert!(Support::Drawn.draws_outlines());
    assert!(Support::Drawn.queues_fills());
    assert!(!Support::Unavailable.draws_outlines());
    assert!(!Support::Unavailable.queues_fills());

    for mode in [FontSmoothing::Windfoil, FontSmoothing::WindfoilChromium] {
        let mut ts = TextSystem::default();
        ts.set_font_smoothing(mode);
        ts.atlas.outlines.set_support(Support::MasksOnly);
        assert!(!ts.draws_outlines(), "{mode:?} under MasksOnly must not draw outlines");
        assert_eq!(ts.moving_emit(), Emit::Atlas, "{mode:?} moving_emit must stay Emit::Atlas");
        assert!(ts.begin_text(1, true).is_empty(), "{mode:?} moving begin_text must not request PlaceMasks");
        assert_eq!(ts.emit(), Emit::Atlas, "{mode:?} moving begin_text must emit Emit::Atlas");

        let layout = ts.layout_rich("Cached CPU Windfoil", &[], TextStyle::new(15.0, 400.0), 1.0, None);
        let mut quads = Vec::new();
        ts.glyphs_for_layout(&layout, 1.0, [0.0, 0.0], true, &mut quads);
        assert!(!quads.is_empty());
        assert!(quads.iter().all(|q| q.outline.is_none()), "{mode:?} under MasksOnly must emit atlas quads");
        assert!(ts.atlas.has_pending_fills(), "{mode:?} under MasksOnly must queue fills for batch fill_masks");

        // Switching to GPU `Support::Drawn` restores per-pixel outline emission for moving text.
        ts.atlas.outlines.set_support(Support::Drawn);
        assert!(ts.draws_outlines(), "{mode:?} under Drawn must draw outlines");
        assert_eq!(ts.moving_emit(), Emit::Outline);
    }
}

#[test]
fn outline_gauge_tracks_glyphs_and_hints_tables_and_glyph_with_reuses_scratch() {
    let mut store = OutlineStore::default();
    assert_eq!(store.gauge.bytes(), 0);
    assert!(matches!(store.glyph(key(1), || None), Found::Empty));
    assert_eq!(store.cpu_texel_bytes(), 0);
    assert!(store.cpu_table_bytes() > 0, "empty glyph entry must be accounted in table bytes");
    assert_eq!(store.gauge.bytes(), store.cpu_heap_bytes());

    let mut scratch: Vec<[u32; 4]> = Vec::with_capacity(32);
    let ptr = scratch.as_ptr();
    for id in 2..10u32 {
        let found = store.glyph_with(key(id), &mut scratch, |buf| {
            buf.clear();
            buf.extend_from_slice(&[[1, 0, 0, 0]; 8]);
            Some(crate::outline::ExtractedMeta { bbox: [0.0; 4], upem: 1000.0 })
        });
        assert!(matches!(found, Found::Outline(_)));
    }
    assert_eq!(scratch.as_ptr(), ptr, "glyph_with must reuse caller texel scratch without realloc");
    assert_ne!(store.hint([2.0; 11]), 0);
    assert_eq!(store.gauge.bytes(), store.cpu_heap_bytes());

    store.release();
    assert_eq!(store.cpu_table_bytes(), 0);
    assert_eq!(store.gauge.bytes(), 0);
}

#[test]
fn cached_glyph_and_record_empty_preserve_cache_hits_and_empty_pruning() {
    let mut store = OutlineStore::default();
    assert!(store.cached_glyph(&key(1)).is_none());
    assert!(store.cached_glyph(&key(2)).is_none());

    let texels = [[1, 1, 0, 0], [2, 1, 0, 0], [42, 0, 0, 0], [0, 0, 0, 0]];
    let Found::Outline(inserted) = store.insert_glyph_texels(key(1), &texels, [1.0, 2.0, 3.0, 4.0], 2048.0) else {
        panic!("expected inserted Outline");
    };
    let Some(Found::Outline(cached)) = store.cached_glyph(&key(1)) else {
        panic!("cached_glyph must return Outline hit for inserted glyph");
    };
    assert_eq!(cached.record, inserted.record);
    assert_eq!(cached.bbox.map(f32::to_bits), inserted.bbox.map(f32::to_bits));
    assert_eq!(cached.upem.to_bits(), inserted.upem.to_bits());

    store.record_empty(key(2));
    assert!(matches!(store.cached_glyph(&key(2)), Some(Found::Empty)));
    assert_eq!(store.empty_glyphs, 1);
    assert_eq!(store.gauge.bytes(), store.cpu_heap_bytes());

    for i in 0..=MAX_EMPTY_GLYPHS as u32 {
        store.record_empty(key(10_000 + i));
    }
    assert!(store.empty_glyphs <= MAX_EMPTY_GLYPHS, "record_empty must prune once MAX_EMPTY_GLYPHS is reached");
    assert!(matches!(store.cached_glyph(&key(1)), Some(Found::Outline(_))), "empty pruning must keep live outlines");
    assert_eq!(store.gauge.bytes(), store.cpu_heap_bytes());
}
