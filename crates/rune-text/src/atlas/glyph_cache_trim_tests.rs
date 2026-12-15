use super::*;

const PROSE: &str = "Amber lantern orchard quiet harbor, copper meadow signal drift. Pebble willow \
    ember tide under a juniper kestrel; nimbus opal prism. Ffi fjord Wave AVAT 0123456789.";

fn bits(quads: &[GlyphQuad]) -> Vec<[u32; 9]> {
    quads
        .iter()
        .map(|q| {
            let [x, y, w, h] = q.rect.map(f32::to_bits);
            [
                x,
                y,
                w,
                h,
                q.uv[0].to_bits(),
                q.uv[1].to_bits(),
                q.ink,
                q.byte,
                q.color,
            ]
        })
        .collect()
}

fn direct(
    ts: &mut TextSystem,
    l: &BrokenParagraph,
    origin: [f32; 2],
    k: f32,
    bytes: bool,
    band: std::ops::Range<f32>,
) -> Vec<[u32; 9]> {
    let mut out = Vec::new();
    ts.glyphs_in_band(l, origin, k, bytes, band, &mut out);
    bits(&out)
}

fn cached(
    ts: &mut TextSystem,
    l: &Rc<BrokenParagraph>,
    origin: [f32; 2],
    k: f32,
    bytes: bool,
    band: std::ops::Range<f32>,
) -> Vec<[u32; 9]> {
    let mut out = Vec::new();
    ts.glyphs_in_band_cached(l, origin, k, bytes, band, &mut out);
    bits(&out)
}

/// Active soft trim (`trim_with(false, ...)`) keeps mounted (`refs > 1`) entries warm for
/// `< MOUNTED_COLD_FRAMES` (180) frames, evicts them once unpainted for `>= 180` frames while
/// preserving visible painted entries, and keeps `rune.text.caches` gauge synced.
#[test]
fn active_soft_trim_evicts_cold_mounted_entries_at_180_frames_and_keeps_visible() {
    assert_eq!(MOUNTED_COLD_FRAMES, 180);
    assert_eq!(ACTIVE_SOFT_BYTES, 512 << 10);

    let mut ts = TextSystem::default();
    ts.set_glyph_inks(Color::WHITE, &[]);
    let all = f32::NEG_INFINITY..f32::INFINITY;
    let style = TextStyle::new(13.0, 400.0);

    ts.begin_frame();
    let cold_mounted = ts.layout_rich("Mounted offscreen paragraph", &[], style, 2.0, None);
    let visible = ts.layout_rich("Visible active paragraph", &[], style, 2.0, None);
    assert_eq!(Rc::strong_count(&cold_mounted), 2);
    let cold_key = Rc::as_ptr(&cold_mounted).addr();
    let vis_key = Rc::as_ptr(&visible).addr();
    let _ = cached(&mut ts, &cold_mounted, [0.0, 0.0], 1.0, false, all.clone());
    let want_vis = cached(&mut ts, &visible, [0.0, 0.0], 1.0, false, all.clone());
    assert_eq!(ts.glyph_cache.len(), 2);

    // 179 unpainted frames (< 180): mounted offscreen entry stays warm during active trim.
    for _ in 0..179 {
        ts.begin_frame();
    }
    assert_eq!(
        cached(&mut ts, &visible, [0.0, 0.0], 1.0, false, all.clone()),
        want_vis
    );
    ts.trim_unused();
    assert_eq!(
        ts.glyph_cache.len(),
        2,
        "mounted entry unpainted for 179 frames stays warm"
    );

    // 180 unpainted frames (>= 180): mounted offscreen entry evicts while visible stays cached.
    ts.begin_frame();
    assert_eq!(
        cached(&mut ts, &visible, [0.0, 0.0], 1.0, false, all.clone()),
        want_vis
    );
    ts.trim_unused();
    assert_eq!(
        ts.glyph_cache.len(),
        1,
        "mounted entry unpainted for >= 180 frames must evict"
    );
    assert!(!ts.glyph_cache.entries.keys().any(|k| k.layout == cold_key));
    assert!(ts.glyph_cache.entries.keys().any(|k| k.layout == vis_key));
    assert_eq!(
        ts.glyph_cache.bytes(),
        ts.glyph_cache
            .entries
            .values()
            .map(Entry::size)
            .sum::<usize>()
    );
    if procwatch::gauges_enabled() {
        assert_eq!(
            ts.glyph_cache.gauge_bytes(),
            ts.glyph_cache.retained_bytes()
        );
    }

    // Visible entry still replays with zero re-flattening; scrolling cold_mounted back re-flattens cleanly.
    let flat_before = ts.glyph_cache.flattened;
    assert_eq!(
        cached(&mut ts, &visible, [0.0, 0.0], 1.0, false, all.clone()),
        want_vis
    );
    assert_eq!(ts.glyph_cache.flattened, flat_before);
    let want_cold = direct(&mut ts, &cold_mounted, [0.0, 0.0], 1.0, false, all.clone());
    assert_eq!(
        cached(&mut ts, &cold_mounted, [0.0, 0.0], 1.0, false, all),
        want_cold
    );
    drop((cold_mounted, visible));
}

