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
    l: &Layout<Ink>,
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
    l: &Rc<Layout<Ink>>,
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

    // Soft active trim drops the 160 unheld layouts and orphaned glyph entries; 1.25x hysteresis
    // shrinks the map from 512 buckets (`448`) down to 256 buckets (`224`, which 2x left unshrunk).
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
