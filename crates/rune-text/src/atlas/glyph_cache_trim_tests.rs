use super::*;

const PROSE: &str = "Amber lantern orchard quiet harbor, copper meadow signal drift. Pebble willow \
    ember tide under a juniper kestrel; nimbus opal prism. Ffi fjord Wave AVAT 0123456789.";

fn bits(quads: &[GlyphQuad]) -> Vec<[u32; 9]> {
    quads
        .iter()
        .map(|q| {
            let [x, y, w, h] = q.rect.map(f32::to_bits);
            [x, y, w, h, q.uv[0].to_bits(), q.uv[1].to_bits(), q.ink, q.byte, q.color]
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
/// `< MOUNTED_COLD_FRAMES` (600) frames, evicts them once unpainted for `>= 600` frames while
/// preserving visible painted entries, and keeps `rune.text.caches` gauge synced.
#[test]
fn active_soft_trim_evicts_cold_mounted_entries_at_600_frames_and_keeps_visible() {
    assert_eq!(MOUNTED_COLD_FRAMES, 600);
    assert_eq!(ACTIVE_SOFT_BYTES, 1536 << 10);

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

    // 599 unpainted frames (< 600): mounted offscreen entry stays warm during active trim.
    for _ in 0..599 {
        ts.begin_frame();
    }
    assert_eq!(cached(&mut ts, &visible, [0.0, 0.0], 1.0, false, all.clone()), want_vis);
    ts.trim_unused();
    assert_eq!(ts.glyph_cache.len(), 2, "mounted entry unpainted for 599 frames stays warm");

    // 600 unpainted frames (>= 600): mounted offscreen entry evicts while visible stays cached.
    ts.begin_frame();
    assert_eq!(cached(&mut ts, &visible, [0.0, 0.0], 1.0, false, all.clone()), want_vis);
    ts.trim_unused();
    assert_eq!(ts.glyph_cache.len(), 1, "mounted entry unpainted for >= 600 frames must evict");
    assert!(!ts.glyph_cache.entries.keys().any(|k| k.layout == cold_key));
    assert!(ts.glyph_cache.entries.keys().any(|k| k.layout == vis_key));
    assert_eq!(ts.glyph_cache.bytes(), ts.glyph_cache.entries.values().map(Entry::size).sum::<usize>());
    if procwatch::gauges_enabled() {
        assert_eq!(ts.glyph_cache.gauge_bytes(), ts.glyph_cache.retained_bytes());
    }

    // Visible entry still replays with zero re-flattening; scrolling cold_mounted back re-flattens cleanly.
    let flat_before = ts.glyph_cache.flattened;
    assert_eq!(cached(&mut ts, &visible, [0.0, 0.0], 1.0, false, all.clone()), want_vis);
    assert_eq!(ts.glyph_cache.flattened, flat_before);
    let want_cold = direct(&mut ts, &cold_mounted, [0.0, 0.0], 1.0, false, all.clone());
    assert_eq!(cached(&mut ts, &cold_mounted, [0.0, 0.0], 1.0, false, all), want_cold);
    drop((cold_mounted, visible));
}

/// Active soft trim enforces `ACTIVE_SOFT_BYTES` (1.5 MiB) even after `shrink_to_fit()` by
/// evicting oldest-first LRU entries strictly older than `SOFT_TRIM_STALE_FRAMES` (120):
/// age-200 entries evict ahead of age-125 entries, while exact-boundary age-120 and fresh
/// age-0 entries survive untouched.
#[test]
fn active_soft_trim_lru_evicts_oldest_cohort_past_active_soft_bytes_and_preserves_120_boundary() {
    let mut ts = TextSystem::default();
    ts.set_glyph_inks(Color::WHITE, &[]);
    let all = f32::NEG_INFINITY..f32::INFINITY;
    let style = TextStyle::new(13.0, 400.0);

    // Frame 1: seed older cohort (> 1 MiB post-shrink) and shrink slack while age == 0.
    ts.begin_frame();
    let mut held = Vec::new();
    let mut older_keys = Vec::new();
    for i in 0..80 {
        let l = ts.layout_rich(&format!("older {i} {}", PROSE.repeat(10)), &[], style, 2.0, Some(300.0));
        older_keys.push(Rc::as_ptr(&l).addr());
        let _ = cached(&mut ts, &l, [0.0, 0.0], 1.0, false, all.clone());
        held.push(l);
        if ts.glyph_cache.entries.values().map(|e| e.glyphs.len() * size_of::<Glyph>()).sum::<usize>() > (1024 << 10) {
            break;
        }
    }
    ts.trim_unused();
    let older_shrunk_bytes = ts.glyph_cache.bytes();
    assert!(older_shrunk_bytes > (1024 << 10), "older cohort post-shrink bytes: {older_shrunk_bytes}");
    assert_eq!(ts.glyph_cache.len(), older_keys.len(), "age-0 trim keeps all older entries");

    // Advance 75 frames (frame 76): seed newer cohort (~850 KiB post-shrink, well below 1.5 MiB
    // on its own while pushing combined post-shrink bytes > 1.85 MiB > ACTIVE_SOFT_BYTES).
    for _ in 0..75 {
        ts.begin_frame();
    }
    let mut newer_keys = Vec::new();
    for i in 0..80 {
        let l = ts.layout_rich(&format!("newer {i} {}", PROSE.repeat(10)), &[], style, 2.0, Some(300.0));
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
        if newer_glyph_bytes > (768 << 10) {
            break;
        }
    }
    // Trim while older cohort is age 75 (<= 120) and newer is age 0: shrinks Vec slack, evicts 0.
    ts.trim_unused();
    let combined_shrunk_bytes = ts.glyph_cache.bytes();
    let newer_shrunk_bytes = combined_shrunk_bytes - older_shrunk_bytes;
    assert_eq!(ts.glyph_cache.len(), older_keys.len() + newer_keys.len());
    assert!(
        combined_shrunk_bytes > ACTIVE_SOFT_BYTES + (256 << 10),
        "combined post-shrink bytes must exceed ACTIVE_SOFT_BYTES: {combined_shrunk_bytes}",
    );
    assert!(
        newer_shrunk_bytes < ACTIVE_SOFT_BYTES - (256 << 10),
        "newer cohort alone must fit well inside ACTIVE_SOFT_BYTES: {newer_shrunk_bytes}",
    );

    // Advance 5 frames (frame 81): paint exact-boundary entry (will be age == 120 at trim).
    for _ in 0..5 {
        ts.begin_frame();
    }
    let boundary = ts.layout_rich("Boundary 120-frame entry", &[], style, 2.0, None);
    let boundary_key = Rc::as_ptr(&boundary).addr();
    let _ = cached(&mut ts, &boundary, [0.0, 0.0], 1.0, false, all.clone());

    // Advance 120 frames (frame 201): ages are older=200, newer=125, boundary=120, hot=0.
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

    assert!(ts.glyph_cache.len() < len_before, "LRU eviction must actually drop entries");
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
    assert!(older_surviving < older_keys.len(), "age-200 cohort must evict entries first");
    assert_eq!(
        newer_surviving,
        newer_keys.len(),
        "age-125 cohort must stay intact while age-200 eviction brings bytes <= ACTIVE_SOFT_BYTES",
    );
    assert!(
        ts.glyph_cache.entries.keys().any(|k| k.layout == boundary_key),
        "age-120 entry (<= SOFT_TRIM_STALE_FRAMES) must not be evicted by active LRU cap",
    );
    assert!(ts.glyph_cache.entries.keys().any(|k| k.layout == hot_key), "fresh age-0 entry must survive");
    assert_eq!(ts.glyph_cache.bytes(), ts.glyph_cache.entries.values().map(Entry::size).sum::<usize>());
    if procwatch::gauges_enabled() {
        assert_eq!(ts.glyph_cache.gauge_bytes(), ts.glyph_cache.retained_bytes());
    }
    drop((held, boundary, hot));
}