/// Active soft trim enforces `ACTIVE_SOFT_BYTES` (512 KiB) even after `shrink_to_fit()` by
/// evicting oldest-first LRU entries strictly older than `SOFT_TRIM_STALE_FRAMES` (120) and
/// younger than `MOUNTED_COLD_FRAMES` (180): age-165 entries evict ahead of age-135 entries,
/// while exact-boundary age-120 and fresh age-0 entries survive untouched.
#[test]
fn active_soft_trim_lru_evicts_oldest_cohort_past_active_soft_bytes_and_preserves_120_boundary() {
    let mut ts = TextSystem::default();
    ts.set_glyph_inks(Color::WHITE, &[]);
    let all = f32::NEG_INFINITY..f32::INFINITY;
    let style = TextStyle::new(13.0, 400.0);

    // Frame 1: seed older cohort (> 384 KiB post-shrink) and shrink slack while age == 0.
    ts.begin_frame();
    let mut held = Vec::new();
    let mut older_keys = Vec::new();
    for i in 0..80 {
        let l = ts.layout_rich(
            &format!("older {i} {}", PROSE.repeat(10)),
            &[],
            style,
            2.0,
            Some(300.0),
        );
        older_keys.push(Rc::as_ptr(&l).addr());
        let _ = cached(&mut ts, &l, [0.0, 0.0], 1.0, false, all.clone());
        held.push(l);
        if ts
            .glyph_cache
            .entries
            .values()
            .map(|e| e.glyphs.len() * size_of::<Glyph>())
            .sum::<usize>()
            > (384 << 10)
        {
            break;
        }
    }
    ts.trim_unused();
    let older_shrunk_bytes = ts.glyph_cache.bytes();
    assert!(
        older_shrunk_bytes > (384 << 10),
        "older cohort post-shrink bytes: {older_shrunk_bytes}"
    );
    assert_eq!(
        ts.glyph_cache.len(),
        older_keys.len(),
        "age-0 trim keeps all older entries"
    );

    // Advance 30 frames (frame 31): seed newer cohort (> 224 KiB post-shrink, well below 512 KiB
    // on its own while pushing combined post-shrink bytes > 640 KiB > ACTIVE_SOFT_BYTES).
    for _ in 0..30 {
        ts.begin_frame();
    }
    let mut newer_keys = Vec::new();
    for i in 0..80 {
        let l = ts.layout_rich(
            &format!("newer {i} {}", PROSE.repeat(10)),
            &[],
            style,
            2.0,
            Some(300.0),
        );
        newer_keys.push(Rc::as_ptr(&l).addr());
        let _ = cached(&mut ts, &l, [0.0, 0.0], 1.0, false, all.clone());
        held.push(l);
        let newer_glyph_bytes: usize = ts
            .glyph_cache
            .entries
            .iter()
            .filter(|(k, _)| newer_keys.contains(&k.layout))
            .map(|(_, e)| e.glyphs.len() * size_of::<Glyph>())
            .sum();
        if newer_glyph_bytes > (224 << 10) {
            break;
        }
    }
    // Trim while older cohort is age 30 (<= 120) and newer is age 0: shrinks Vec slack, evicts 0.
    ts.trim_unused();
    let combined_shrunk_bytes = ts.glyph_cache.bytes();
    let newer_shrunk_bytes = combined_shrunk_bytes - older_shrunk_bytes;
    assert_eq!(ts.glyph_cache.len(), older_keys.len() + newer_keys.len());
    assert!(
        combined_shrunk_bytes > ACTIVE_SOFT_BYTES + (128 << 10),
        "combined post-shrink bytes must exceed ACTIVE_SOFT_BYTES: {combined_shrunk_bytes}",
    );
    assert!(
        newer_shrunk_bytes < ACTIVE_SOFT_BYTES - (128 << 10),
        "newer cohort alone must fit well inside ACTIVE_SOFT_BYTES: {newer_shrunk_bytes}",
    );

    // Advance 15 frames (frame 46): paint exact-boundary entry (will be age == 120 at trim).
    for _ in 0..15 {
        ts.begin_frame();
    }
    let boundary = ts.layout_rich("Boundary 120-frame entry", &[], style, 2.0, None);
    let boundary_key = Rc::as_ptr(&boundary).addr();
    let _ = cached(&mut ts, &boundary, [0.0, 0.0], 1.0, false, all.clone());

    // Advance 120 frames (frame 166): ages are older=165 (< 180), newer=135, boundary=120, hot=0.
    for _ in 0..120 {
        ts.begin_frame();
    }
    let hot = ts.layout_rich("Current visible header", &[], style, 2.0, None);
    let hot_key = Rc::as_ptr(&hot).addr();
    let _ = cached(&mut ts, &hot, [0.0, 0.0], 1.0, false, all);

    let len_before = ts.glyph_cache.len();
    assert_eq!(len_before, older_keys.len() + newer_keys.len() + 2);
    assert!(ts.glyph_cache.bytes() > ACTIVE_SOFT_BYTES);

    ts.trim_unused();

    assert!(
        ts.glyph_cache.len() < len_before,
        "LRU eviction must actually drop entries"
    );
    assert!(
        ts.glyph_cache.bytes() <= ACTIVE_SOFT_BYTES,
        "active soft trim exceeded ACTIVE_SOFT_BYTES: {} > {ACTIVE_SOFT_BYTES}",
        ts.glyph_cache.bytes(),
    );
    let older_surviving = older_keys
        .iter()
        .filter(|&&ptr| ts.glyph_cache.entries.keys().any(|k| k.layout == ptr))
        .count();
    let newer_surviving = newer_keys
        .iter()
        .filter(|&&ptr| ts.glyph_cache.entries.keys().any(|k| k.layout == ptr))
        .count();
    assert!(
        older_surviving < older_keys.len(),
        "age-165 cohort must evict entries first"
    );
    assert_eq!(
        newer_surviving,
        newer_keys.len(),
        "age-135 cohort must stay intact while age-165 eviction brings bytes <= ACTIVE_SOFT_BYTES",
    );
    assert!(
        ts.glyph_cache
            .entries
            .keys()
            .any(|k| k.layout == boundary_key),
        "age-120 entry (<= SOFT_TRIM_STALE_FRAMES) must not be evicted by active LRU cap",
    );
    assert!(
        ts.glyph_cache.entries.keys().any(|k| k.layout == hot_key),
        "fresh age-0 entry must survive"
    );
    assert_eq!(
        ts.glyph_cache.bytes(),
        ts.glyph_cache
            .entries
            .values()
            .map(Entry::size)
            .sum::<usize>()
    );
    if procwatch::gauges_enabled() {
        assert_eq!(
            ts.glyph_cache.gauge_bytes(),
            ts.glyph_cache.retained_bytes()
        );
    }
    drop((held, boundary, hot));
}

#[test]
fn glyph_cache_entries_table_shrinks_with_1_25x_hysteresis_and_syncs_gauge() {
    let mut ts = TextSystem::default();
    ts.set_glyph_inks(Color::WHITE, &[]);
    let all = f32::NEG_INFINITY..f32::INFINITY;
    let style = TextStyle::new(13.0, 400.0);

    // Seed 320 cached entries (512-bucket table, capacity == 448), holding 160 mounted.
    ts.begin_frame();
    let mut held = Vec::with_capacity(160);
    for i in 0..320 {
        let l = ts.layout_rich(&format!("gc cap {i:03}"), &[], style, 1.0, None);
        let _ = cached(&mut ts, &l, [0.0, 0.0], 1.0, false, all.clone());
        if i < 160 {
            held.push(l);
        }
    }
    ts.end_commit();
    ts.end_commit();
    let peak_cap = ts.glyph_cache.entries.capacity();
    assert!(
        peak_cap >= 448,
        "320 entries should allocate a 512-bucket table, got cap {peak_cap}",
    );

    // Advance past SOFT_TRIM_STALE_FRAMES (120) so the 160 cache-only unheld entries become
    // eligible for soft active eviction even while the 16 MiB layout cache retains their layouts.
    for _ in 0..=120 {
        ts.begin_frame();
        ts.end_commit();
    }

    // Soft active trim drops the 160 stale unheld entries; 1.25x hysteresis shrinks the map
    // from 512 buckets (`448`) down to 256 buckets (`224`, which 2x left unshrunk).
    ts.trim_unused();
    assert_eq!(ts.glyph_cache.len(), 160);
    let active_cap = ts.glyph_cache.entries.capacity();
    assert!(
        active_cap < peak_cap,
        "1.25x hysteresis must shrink GlyphCache::entries for 160 live entries, got {active_cap}",
    );
    if procwatch::gauges_enabled() {
        assert_eq!(
            ts.glyph_cache.gauge_bytes(),
            ts.glyph_cache.retained_bytes()
        );
    }

    // Idle rest keeping 80 entries shrinks further from 256 buckets down to 128 buckets and stays stable.
    ts.begin_frame();
    for l in &held[..80] {
        let _ = cached(&mut ts, l, [0.0, 0.0], 1.0, false, all.clone());
    }
    ts.rest();
    assert_eq!(ts.glyph_cache.len(), 80);
    let rest_cap = ts.glyph_cache.entries.capacity();
    assert!(
        rest_cap < active_cap,
        "idle rest must shrink GlyphCache::entries further for 80 entries, got {rest_cap}",
    );
    if procwatch::gauges_enabled() {
        assert_eq!(
            ts.glyph_cache.gauge_bytes(),
            ts.glyph_cache.retained_bytes()
        );
    }
    ts.rest();
    assert_eq!(ts.glyph_cache.entries.capacity(), rest_cap);
    drop(held);
}

#[test]
fn idle_rest_224_to_225_to_224_cycle_does_not_thrash_entries_table() {
    let mut ts = TextSystem::default();
    ts.set_glyph_inks(Color::WHITE, &[]);
    let all = f32::NEG_INFINITY..f32::INFINITY;
    let style = TextStyle::new(13.0, 400.0);

    // Seed 225 cached entries so the table allocates 512 buckets (`capacity == 448`).
    ts.begin_frame();
    let mut held = Vec::with_capacity(225);
    for i in 0..225 {
        let l = ts.layout_rich(&format!("gc cycle {i:03}"), &[], style, 1.0, None);
        let _ = cached(&mut ts, &l, [0.0, 0.0], 1.0, false, all.clone());
        held.push(l);
    }
    let peak_cap = ts.glyph_cache.entries.capacity();
    assert!(
        peak_cap >= 448,
        "225 entries should allocate a 512-bucket table, got cap {peak_cap}",
    );
    let pinned_layout = Rc::as_ptr(&held[0]).addr();
    let entry_addr = |gc: &GlyphCache| {
        gc.entries
            .iter()
            .find(|(k, _)| k.layout == pinned_layout)
            .map(|(_, e)| std::ptr::from_ref(e).addr())
            .expect("pinned entry must stay in GlyphCache")
    };
    let pinned_addr = entry_addr(&ts.glyph_cache);

    // Repeated 224 -> 225 -> 224 rest/wake cycles keep 25% headroom (`224 * 1.25 = 280 > 224`)
    // instead of shrinking to 0 free slots and rehashing back to 512 buckets on the next entry.
    // Tombstones can decrement `capacity()` (e.g. 448 -> 447) without reallocating, so check
    // both `>= 280` headroom and an unchanged surviving entry address across every cycle.
    for cycle in 0..3 {
        ts.begin_frame();
        for l in &held[..224] {
            let _ = cached(&mut ts, l, [0.0, 0.0], 1.0, false, all.clone());
        }
        ts.rest();
        assert_eq!(ts.glyph_cache.len(), 224);
        assert!(
            ts.glyph_cache.entries.capacity() >= 280,
            "cycle {cycle}: idle rest at 224 entries must preserve 25% headroom without shrinking to 0 slack, got {}",
            ts.glyph_cache.entries.capacity(),
        );
        assert_eq!(
            entry_addr(&ts.glyph_cache),
            pinned_addr,
            "cycle {cycle}: idle rest at 224 entries must not reallocate or rehash",
        );

        let _ = cached(&mut ts, &held[224], [0.0, 0.0], 1.0, false, all.clone());
        assert_eq!(ts.glyph_cache.len(), 225);
        assert!(
            ts.glyph_cache.entries.capacity() >= 280,
            "cycle {cycle}: waking to 225 entries must keep headroom, got {}",
            ts.glyph_cache.entries.capacity(),
        );
        assert_eq!(
            entry_addr(&ts.glyph_cache),
            pinned_addr,
            "cycle {cycle}: waking to 225 entries must not rehash or regrow",
        );
        if procwatch::gauges_enabled() {
            assert_eq!(
                ts.glyph_cache.gauge_bytes(),
                ts.glyph_cache.retained_bytes(),
            );
        }
    }

    // Dropping further to 160 entries (`160 * 1.25 = 200 <= 224`) still shrinks cleanly.
    ts.begin_frame();
    for l in &held[..160] {
        let _ = cached(&mut ts, l, [0.0, 0.0], 1.0, false, all.clone());
    }
    ts.rest();
    assert_eq!(ts.glyph_cache.len(), 160);
    assert!(
        ts.glyph_cache.entries.capacity() < peak_cap,
        "idle rest at 160 entries must still shrink below {peak_cap}, got {}",
        ts.glyph_cache.entries.capacity(),
    );
    drop(held);
}

#[test]
fn atlas_gpu_only_counts_track_inserts_fills_evictions_and_skip_clean_pages_in_o1() {
    use crate::atlas::fill::Fill;
    use crate::atlas::{ATLAS_SIZE, Atlas, GlyphKey};

    let key = |g: u32| GlyphKey::new(1, 0, g, 16f32.to_bits(), 0, 0, 0, 0, 0, 0, false);
    let fill = |rec: u32| Fill {
        record: rec,
        hint: 0,
        scale: 1.0,
        radius: 0.0,
        pen: [0.0; 2],
        coverage: 0,
    };

    let mut atlas = Atlas::new();
    atlas.outlines = crate::outline::OutlineStore::from_texels(vec![[0; 4], [1, 0, 0, 0]]);
    assert_eq!(atlas.gpu_only_count(0), 0);
    assert_eq!(atlas.gpu_only_count(1), 0);
    assert!(!atlas.has_gpu_masks_on_page(0));

    // Place a CPU mask on page 0 and a GPU fill on page 1 (by filling page 0 first with a large
    // CPU mask so the GPU fill lands on page 1).
    let big = vec![5u8; 1500 * 1500];
    let _cpu0 = atlas.put(1500, 1500, &big, 0, 0).expect("page 0 CPU mask");
    assert_eq!(atlas.gpu_only_count(0), 0);

    let g1 = atlas
        .reserve(key(1), 1200, 1200, 0, 0, fill(1))
        .expect("page 1 GPU fill");
    assert_eq!(g1.page, 1);
    assert_eq!(atlas.gpu_only_count(0), 0);
    assert_eq!(atlas.gpu_only_count(1), 1);
    assert!(!atlas.has_gpu_masks_on_page(0));
    assert_eq!(atlas.take_fills().len(), 1);
    assert_eq!(atlas.gpu_only_count(1), 1);

    // `rows_uploaded` on clean page 0 skips in O(1) without touching page 1's GPU fill.
    atlas.rows_uploaded(0, (0, ATLAS_SIZE));
    assert!(!atlas.has_pending_fills());
    assert_eq!(atlas.gpu_only_count(1), 1);

    // `rows_uploaded` on page 1 re-queues page 1's fill, then `take_cpu_fills` converts it to
    // CPU-uploaded and decrements `gpu_only_count(1)` back to 0.
    atlas.rows_uploaded(1, (0, ATLAS_SIZE));
    assert!(atlas.has_pending_fills());
    assert_eq!(atlas.take_cpu_fills().len(), 1);
    assert_eq!(atlas.gpu_only_count(1), 0);
    assert!(!atlas.outline_fills);

    // Reserve on page 0 and verify `evict_page(0)` and `release_masks()` clear counts cleanly.
    atlas.evict_page(0);
    let g0 = atlas
        .reserve(key(2), 16, 16, 0, 0, fill(1))
        .expect("page 0 GPU fill");
    assert_eq!(g0.page, 0);
    assert_eq!(atlas.gpu_only_count(0), 1);
    atlas.evict_page(0);
    assert_eq!(atlas.gpu_only_count(0), 0);
    assert!(!atlas.outline_fills);

    atlas.reserve(key(3), 16, 16, 0, 0, fill(1)).expect("page 0 fill");
    assert_eq!(atlas.gpu_only_count(0), 1);
    atlas.release_masks();
    assert_eq!(atlas.gpu_only_count(0), 0);
    assert!(!atlas.outline_fills);
}

#[test]
fn cold_trim_and_rest_reclaim_idle_overflow_pages_and_sparse_tall_page0() {
    use crate::atlas::ATLAS_SIZE;

    // 1. Trailing `Use::Idle` overflow pages are evicted and popped on ColdTrim while active
    //    pages stay intact.
    let mut ts = TextSystem::default();
    let big = vec![9u8; 1500 * 1500];
    let small = vec![3u8; 32 * 32];
    let s0 = ts.atlas.put(32, 32, &small, 0, 0).expect("page 0 chrome");
    assert_eq!(s0.page, 0);
    assert!(ts.atlas.put(1500, 1500, &big, 0, 0).is_some());
    assert!(ts.atlas.put(1500, 1500, &big, 0, 0).is_some());
    assert!(ts.atlas.page_count() >= 2, "expected overflow page 1");
    for p in 0..ts.atlas.page_count() {
        let _ = ts.atlas.take_dirty_rect(p);
    }

    // Frame 1: page 1 is `LastFrame` (not idle yet) -> ColdTrim keeps it.
    ts.begin_frame();
    ts.touch_quad(0, 32 * 32);
    assert!(!ts.trim_after_view_close());
    assert!(
        ts.atlas.page_count() >= 2,
        "LastFrame overflow page must survive ColdTrim"
    );

    // Frame 2: page 1 transitions to `Use::Idle` while page 0 stays `ThisFrame` -> ColdTrim
    // evicts & pops page 1 while preserving page 0's generation and chrome mask.
    let gen0_before = ts.atlas.page_epoch(0);
    let global_before = ts.atlas.global_clock();
    ts.begin_frame();
    ts.touch_quad(0, 32 * 32);
    let bytes_before = ts.atlas.cpu_bytes();
    assert!(ts.trim_after_view_close(), "evicting/popping idle page 1 must report reclaimed=true");
    assert_eq!(
        ts.atlas.page_count(),
        1,
        "Use::Idle overflow page 1 must be evicted and popped on ColdTrim"
    );
    assert_eq!(
        ts.atlas.page_epoch(0),
        gen0_before,
        "active page 0 must keep its generation across page-1 reclaim"
    );
    assert_eq!(
        ts.atlas.global_clock(),
        global_before,
        "single-page overflow reclaim must not advance global_clock"
    );
    assert!(
        ts.atlas.cpu_bytes() < bytes_before,
        "popping idle overflow page must reclaim CPU bytes ({bytes_before} -> {})",
        ts.atlas.cpu_bytes()
    );

    // 2. `Use::Idle` page 0 with `used_rows >= 1024`, live density `< 12.5%`, and zero dirty/pending
    //    fills resets and frees its 4 MiB CPU buffer on `rest()` (`GiveBackUnused`).
    let mut ts0 = TextSystem::default();
    let tall_strip = vec![4u8; 16 * 1200];
    let g = ts0.atlas.put(16, 1200, &tall_strip, 0, 0).expect("tall sparse page 0");
    assert_eq!(g.page, 0);
    assert!(ts0.atlas.page_used_rows(0) >= 1024);
    // Dirty rows still pending -> must NOT reclaim yet.
    ts0.begin_frame();
    ts0.begin_frame();
    assert!(!ts0.rest(), "dirty page 0 must not report reclaimed");
    assert!(
        ts0.atlas.page_used_rows(0) >= 1024,
        "dirty page 0 must not reset before upload"
    );

    // Drain dirty rows: now `Use::Idle`, `used_rows >= 1024`, live density = 0 < 12.5% -> resets!
    let _ = ts0.atlas.take_dirty_rect(0);
    assert!(ts0.atlas.cpu_bytes() >= (1024 * ATLAS_SIZE) as usize);
    assert!(ts0.rest(), "resetting idle sparse tall page 0 must report reclaimed=true");
    assert_eq!(
        ts0.atlas.page_used_rows(0),
        0,
        "idle sparse tall page 0 must reset on rest()"
    );
    assert_eq!(
        ts0.atlas.cpu_bytes(),
        0,
        "reset page 0 must free its CPU buffer on rest()"
    );
}

#[test]
fn evict_to_and_rest_pin_mounted_rc_layouts_without_touch_kept_layouts() {
    let _lang = crate::ThreadLanguageGuard::new();
    let mut text = TextSystem::with_config(FontConfig::new().system_fonts(false));
    let style = TextStyle::new(13.0, 400.0);

    // Commit 0: hold one layout Rc (mounted node) while dropping 300 large unheld layouts.
    let kept = text.layout_rich(
        "Mounted layout pinned solely by Rc::strong_count > 1 across commits and rest",
        &[],
        style,
        1.0,
        Some(280.0),
    );
    let kept_ptr = Rc::as_ptr(&kept);
    let big_body = "alpha beta gamma delta epsilon zeta eta theta iota kappa ".repeat(40);
    for i in 0..300 {
        drop(text.layout_rich(&format!("{i:03} {big_body}"), &[], style, 1.0, Some(320.0)));
    }
    text.end_commit();

    // Advance several commits WITHOUT calling `touch_kept_layouts()`: `evict_to` must preserve
    // `kept` even when stale bytes exceed `STALE_BYTES`.
    for c in 0..4 {
        drop(text.layout_rich(&format!("transient commit {c} {big_body}"), &[], style, 1.0, Some(320.0)));
        text.end_commit();
    }

    // Idle `rest()` also preserves `kept` while dropping unheld stale layouts.
    text.rest();
    let shaped_before = text.shaped;
    drop(kept);
    let reused = text.layout_rich(
        "Mounted layout pinned solely by Rc::strong_count > 1 across commits and rest",
        &[],
        style,
        1.0,
        Some(140.0),
    );
    assert_eq!(
        text.shaped, shaped_before,
        "pinned mounted layout must survive end_commit() and rest() without touch_kept_layouts()"
    );
    assert_eq!(
        Rc::as_ptr(&reused),
        kept_ptr,
        "post-rest resize must re-break the pinned layout Rc in place"
    );
}

#[test]
fn emit_key_alpha_atlas_ignores_color_epoch_and_single_page_eviction() {
    let mut ts = TextSystem::default();
    let alpha0 = ts.emit_key_alpha_atlas();
    let global0 = ts.emit_key_global();
    let full0 = ts.emit_key();

    // Bumping `color_epoch` changes `emit_key()` and `emit_key_global()`, but NOT
    // `emit_key_alpha_atlas()` (TextQuads never caches colour emoji glyphs).
    ts.color_epoch = ts.color_epoch.wrapping_add(1);
    assert_ne!(ts.emit_key(), full0);
    assert_ne!(ts.emit_key_global(), global0);
    assert_eq!(ts.emit_key_alpha_atlas(), alpha0);

    // Single-page eviction changes `emit_key()` (`atlas.clock`) and that page's epoch,
    // while keeping `emit_key_alpha_atlas()` stable so other pages' TextQuads stay warm.
    let gen0_before = ts.atlas.page_epoch(0);
    ts.atlas.evict_page(0);
    assert_ne!(ts.atlas.page_epoch(0), gen0_before);
    assert_eq!(ts.emit_key_alpha_atlas(), alpha0);

    // Global `release_masks()` advances `global_clock()` and invalidates `emit_key_alpha_atlas()`.
    ts.release_masks();
    assert_ne!(ts.emit_key_alpha_atlas(), alpha0);
}

#[test]
fn dense_idle_page0_is_preserved_while_sparse_tall_idle_page0_is_compacted() {
    use crate::atlas::ATLAS_SIZE;

    // 1. Densely populated idle page 0 (>= 12.5% live density on its last active frame) must NOT
    //    be evicted or reset when going idle on `rest()` or `trim_after_view_close()`.
    let mut dense = TextSystem::default();
    let block = vec![7u8; 1000 * 1100]; // 1,100,000 texels on ~1102 rows (~48.7% >= 12.5%)
    let g = dense
        .atlas
        .put(1000, 1100, &block, 0, 0)
        .expect("dense page 0 block");
    assert_eq!(g.page, 0);
    assert!(dense.atlas.page_used_rows(0) >= 1024);
    let _ = dense.atlas.take_dirty_rect(0);
    let gen0_before = dense.atlas.page_epoch(0);

    // Two quiet frames transition page 0 to `Use::Idle` while retaining `last_active_live_texels`.
    dense.begin_frame();
    dense.begin_frame();
    dense.trim_after_view_close();
    assert_eq!(
        dense.atlas.page_epoch(0),
        gen0_before,
        "dense idle page 0 (>= 12.5% density) must survive ColdTrim"
    );
    assert!(dense.atlas.page_used_rows(0) >= 1024);

    dense.rest();
    assert_eq!(
        dense.atlas.page_epoch(0),
        gen0_before,
        "dense idle page 0 (>= 12.5% density) must survive idle rest()"
    );
    assert!(dense.atlas.cpu_bytes() >= (1024 * ATLAS_SIZE) as usize);

    // 2. If a subsequent active frame touches only a tiny chrome strip (< 12.5% of the tall page)
    //    and then goes idle, `last_active_live_texels` drops below 12.5% and `rest()` compacts it.
    let chrome = vec![3u8; 32 * 32];
    let c = dense
        .atlas
        .put(32, 32, &chrome, 0, 0)
        .expect("small chrome mask on tall page 0");
    assert_eq!(c.page, 0);
    let _ = dense.atlas.take_dirty_rect(0);
    dense.begin_frame(); // active frame ends with live_texels == 32*32 -> last_active = 1024
    dense.begin_frame(); // now Use::Idle with last_active_live_texels == 1024 (< 12.5%)
    dense.rest();
    assert_ne!(
        dense.atlas.page_epoch(0),
        gen0_before,
        "sparse tall idle page 0 (< 12.5% last active density) must reset on rest()"
    );
    assert_eq!(dense.atlas.page_used_rows(0), 0);
    assert_eq!(dense.atlas.cpu_bytes(), 0);
}

#[test]
fn hash_and_deque_usable_cap_guards_repeat_shrink_to() {
    use std::collections::{HashMap, HashSet, VecDeque};

    fn check_map<K: Eq + std::hash::Hash, V>(cap: usize) {
        let mut map: HashMap<K, V> = HashMap::with_capacity(256);
        let limit = crate::hash_usable_cap(cap);
        assert!(map.capacity() > limit);
        map.shrink_to(cap);
        assert!(
            map.capacity() <= limit,
            "HashMap::shrink_to({cap}) left capacity {} > hash_usable_cap({cap}) = {limit}",
            map.capacity()
        );
    }

    fn check_set<K: Eq + std::hash::Hash>(cap: usize) {
        let mut set: HashSet<K> = HashSet::with_capacity(256);
        let limit = crate::hash_usable_cap(cap);
        assert!(set.capacity() > limit);
        set.shrink_to(cap);
        assert!(
            set.capacity() <= limit,
            "HashSet::shrink_to({cap}) left capacity {} > hash_usable_cap({cap}) = {limit}",
            set.capacity()
        );
    }

    for cap in [0usize, 1, 2, 3, 4, 7, 8, 14, 15, 16, 20, 28, 32, 56, 64, 112, 128] {
        check_map::<u8, u8>(cap);
        check_map::<u64, u64>(cap);
        check_map::<u64, [u64; 8]>(cap);
        check_set::<u8>(cap);
        check_set::<u64>(cap);
        check_set::<[u64; 8]>(cap);

        let mut deque: VecDeque<usize> = VecDeque::with_capacity(256);
        deque.shrink_to(cap);
        let cap_after_first = deque.capacity();
        let ptr_after_first = deque.as_slices().0.as_ptr();
        deque.shrink_to(cap);
        assert_eq!(deque.capacity(), cap_after_first);
        assert_eq!(deque.as_slices().0.as_ptr(), ptr_after_first);
    }
}

#[test]
fn touch_text_layouts_reuses_scratch_buffers_across_repeat_rest() {
    let mut ts = TextSystem::default();
    ts.set_glyph_inks(Color::WHITE, &[]);
    let style = TextStyle::new(14.0, 400.0);
    let all = f32::NEG_INFINITY..f32::INFINITY;
    let l1 = ts.layout_rich("Visible heading", &[], style, 1.0, Some(300.0));
    let l2 = ts.layout_rich("Visible subtitle", &[], style, 1.0, Some(300.0));
    let _ = cached(&mut ts, &l1, [0.0, 0.0], 1.0, false, all.clone());
    let _ = cached(&mut ts, &l2, [0.0, 24.0], 1.0, false, all);
    let visible = [TextLayout::Single(Rc::clone(&l1)), TextLayout::Single(Rc::clone(&l2))];

    ts.begin_frame();
    let bytes_before_touch = ts.glyph_cache.retained_bytes();
    ts.glyph_cache.touch_text_layouts(visible.iter());
    assert!(
        ts.glyph_cache.retained_bytes() > bytes_before_touch,
        "retained_bytes must account for touch_single scratch capacity"
    );
    if procwatch::gauges_enabled() {
        assert_eq!(ts.glyph_cache.gauge_bytes(), ts.glyph_cache.retained_bytes());
    }
    ts.glyph_cache.trim(true);
    let cap_after_first = ts.glyph_cache.touch_single.capacity();
    assert!(cap_after_first > 0);
    assert!(cap_after_first <= crate::hash_usable_cap(64));

    ts.glyph_cache.touch_text_layouts(visible.iter());
    ts.glyph_cache.trim(true);
    assert_eq!(
        ts.glyph_cache.touch_single.capacity(),
        cap_after_first,
        "repeat touch + trim(true) must keep scratch capacity stable with zero reallocations"
    );
    assert_eq!(ts.glyph_cache.len(), 2);
    if procwatch::gauges_enabled() {
        assert_eq!(ts.glyph_cache.gauge_bytes(), ts.glyph_cache.retained_bytes());
    }
}
