use super::*;

const PROSE: &str = "Amber lantern orchard quiet harbor, copper meadow signal drift. Pebble willow \
    ember tide under a juniper kestrel; nimbus opal prism. Ffi fjord Wave AVAT 0123456789.";

fn bits(quads: &[GlyphQuad]) -> Vec<[u32; 9]> {
    quads.iter().map(|q| {
        let [x, y, w, h] = q.rect.map(f32::to_bits);
        [x, y, w, h, q.uv[0].to_bits(), q.uv[1].to_bits(), q.ink, q.byte, q.color]
    }).collect()
}

fn direct(ts: &mut TextSystem, l: &Layout<Ink>, origin: [f32; 2], k: f32, bytes: bool, band: std::ops::Range<f32>) -> Vec<[u32; 9]> {
    let mut out = Vec::new();
    ts.glyphs_in_band(l, origin, k, bytes, band, &mut out);
    bits(&out)
}

fn cached(ts: &mut TextSystem, l: &Rc<Layout<Ink>>, origin: [f32; 2], k: f32, bytes: bool, band: std::ops::Range<f32>) -> Vec<[u32; 9]> {
    let mut out = Vec::new();
    ts.glyphs_in_band_cached(l, origin, k, bytes, band, &mut out);
    bits(&out)
}

fn paragraph(ts: &mut TextSystem) -> Rc<Layout<Ink>> {
    let spans = [Span::new(6, 13).bold().color(Color { r: 0.9, g: 0.2, b: 0.2, a: 1.0 }), Span::new(30, 40).italic(), Span::new(60, 70).size(17.0)];
    ts.layout_rich(&PROSE.repeat(6), &spans, TextStyle::new(13.0, 400.0), 2.0, Some(260.0))
}

/// Replayed quads match a fresh walk bit for bit at whole, fractional and scaled origins, in
/// every band, with and without source bytes, and a replay walks no Parley lines.
#[test]
fn replayed_glyphs_match_a_fresh_walk() {
    let mut ts = TextSystem::default();
    let l = paragraph(&mut ts);
    assert!(l.len() > 8, "wraps onto many lines");
    ts.set_glyph_inks(Color::WHITE, &[]);
    let all = f32::NEG_INFINITY..f32::INFINITY;
    for bytes in [false, true] {
        for frame in 0..3 {
            ts.begin_frame();
            for origin in [[0.0, 0.0], [12.0, 30.0], [12.0, -41.0], [12.25, 30.5], [3.37, 7.81], [-5.6, 900.4]] {
                for band in [all.clone(), 40.0..120.0, 200.0..201.0, 1e6..2e6] {
                    let want = direct(&mut ts, &l, origin, 1.0, bytes, band.clone());
                    let flat = ts.glyph_cache.flattened;
                    assert_eq!(cached(&mut ts, &l, origin, 1.0, bytes, band.clone()), want, "{origin:?} {band:?} bytes {bytes} frame {frame}");
                    if frame > 1 {
                        assert_eq!(ts.glyph_cache.flattened, flat, "a replay walks no Parley lines");
                    }
                }
            }
        }
    }
    // A raster factor at rest caches too.
    for _ in 0..3 {
        ts.begin_frame();
        let want = direct(&mut ts, &l, [0.0, 0.0], 1.5, false, all.clone());
        assert_eq!(cached(&mut ts, &l, [0.0, 0.0], 1.5, false, all.clone()), want);
    }
}

/// After the atlas recycles a page, replay looks masks up again instead of drawing where
/// they used to be.
#[test]
fn replay_follows_atlas_eviction() {
    let mut ts = TextSystem::default();
    let l = paragraph(&mut ts);
    ts.set_glyph_inks(Color::WHITE, &[]);
    let all = f32::NEG_INFINITY..f32::INFINITY;
    let before = cached(&mut ts, &l, [0.0, 0.0], 1.0, false, all.clone());
    ts.begin_frame();
    ts.atlas.evict_page(0);
    // Other glyphs take the freed space first, so the paragraph's masks move.
    let other = ts.layout_rich("QXZJ qxzj 98765 @#%&", &[], TextStyle::new(23.0, 700.0), 2.0, None);
    let mut scratch = Vec::new();
    ts.glyphs_in_band(&other, [0.0, 0.0], 1.0, false, all.clone(), &mut scratch);
    let want = direct(&mut ts, &l, [0.0, 0.0], 1.0, false, all.clone());
    assert_ne!(want, before, "the masks moved");
    assert_eq!(cached(&mut ts, &l, [0.0, 0.0], 1.0, false, all), want);
}

/// One layout painted in two colours keeps an entry per ink, each matching a fresh walk.
#[test]
fn inks_key_their_own_entries() {
    let mut ts = TextSystem::default();
    let l = paragraph(&mut ts);
    let all = f32::NEG_INFINITY..f32::INFINITY;
    for _ in 0..2 {
        ts.begin_frame();
        for ink in [Color::WHITE, Color::BLACK] {
            ts.set_glyph_inks(ink, &[]);
            let want = direct(&mut ts, &l, [4.0, 4.0], 1.0, false, all.clone());
            assert_eq!(cached(&mut ts, &l, [4.0, 4.0], 1.0, false, all.clone()), want);
        }
    }
    assert!(ts.glyph_cache.len() <= 2);
}

/// Entries go with their layouts, and many paragraphs stay inside the byte budget.
#[test]
fn entries_are_bounded() {
    let mut ts = TextSystem::default();
    ts.set_glyph_inks(Color::WHITE, &[]);
    let all = f32::NEG_INFINITY..f32::INFINITY;
    // Held only here, not by the layout cache.
    let l = Rc::new((*paragraph(&mut ts)).clone());
    cached(&mut ts, &l, [0.0, 0.0], 1.0, false, all.clone());
    assert_eq!(ts.glyph_cache.len(), 1);
    drop(l);
    ts.begin_frame();
    assert_eq!(ts.glyph_cache.len(), 0, "a dropped layout's entry goes");
    assert_eq!(ts.glyph_cache.bytes(), 0);
    let mut keep = Vec::new();
    for i in 0..400 {
        let l = ts.layout_rich(&format!("{i} {}", PROSE.repeat(8)), &[], TextStyle::new(13.0, 400.0), 2.0, Some(300.0));
        cached(&mut ts, &l, [0.0, 0.0], 1.0, false, all.clone());
        keep.push(l);
        if i % 20 == 0 { ts.begin_frame(); }
    }
    ts.begin_frame();
    assert!(ts.glyph_cache.bytes() <= MAX_BYTES, "{} bytes", ts.glyph_cache.bytes());
    assert_eq!(ts.glyph_cache.bytes(), ts.glyph_cache.entries.values().map(Entry::size).sum::<usize>());
}

/// A layout that replaces one that went this frame, as a streamed text's next version does,
/// flattens into the room the old entry had, so its lines coming into view over the next
/// frames don't allocate. Room nobody takes for a frame goes.
#[test]
fn a_new_entry_grows_into_the_room_of_one_that_went() {
    let mut ts = TextSystem::default();
    ts.set_glyph_inks(Color::WHITE, &[]);
    let all = f32::NEG_INFINITY..f32::INFINITY;
    let old = Rc::new((*paragraph(&mut ts)).clone());
    cached(&mut ts, &old, [0.0, 0.0], 1.0, false, all.clone());
    let room = ts.glyph_cache.entries.values().map(|e| e.glyphs.capacity()).sum::<usize>();
    assert!(room > 0);
    drop(old);
    ts.begin_frame();
    let new = Rc::new((*paragraph(&mut ts)).clone());
    cached(&mut ts, &new, [0.0, 0.0], 1.0, false, 0.0..20.0);
    let e = ts.glyph_cache.entries.values().next().unwrap();
    assert!(e.glyphs.capacity() >= room && e.glyphs.len() < room, "{} of {room}", e.glyphs.capacity());
    assert_eq!(cached(&mut ts, &new, [0.0, 0.0], 1.0, false, all.clone()), direct(&mut ts, &new, [0.0, 0.0], 1.0, false, all.clone()));
    assert_eq!(ts.glyph_cache.bytes(), ts.glyph_cache.entries.values().map(Entry::size).sum::<usize>());
    drop(new);
    ts.begin_frame();
    assert!(ts.glyph_cache.spare.is_some());
    ts.begin_frame();
    assert!(ts.glyph_cache.spare.is_none(), "room nobody took goes");
}

#[test]
fn glyph_cache_face_index_does_not_collide_or_wrap_at_65536_runs() {
    let mut ts = TextSystem::default();
    ts.set_glyph_inks(Color::WHITE, &[]);
    // 65,537 single-character lines give 65,537 glyph runs in one layout:
    // run index 65,535 collides with a u16::MAX sentinel, and 65,536 wraps to 0.
    let text = "a\n".repeat(65_537);
    let layout = ts.layout_rich(&text, &[], TextStyle::new(14.0, 400.0), 1.0, None);
    assert!(layout.len() >= 65_537, "got {} lines", layout.len());
    let all = f32::NEG_INFINITY..f32::INFINITY;
    let mut direct_out = Vec::new();
    ts.glyphs_in_band(&layout, [0.0, 0.0], 1.0, false, all.clone(), &mut direct_out);
    let mut cached_out = Vec::new();
    ts.glyphs_in_band_cached(&layout, [0.0, 0.0], 1.0, false, all, &mut cached_out);
    assert_eq!(cached_out.len(), direct_out.len());
    // Check runs 65,535 and 65,536 match direct emission (baseline and rect).
    assert_eq!(cached_out[65_535].rect, direct_out[65_535].rect, "run 65,535 must not collide with sentinel");
    assert_eq!(cached_out[65_536].rect, direct_out[65_536].rect, "run 65,536 must not wrap to face 0");
}

/// Builds the exact `color_key` `push_glyph` probes for glyph `glyph_idx` on line 0 of `layout`
/// at raster factor `k`, so colour-glyph cache tests stay deterministic even on hosts without a
/// system emoji font.
fn seed_color_glyph(
    ts: &mut TextSystem,
    layout: &Layout<Ink>,
    glyph_idx: usize,
    k: f32,
    w: u32,
    h: u32,
    rgba_fill: [u8; 4],
) -> (GlyphKey, u32) {
    let line = layout.get(0).expect("line 0");
    let mut coords = Vec::new();
    let mut seen = 0usize;
    for item in line.items() {
        let PositionedLayoutItem::GlyphRun(gr) = item else { continue };
        let face = Face::of(&gr, &mut coords);
        for g in gr.glyphs() {
            if seen == glyph_idx {
                let key = GlyphKey {
                    font: face.font.data.id(),
                    index: face.font.index,
                    glyph: g.id,
                    size: (face.size * k).to_bits(),
                    coords: face.coords_key,
                    subpx: 0,
                    subpy: 0,
                    dilation: 0,
                    apple: 0,
                    skew: 0,
                    bold: false,
                };
                let px = rune_image::pixels::Pixels::new();
                px.set(w, h, rgba_fill.repeat((w * h) as usize));
                ts.color_pixels.push(px);
                ts.color_used.push(true);
                ts.color_bytes = ts.color_bytes.saturating_add((w * h * 4) as usize);
                let index = ts.color_pixels.len() as u32;
                ts.color_glyphs.insert(key, ColorGlyph { index, used: true, left: 1, top: h as i32 - 2, w, h });
                return (key, index);
            }
            seen += 1;
        }
    }
    panic!("glyph index {glyph_idx} out of range");
}

/// Colour glyphs stay in `COLOR` state across repainted frames, fractional subpixel phases, and
/// glide offsets without resetting to `UNKNOWN` or re-hashing `color_glyphs`.
#[test]
fn color_glyph_stays_cached_across_repaints_and_subpixel_phases() {
    assert_eq!(size_of::<Glyph>(), 32, "packed 12 B mask + u16 id + packed meta keeps Glyph at 32 B");
    let mut ts = TextSystem::default();
    let layout = ts.layout_rich("AxB", &[], TextStyle::new(16.0, 400.0), 1.0, None);
    let (_, color_idx) = seed_color_glyph(&mut ts, &layout, 1, 1.0, 16, 16, [10, 200, 90, 255]);
    ts.set_glyph_inks(Color::WHITE, &[]);
    let all = f32::NEG_INFINITY..f32::INFINITY;

    // Frame 1: populates GlyphCache; middle glyph must be stored as COLOR (not UNKNOWN).
    let first = cached(&mut ts, &layout, [0.0, 0.0], 1.0, true, all.clone());
    assert_eq!(first.iter().filter(|q| q[8] == color_idx).count(), 1);
    let entry = ts.glyph_cache.entries.values().next().expect("cached entry");
    assert_eq!(entry.glyphs[1].state(), COLOR, "colour glyph must not reset to UNKNOWN");
    assert_ne!(entry.glyphs[0].state(), COLOR);
    assert_ne!(entry.glyphs[2].state(), COLOR);

    // Frames 2..5: integer origin, fractional origins (changing subpixel phase), and glide all
    // replay directly from COLOR with zero color_glyphs lookups and match direct emission bit-for-bit.
    let cases = [
        ([0.0, 0.0], [0.0, 0.0], false),
        ([12.0, 24.0], [0.0, 0.0], true),
        ([12.37, 24.81], [0.0, 0.0], true),
        ([3.37, 7.62], [0.25, -0.5], false),
    ];
    for (origin, glide, bytes) in cases {
        ts.begin_frame();
        ts.set_glide(glide);
        let lookups_before = ts.color_lookups;
        let replays_before = ts.color_replays;
        let flat_before = ts.glyph_cache.flattened;
        let got = cached(&mut ts, &layout, origin, 1.0, bytes, all.clone());
        assert_eq!(ts.color_replays, replays_before + 1, "colour glyph must replay from cache at {origin:?} glide {glide:?}");
        assert_eq!(ts.glyph_cache.flattened, flat_before, "replay must not re-flatten Parley lines");
        assert!(ts.color_used[color_idx as usize - 1], "COLOR replay must mark slot used in O(1)");
        // Verify monochrome phase misses do not re-hash the cached colour glyph.
        let lookups_after_cached = ts.color_lookups;
        let want = direct(&mut ts, &layout, origin, 1.0, bytes, all.clone());
        assert_eq!(got, want, "COLOR replay must match direct walk bit-for-bit at {origin:?} glide {glide:?}");
        // At integer resting origin [12.0, 24.0], even monochrome glyphs hit cache: zero color_lookups at all.
        if origin == [0.0, 0.0] || origin == [12.0, 24.0] {
            assert_eq!(lookups_after_cached, lookups_before, "zero color_glyphs hashes on steady replay");
        }
    }
    ts.set_glide([0.0; 2]);
}

/// Alpha-atlas page eviction resets monochrome masks to UNKNOWN while preserving cached COLOR slots.
#[test]
fn color_glyph_replay_survives_alpha_atlas_eviction() {
    let mut ts = TextSystem::default();
    let layout = ts.layout_rich("AxB", &[], TextStyle::new(16.0, 400.0), 1.0, None);
    let (_, color_idx) = seed_color_glyph(&mut ts, &layout, 1, 1.0, 14, 14, [255, 80, 40, 255]);
    ts.set_glyph_inks(Color::WHITE, &[]);
    let all = f32::NEG_INFINITY..f32::INFINITY;

    let _ = cached(&mut ts, &layout, [0.0, 0.0], 1.0, false, all.clone());
    ts.begin_frame();
    ts.atlas.clock += 1;

    let replays_before = ts.color_replays;
    let out = cached(&mut ts, &layout, [0.0, 0.0], 1.0, false, all.clone());
    assert_eq!(ts.color_replays, replays_before + 1, "colour glyph stays cached across alpha-atlas eviction");
    assert_eq!(out.iter().filter(|q| q[8] == color_idx).count(), 1);
    let entry = ts.glyph_cache.entries.values().next().unwrap();
    assert_eq!(entry.glyphs[1].state(), COLOR);
}

/// Replaying a colour glyph from GlyphCache marks it used so budget compaction retains it, bumps
/// `color_epoch` (and `emit_key`), and re-resolves the entry to the new compacted slot index.
#[test]
fn color_glyph_replay_protects_active_and_re_resolves_after_compaction() {
    let mut ts = TextSystem::default();
    let layout = ts.layout_rich("AxB", &[], TextStyle::new(16.0, 400.0), 1.0, None);

    // Slot 1: unused dummy glyph pushing total bytes past COLOR_GLYPH_BUDGET.
    let stale_px = rune_image::pixels::Pixels::new();
    stale_px.set(1, 1, vec![1, 2, 3, 255]);
    ts.color_pixels.push(stale_px);
    ts.color_used.push(false);
    let stale_key = GlyphKey {
        font: u64::MAX, index: 0, glyph: 9999, size: 16.0f32.to_bits(), coords: 0,
        subpx: 0, subpy: 0, dilation: 0, apple: 0, skew: 0, bold: false,
    };
    ts.color_glyphs.insert(stale_key, ColorGlyph { index: 1, used: false, left: 0, top: 0, w: 2048, h: 2048 });

    // Slot 2: active colour glyph in `layout`.
    let active_rgba = [22, 177, 240, 255];
    let (_, old_idx) = seed_color_glyph(&mut ts, &layout, 1, 1.0, 12, 12, active_rgba);
    assert_eq!(old_idx, 2);
    ts.color_bytes = COLOR_GLYPH_BUDGET + 1;
    ts.set_glyph_inks(Color::WHITE, &[]);
    let all = f32::NEG_INFINITY..f32::INFINITY;

    // Frame 1: seed GlyphCache with old_idx = 2, then clear frame flags without evicting.
    let _ = cached(&mut ts, &layout, [0.0, 0.0], 1.0, false, all.clone());
    ts.color_bytes = 0;
    ts.begin_frame();
    // Both `c.used` and `color_used` are now false.

    // Frame 2: replay via COLOR fast path ONLY (must touch `color_used[1]`, NOT `color_glyphs`).
    let replays_before = ts.color_replays;
    let lookups_before = ts.color_lookups;
    let frame2 = cached(&mut ts, &layout, [0.0, 0.0], 1.0, false, all.clone());
    assert_eq!(ts.color_replays, replays_before + 1);
    assert_eq!(ts.color_lookups, lookups_before);
    assert_eq!(frame2[1][8], 2);

    // Frame 3 boundary: exceed budget -> stale slot 1 evicted, active slot 2 compacted to index 1.
    ts.color_bytes = COLOR_GLYPH_BUDGET + 1;
    let epoch_before = ts.color_epoch;
    let emit_before = ts.emit_key();
    ts.begin_frame();
    assert_eq!(ts.color_epoch, epoch_before.wrapping_add(1), "compaction must advance color_epoch");
    assert_ne!(ts.emit_key(), emit_before, "compaction must advance emit_key");
    assert_eq!(ts.color_pixels.len(), 1, "active replayed colour glyph must be retained while stale slot evicts");
    assert!(!ts.color_glyphs.contains_key(&stale_key));

    // Frame 3 paint: GlyphCache sees new color_epoch, resets COLOR -> UNKNOWN, re-resolves to index 1.
    let frame3 = cached(&mut ts, &layout, [0.0, 0.0], 1.0, false, all.clone());
    assert_eq!(frame3[1][8], 1, "must never return stale pre-compaction index 2");
    assert_eq!(&ts.color_glyph(frame3[1][8]).rgba()[..4], &active_rgba);
    assert_eq!(frame3, direct(&mut ts, &layout, [0.0, 0.0], 1.0, false, all.clone()));

    // Frame 4 paint: back on the COLOR fast path at index 1 with zero lookups.
    ts.begin_frame();
    let replays_f4 = ts.color_replays;
    let lookups_f4 = ts.color_lookups;
    let frame4 = cached(&mut ts, &layout, [0.0, 0.0], 1.0, false, all);
    assert_eq!(frame4[1][8], 1);
    assert_eq!(ts.color_replays, replays_f4 + 1);
    assert_eq!(ts.color_lookups, lookups_f4);
}

/// Scale (`k`) changes and `release_masks()` invalidate cached colour glyph slots safely.
#[test]
fn color_glyph_scale_change_and_release_masks_invalidate_cleanly() {
    let mut ts = TextSystem::default();
    let layout = ts.layout_rich("AxB", &[], TextStyle::new(16.0, 400.0), 1.0, None);
    let (_, idx_1x) = seed_color_glyph(&mut ts, &layout, 1, 1.0, 16, 16, [10, 20, 30, 255]);
    let (_, idx_2x) = seed_color_glyph(&mut ts, &layout, 1, 2.0, 32, 32, [40, 50, 60, 255]);
    ts.set_glyph_inks(Color::WHITE, &[]);
    let all = f32::NEG_INFINITY..f32::INFINITY;

    let q1 = cached(&mut ts, &layout, [0.0, 0.0], 1.0, false, all.clone());
    assert_eq!(q1[1][8], idx_1x);
    assert_eq!(f32::from_bits(q1[1][2]), 16.0);

    // Next frame immediately at k = 2.0 (in motion): draws directly with the 2x colour glyph.
    ts.begin_frame();
    let q2_moving = cached(&mut ts, &layout, [0.0, 0.0], 2.0, false, all.clone());
    assert_eq!(q2_moving[1][8], idx_2x);
    assert_eq!(f32::from_bits(q2_moving[1][2]), 32.0);

    // Skip a frame so entry rests, then paint at k = 2.0: entry clears, re-flattens, caches idx_2x.
    ts.begin_frame();
    ts.begin_frame();
    let q2_rest = cached(&mut ts, &layout, [0.0, 0.0], 2.0, false, all.clone());
    assert_eq!(q2_rest[1][8], idx_2x);
    assert_eq!(f32::from_bits(q2_rest[1][2]), 32.0);

    // Subsequent 2x frame hits COLOR cache directly.
    ts.begin_frame();
    let replays_before = ts.color_replays;
    let q2_hit = cached(&mut ts, &layout, [0.0, 0.0], 2.0, false, all.clone());
    assert_eq!(q2_hit[1][8], idx_2x);
    assert_eq!(ts.color_replays, replays_before + 1);

    // release_masks drops entries and advances color_epoch; subsequent paint re-populates cleanly.
    let epoch_before = ts.color_epoch;
    ts.release_masks();
    assert_eq!(ts.color_epoch, epoch_before.wrapping_add(1));
    assert!(ts.color_pixels.is_empty());
    assert!(ts.color_used.is_empty());
    let (_, idx_new) = seed_color_glyph(&mut ts, &layout, 1, 1.0, 18, 18, [99, 88, 77, 255]);
    assert_eq!(idx_new, 1);
    let q_after = cached(&mut ts, &layout, [0.0, 0.0], 1.0, false, all);
    assert_eq!(q_after[1][8], idx_new);
    assert_eq!(f32::from_bits(q_after[1][2]), 18.0);
}

/// Real system colour emoji (when available on the host OS) replay from COLOR cache without
/// resetting to UNKNOWN or re-hashing `color_glyphs`.
#[test]
fn system_emoji_replays_from_color_cache_when_available() {
    let mut ts = TextSystem::default();
    let layout = ts.layout_rich("Hi 😀🚀!", &[], TextStyle::new(18.0, 400.0), 1.0, None);
    ts.set_glyph_inks(Color::WHITE, &[]);
    let all = f32::NEG_INFINITY..f32::INFINITY;

    let first = cached(&mut ts, &layout, [0.0, 0.0], 1.0, false, all.clone());
    let emoji_count = first.iter().filter(|q| q[8] != 0).count();
    if emoji_count == 0 {
        return;
    }
    let entry = ts.glyph_cache.entries.values().next().unwrap();
    assert_eq!(entry.glyphs.iter().filter(|g| g.state() == COLOR).count(), emoji_count);

    ts.begin_frame();
    let lookups_before = ts.color_lookups;
    let replays_before = ts.color_replays;
    let second = cached(&mut ts, &layout, [0.0, 0.0], 1.0, false, all.clone());
    assert_eq!(ts.color_replays, replays_before + emoji_count as u64);
    assert_eq!(ts.color_lookups, lookups_before);
    assert_eq!(second, direct(&mut ts, &layout, [0.0, 0.0], 1.0, false, all));
}

#[test]
fn packed_atlas_glyph_and_glyph_cache_roundtrip() {
    assert_eq!(size_of::<AtlasGlyph>(), 14);
    assert_eq!(size_of::<Option<AtlasGlyph>>(), 14);
    assert_eq!(size_of::<PackedMask>(), 12);
    assert_eq!(size_of::<Glyph>(), 32);
    assert_eq!(MAX_FACE_IDX, 16_383);

    // AtlasGlyph::new preserves atlas coordinates and clamps extreme bearings cleanly.
    let g = AtlasGlyph::new(7, 2040, 2044, 1024, 512, -120, 340, true);
    assert_eq!((g.page, g.x, g.y, g.w, g.h, g.left, g.top, g.lcd), (7, 2040, 2044, 1024, 512, -120, 340, true));
    assert_eq!(g.texels(), 1024 * 512, "texels() widens before multiply to avoid u16 overflow");

    let clamped = AtlasGlyph::new(0, 1, 1, 2, 2, i32::MIN, i32::MAX, false);
    assert_eq!((clamped.left, clamped.top), (i16::MIN, i16::MAX));

    // PackedMask roundtrips distinct non-equal boundary coordinates, pages, lcd, bearings, bucket, and sub.
    for (lcd, left, top) in [(false, -1234, 5678), (true, i32::from(i16::MIN), i32::from(i16::MAX))] {
        let edge = AtlasGlyph::new(15, 2046, 2047, 2045, 2048, left, top, lcd);
        let packed = PackedMask::pack_atlas(edge, [59, 3], MAX_BUCKET).expect("boundary atlas glyph packs");
        let got = packed.unpack_atlas();
        assert_eq!(
            (got.page, got.x, got.y, got.w, got.h, got.left, got.top, got.lcd),
            (15, 2046, 2047, 2045, 2048, left as i16, top as i16, lcd)
        );
        assert_eq!(unpack_sub((packed.b >> 24) as u8), [59, 3]);
        assert_eq!((packed.a >> BUCKET_SHIFT) as u8, MAX_BUCKET);
    }
    // Out-of-range x/y/page/bucket/subpixel phases decline packing cleanly instead of truncating.
    assert!(PackedMask::pack_atlas(AtlasGlyph::new(0, 2048, 1, 2, 2, 0, 0, false), [0, 0], 0).is_none());
    assert!(PackedMask::pack_atlas(AtlasGlyph::new(0, 1, 2048, 2, 2, 0, 0, false), [0, 0], 0).is_none());
    assert!(PackedMask::pack_atlas(AtlasGlyph::new(16, 1, 1, 2, 2, 0, 0, false), [0, 0], 0).is_none());
    assert!(PackedMask::pack_atlas(g, [0, 0], 16).is_none());
    assert!(PackedMask::pack_atlas(g, [64, 0], 0).is_none());
    assert!(PackedMask::pack_atlas(g, [0, 4], 0).is_none());
    assert!(PackedMask::pack_empty([0, 0], 16).is_none());
    assert!(PackedMask::pack_empty([64, 0], 0).is_none());
    assert!(PackedMask::pack_empty([0, 4], 0).is_none());

    // Full 32-bit ColorGlyph::index roundtrips cleanly in color_as_mask / mask_as_color.
    for idx in [0x0003_0005u32, u32::MAX] {
        let color = ColorGlyph { index: idx, used: true, left: -18, top: 42, w: u32::from(u16::MAX), h: 64 };
        let packed = color_as_mask(color).expect("in-range color glyph packs");
        let unpacked = mask_as_color(packed);
        assert_eq!(
            (unpacked.index, unpacked.left, unpacked.top, unpacked.w, unpacked.h),
            (idx, -18, 42, u32::from(u16::MAX), 64)
        );
    }
    assert!(color_as_mask(ColorGlyph { index: 1, used: true, left: 0, top: 0, w: u32::from(u16::MAX) + 1, h: 16 }).is_none());

    // Glyph packs 14-bit face (0..=16_383), bucket, sub, state, and exact f32 positions;
    // Entry::large_ids stores glyph IDs >= u16::MAX with zero heap bytes for normal IDs.
    let mut entry = Entry::default();
    entry.push_glyph(65_534, 12.75, -0.25, 3.5, 42, MAX_FACE_IDX);
    assert!(entry.large_ids.is_empty(), "IDs < 65_535 allocate zero large_ids bytes");
    entry.push_glyph(65_535, 1.0, 0.0, 0.0, 43, MAX_FACE_IDX);
    entry.push_glyph(65_536, 2.0, 0.0, 0.0, 44, 0);
    entry.push_glyph(u32::MAX, 3.0, 0.0, 0.0, 45, 1);
    assert_eq!((entry.glyph_id(0), entry.glyph_id(1), entry.glyph_id(2), entry.glyph_id(3)), (65_534, 65_535, 65_536, u32::MAX));

    let glyph = &mut entry.glyphs[0];
    assert_eq!((glyph.face(), glyph.bucket(), glyph.state()), (MAX_FACE_IDX, 0, UNKNOWN));
    assert_eq!((glyph.rel.to_bits(), glyph.x.to_bits(), glyph.y.to_bits(), glyph.byte), (12.75f32.to_bits(), (-0.25f32).to_bits(), 3.5f32.to_bits(), 42));
    glyph.set_state(PLACED, PackedMask::pack_atlas(g, [59, 3], MAX_BUCKET).unwrap());
    assert_eq!((glyph.face(), glyph.bucket(), glyph.state(), unpack_sub(glyph.sub_packed())), (MAX_FACE_IDX, MAX_BUCKET, PLACED, [59, 3]));
    assert_eq!(glyph.mask.unpack_atlas().page, 7);
    glyph.set_state(EMPTY, PackedMask::pack_empty([45, 2], 7).unwrap());
    assert_eq!((glyph.face(), glyph.bucket(), glyph.state(), unpack_sub(glyph.sub_packed())), (MAX_FACE_IDX, 7, EMPTY, [45, 2]));
    glyph.set_unknown();
    assert_eq!((glyph.face(), glyph.bucket(), glyph.state()), (MAX_FACE_IDX, 0, UNKNOWN));
    entry.clear(0);
    assert!(entry.large_ids.is_empty());
}

#[test]
fn glyph_cache_clears_and_reflattens_across_16384_face_boundary() {
    let mut ts = TextSystem::default();
    ts.set_glyph_inks(Color::WHITE, &[]);
    let layout = ts.layout_rich(&"a\n".repeat(16_386), &[], TextStyle::new(14.0, 400.0), 1.0, None);
    assert!(layout.len() >= 16_386);

    // Fill all 16,384 face slots (indices 0..=16_383); 16,384 * 32 B = 512 KiB < ENTRY_BYTES.
    let mut first_cached = Vec::new();
    ts.glyphs_in_lines_cached(&layout, 0..16_384, [0.0, 0.0], 1.0, false, &mut first_cached);
    let entry = ts.glyph_cache.entries.values().next().expect("entry cached");
    assert_eq!(entry.faces.len(), usize::from(MAX_FACE_IDX) + 1);

    // Scrolling to lines 16_384..16_386 saturates faces -> clears once and re-flattens the band
    // instead of permanently falling back to direct emission.
    let mut band_direct = Vec::new();
    ts.glyphs_in_lines(&layout, 16_384..16_386, [0.0, 0.0], 1.0, false, &mut band_direct);
    let mut band_cached = Vec::new();
    ts.glyphs_in_lines_cached(&layout, 16_384..16_386, [0.0, 0.0], 1.0, false, &mut band_cached);
    assert_eq!(bits(&band_cached), bits(&band_direct));
    let entry = ts.glyph_cache.entries.values().next().expect("entry stays cached after reset");
    assert_eq!(entry.faces.len(), 2, "entry reset and re-flattened only the visible band");

    // Replaying the scrolled band hits cache with zero additional flattening.
    let flat_before = ts.glyph_cache.flattened;
    let mut band_replay = Vec::new();
    ts.glyphs_in_lines_cached(&layout, 16_384..16_386, [0.0, 0.0], 1.0, false, &mut band_replay);
    assert_eq!(bits(&band_replay), bits(&band_direct));
    assert_eq!(ts.glyph_cache.flattened, flat_before, "scrolled band replays without re-flattening");
}

/// `TextSystem::rest()` keeps small emoji sets (`<= COLOR_GLYPH_IDLE_BUDGET`) intact without
/// bumping `color_epoch` (avoiding wake repaint churn), `trim_unused()` never renumbers colour
/// slots mid-frame, and `rest()` evicts unshown emoji bursts above `COLOR_GLYPH_IDLE_BUDGET`
/// while keeping the active working set and syncing `color_gauge`.
#[test]
fn rest_evicts_unshown_color_pixels_and_keeps_active_working_set() {
    let mut ts = TextSystem::default();
    let layout = ts.layout_rich("AxB", &[], TextStyle::new(16.0, 400.0), 1.0, None);

    // Slot 1: small unshown emoji (64x64 = 16 KiB, under 1 MiB COLOR_GLYPH_IDLE_BUDGET).
    let small_px = rune_image::pixels::Pixels::new();
    small_px.set(64, 64, vec![7u8; 64 * 64 * 4]);
    ts.color_pixels.push(small_px);
    ts.color_used.push(false);
    let small_key = GlyphKey {
        font: u64::MAX - 1, index: 0, glyph: 4242, size: 16.0f32.to_bits(), coords: 0,
        subpx: 0, subpy: 0, dilation: 0, apple: 0, skew: 0, bold: false,
    };
    ts.color_glyphs.insert(small_key, ColorGlyph { index: 1, used: false, left: 0, top: 0, w: 64, h: 64 });
    ts.color_bytes = 64 * 64 * 4;

    // Slot 2: active emoji painted in `layout` (16x16 = 1 KiB).
    let active_rgba = [12, 180, 99, 255];
    let (_, old_idx) = seed_color_glyph(&mut ts, &layout, 1, 1.0, 16, 16, active_rgba);
    assert_eq!(old_idx, 2);
    ts.sync_color_gauge();
    ts.set_glyph_inks(Color::WHITE, &[]);
    let all = f32::NEG_INFINITY..f32::INFINITY;

    // Frame 1 populates GlyphCache; Frame 2 replays ONLY the active glyph via COLOR fast path.
    let _ = cached(&mut ts, &layout, [0.0, 0.0], 1.0, false, all.clone());
    ts.begin_frame();
    let _ = cached(&mut ts, &layout, [0.0, 0.0], 1.0, false, all.clone());

    // Below 1 MiB idle floor: rest() must NOT evict or bump color_epoch (no wake repaint churn).
    let epoch_small = ts.color_epoch;
    ts.rest();
    assert_eq!(ts.color_pixels.len(), 2, "small emoji working set stays resident at rest");
    assert_eq!(ts.color_epoch, epoch_small, "rest() under 1 MiB floor must not bump color_epoch");

    // Add a large unshown emoji burst (1024x512 = 2 MiB, above 1 MiB idle floor, below 8 MiB budget).
    let burst_px = rune_image::pixels::Pixels::new();
    burst_px.set(1, 1, vec![9, 9, 9, 255]);
    ts.color_pixels.push(burst_px);
    ts.color_used.push(false);
    let burst_key = GlyphKey {
        font: u64::MAX - 2, index: 0, glyph: 4243, size: 16.0f32.to_bits(), coords: 0,
        subpx: 0, subpy: 0, dilation: 0, apple: 0, skew: 0, bold: false,
    };
    ts.color_glyphs.insert(burst_key, ColorGlyph { index: 3, used: false, left: 0, top: 0, w: 1024, h: 512 });
    ts.color_bytes = ts.color_bytes.saturating_add(1024 * 512 * 4);
    ts.sync_color_gauge();
    assert!(ts.color_bytes > crate::atlas::COLOR_GLYPH_IDLE_BUDGET);
    assert!(ts.color_bytes < COLOR_GLYPH_BUDGET);

    // Active trim_unused() must NOT evict or renumber live colour slots mid-frame.
    let epoch_before_trim = ts.color_epoch;
    ts.trim_unused();
    assert_eq!(ts.color_pixels.len(), 3, "trim_unused() must not renumber live colour slots");
    assert_eq!(ts.color_epoch, epoch_before_trim);

    // Idle rest() above 1 MiB evicts unshown emoji, retains active emoji, and syncs color_gauge.
    let gauge_before = ts.color_gauge.bytes();
    ts.rest();

    assert_eq!(ts.color_pixels.len(), 1, "unshown emoji burst must evict at rest");
    assert!(!ts.color_glyphs.contains_key(&small_key));
    assert!(!ts.color_glyphs.contains_key(&burst_key));
    assert_eq!(ts.color_bytes, 16 * 16 * 4);
    assert_eq!(ts.color_epoch, epoch_before_trim.wrapping_add(1), "compaction must bump color_epoch");
    if procwatch::gauges_enabled() {
        assert_eq!(ts.color_gauge.bytes(), 16 * 16 * 4);
        assert!(ts.color_gauge.bytes() < gauge_before);
    }

    // A second rest() before any new frame keeps the currently shown glyph and does not churn epoch.
    let epoch_after_first = ts.color_epoch;
    ts.rest();
    assert_eq!(ts.color_pixels.len(), 1);
    assert_eq!(ts.color_epoch, epoch_after_first);

    // Next paint cleanly re-resolves the compacted active slot (index 1).
    let after = cached(&mut ts, &layout, [0.0, 0.0], 1.0, false, all);
    assert_eq!(after[1][8], 1);
    assert_eq!(&ts.color_glyph(1).rgba()[..4], &active_rgba);
}

/// `TextSystem::rest()` evicts cold off-screen `GlyphCache` entries not painted on the latest
/// frame even when their `Rc<Layout>` is still held, shrinks over-allocated entry/table buffers,
/// syncs the `rune.text.caches` gauge, and keeps latest-frame visible entries warm for zero-reflat
/// identical wake replay. Active `trim_unused()` keeps cold live entries warm for scrolling.
#[test]
fn rest_evicts_cold_glyph_cache_entries_preserves_latest_frame_and_shrinks_buffers() {
    let mut ts = TextSystem::default();
    ts.set_glyph_inks(Color::WHITE, &[]);
    let all = f32::NEG_INFINITY..f32::INFINITY;

    // Frame 1: paint 30 off-screen paragraphs (kept strongly referenced) and one large temp layout
    // whose spare buffer will over-allocate the hot entry on frame 2.
    ts.begin_frame();
    let mut cold = Vec::new();
    for i in 0..30 {
        let l = ts.layout_rich(
            &format!("cold paragraph {i} {}", PROSE.repeat(3)),
            &[],
            TextStyle::new(13.0, 400.0),
            2.0,
            Some(280.0),
        );
        let _ = cached(&mut ts, &l, [0.0, 0.0], 1.0, false, all.clone());
        cold.push(l);
    }
    let big_temp = Rc::new(
        (*ts.layout_rich(&PROSE.repeat(12), &[], TextStyle::new(13.0, 400.0), 2.0, Some(280.0)))
            .clone(),
    );
    let _ = cached(&mut ts, &big_temp, [0.0, 0.0], 1.0, false, all.clone());
    drop(big_temp);

    // Frame 2: big_temp retires into spare; hot paragraph reuses spare (creating Vec slack) and
    // is the ONLY layout painted on the latest frame.
    ts.begin_frame();
    let hot = ts.layout_rich("Visible header line", &[], TextStyle::new(14.0, 500.0), 2.0, None);
    let want_hot = direct(&mut ts, &hot, [8.0, 12.0], 1.0, false, all.clone());
    assert_eq!(cached(&mut ts, &hot, [8.0, 12.0], 1.0, false, all.clone()), want_hot);
    assert_eq!(ts.glyph_cache.len(), 31);

    // Active soft trim_unused() keeps cold live entries warm so scrolling never stutters.
    ts.trim_unused();
    assert_eq!(ts.glyph_cache.len(), 31, "trim_unused must keep live cold entries warm");

    let bytes_before = ts.glyph_cache.bytes();
    let gauge_before = ts.glyph_cache.gauge_bytes();

    // Idle rest() evicts all 30 cold entries, keeps the latest-frame hot entry, and shrinks slack.
    ts.rest();
    assert_eq!(ts.glyph_cache.len(), 1, "only latest-frame entry survives idle rest");
    assert!(ts.glyph_cache.bytes() < bytes_before / 10);
    assert_eq!(
        ts.glyph_cache.bytes(),
        ts.glyph_cache.entries.values().map(Entry::size).sum::<usize>()
    );
    let hot_entry = ts.glyph_cache.entries.values().next().expect("hot entry kept");
    assert_eq!(hot_entry.glyphs.capacity(), hot_entry.glyphs.len());
    assert_eq!(hot_entry.lines.capacity(), hot_entry.lines.len());
    assert_eq!(hot_entry.faces.capacity(), hot_entry.faces.len());
    assert_eq!(hot_entry.coords.capacity(), hot_entry.coords.len());
    if procwatch::gauges_enabled() {
        assert!(ts.glyph_cache.gauge_bytes() < gauge_before);
        assert_eq!(ts.glyph_cache.gauge_bytes(), ts.glyph_cache.retained_bytes());
    }

    // Repeated rest() before the next frame is idempotent and keeps the visible entry warm.
    ts.rest();
    assert_eq!(ts.glyph_cache.len(), 1);

    // Wake replay on the visible hot layout walks zero Parley lines and matches direct emission.
    let flat_before = ts.glyph_cache.flattened;
    assert_eq!(cached(&mut ts, &hot, [8.0, 12.0], 1.0, false, all.clone()), want_hot);
    assert_eq!(ts.glyph_cache.flattened, flat_before, "hot entry replays without re-flattening");

    // Cold paragraph scrolled back into view re-flattens cleanly and matches direct emission.
    let want_cold = direct(&mut ts, &cold[0], [0.0, 0.0], 1.0, false, all.clone());
    assert_eq!(cached(&mut ts, &cold[0], [0.0, 0.0], 1.0, false, all), want_cold);

    // Resting after a frame that painted no GlyphCache entries releases the map completely.
    ts.begin_frame();
    ts.rest();
    assert_eq!(ts.glyph_cache.len(), 0);
    assert_eq!(ts.glyph_cache.bytes(), 0);
    assert_eq!(ts.glyph_cache.entries.capacity(), 0);
    if procwatch::gauges_enabled() {
        assert_eq!(ts.glyph_cache.gauge_bytes(), 0);
    }
}

/// Even when a single frame paints more than `IDLE_BYTES` of distinct paragraphs, `TextSystem::rest()`
/// caps retained `GlyphCache` storage to `IDLE_BYTES` / `IDLE_ENTRIES` and syncs `gauge_bytes()`.
#[test]
fn rest_caps_glyph_cache_to_idle_budget_on_large_frame() {
    let mut ts = TextSystem::default();
    ts.set_glyph_inks(Color::WHITE, &[]);
    let all = f32::NEG_INFINITY..f32::INFINITY;
    ts.begin_frame();

    let mut held = Vec::new();
    for i in 0..80 {
        let l = ts.layout_rich(
            &format!("block {i} {}", PROSE.repeat(10)),
            &[],
            TextStyle::new(13.0, 400.0),
            2.0,
            Some(300.0),
        );
        let _ = cached(&mut ts, &l, [0.0, 0.0], 1.0, false, all.clone());
        held.push(l);
        if ts.glyph_cache.bytes() > IDLE_BYTES + (512 << 10) {
            break;
        }
    }
    assert!(
        ts.glyph_cache.bytes() > IDLE_BYTES,
        "expected > IDLE_BYTES before rest, got {}",
        ts.glyph_cache.bytes()
    );

    // Soft trim keeps the active working set above IDLE_BYTES.
    ts.trim_unused();
    assert!(ts.glyph_cache.bytes() > IDLE_BYTES);

    // Idle rest caps retained bytes and entry count cleanly.
    ts.rest();
    assert!(
        ts.glyph_cache.bytes() <= IDLE_BYTES,
        "idle rest byte cap exceeded: {} > {IDLE_BYTES}",
        ts.glyph_cache.bytes()
    );
    assert!(ts.glyph_cache.len() <= IDLE_ENTRIES);
    assert_eq!(
        ts.glyph_cache.bytes(),
        ts.glyph_cache.entries.values().map(Entry::size).sum::<usize>()
    );
    if procwatch::gauges_enabled() {
        assert_eq!(ts.glyph_cache.gauge_bytes(), ts.glyph_cache.retained_bytes());
    }
    drop(held);
}

/// `TextSystem::touch_glyph_cache_layout` preserves a visible layout's cached glyph runs across
/// `rest()` even when a later frame advanced `glyph_cache.frame` without re-querying `GlyphCache`.
#[test]
fn touch_glyph_cache_layout_preserves_visible_entries_across_advanced_frame_rest() {
    let mut ts = TextSystem::default();
    ts.set_glyph_inks(Color::WHITE, &[]);
    let all = f32::NEG_INFINITY..f32::INFINITY;

    ts.begin_frame();
    let visible = ts.layout_rich("Visible kept text", &[], TextStyle::new(14.0, 400.0), 2.0, None);
    let cold = ts.layout_rich(&PROSE.repeat(2), &[], TextStyle::new(13.0, 400.0), 2.0, Some(260.0));
    let want_vis = direct(&mut ts, &visible, [0.0, 0.0], 1.0, false, all.clone());
    assert_eq!(cached(&mut ts, &visible, [0.0, 0.0], 1.0, false, all.clone()), want_vis);
    let _ = cached(&mut ts, &cold, [0.0, 0.0], 1.0, false, all.clone());
    assert_eq!(ts.glyph_cache.len(), 2);

    // Advance frame without calling GlyphCache for either layout (models a PaintKeep/TextQuads frame).
    ts.begin_frame();
    let tl = TextLayout::Single(Rc::clone(&visible));
    ts.touch_glyph_cache_layout(&tl);
    ts.rest();

    assert_eq!(ts.glyph_cache.len(), 1, "touched visible layout stays warm; untouched cold evicts");
    let flat_before = ts.glyph_cache.flattened;
    assert_eq!(cached(&mut ts, &visible, [0.0, 0.0], 1.0, false, all), want_vis);
    assert_eq!(ts.glyph_cache.flattened, flat_before, "touched layout replays with zero re-flattening");
    drop(cold);
}

/// Soft trim (`TextSystem::trim_unused()`) evicts stale cache-only entries (`strong_count() == 1`
/// held solely in `TextSystem::layouts`) after more than `SOFT_TRIM_STALE_FRAMES` frames without
/// painting, never evicts mounted `Keep::Owned` layouts (also `strong_count() == 1`) or mounted
/// cached layouts (`strong_count() >= 2`), shrinks surviving entries' Vec slack, and preserves
/// `Glyph == 32 B`.
#[test]
fn soft_trim_evicts_old_cache_only_entries_keeps_mounted_and_owned_and_shrinks_slack() {
    assert_eq!(size_of::<Glyph>(), 32);

    let mut ts = TextSystem::default();
    ts.set_glyph_inks(Color::WHITE, &[]);
    let all = f32::NEG_INFINITY..f32::INFINITY;
    let style = TextStyle::new(13.0, 400.0);

    // Frame 1 (commit 0): one transient layout to seed `spare` on frame 2, one mounted cached
    // layout (`strong_count() == 2`), one mounted `Keep::Owned` layout (`strong_count() == 1`,
    // never in `ts.layouts`), and two cache-only layouts (`strong_count() == 1` in `ts.layouts`).
    ts.begin_frame();
    let big_temp = Rc::new(
        (*ts.layout_rich(&PROSE.repeat(10), &[], style, 2.0, Some(280.0))).clone(),
    );
    let _ = cached(&mut ts, &big_temp, [0.0, 0.0], 1.0, false, all.clone());
    drop(big_temp);

    let mounted = ts.layout_rich("Mounted offscreen label", &[], style, 2.0, None);
    let _ = cached(&mut ts, &mounted, [0.0, 0.0], 1.0, false, all.clone());
    assert_eq!(Rc::strong_count(&mounted), 2);

    let owned_spec = TextInput::plain("Mounted owned paragraph line", &[], style);
    let owned_mounted = ts.layout_input(&owned_spec, 2.0, None, Alignment::Start, Keep::Owned);
    assert_eq!(Rc::strong_count(&owned_mounted), 1);
    let owned_key = Rc::as_ptr(&owned_mounted) as usize;
    let _ = cached(&mut ts, &owned_mounted, [0.0, 0.0], 1.0, false, all.clone());

    let stale_old = ts.layout_rich("Stale cache-only label from old frame", &[], style, 2.0, None);
    let stale_old_key = Rc::as_ptr(&stale_old) as usize;
    let _ = cached(&mut ts, &stale_old, [0.0, 0.0], 1.0, false, all.clone());
    assert_eq!(Rc::strong_count(&stale_old), 2);
    drop(stale_old);

    // Pre-cache a second cache-only entry in commit 0 that will not paint until frame 121.
    let stale_recent = ts.layout_rich("Recently painted cache-only label", &[], style, 2.0, None);
    ts.end_commit();

    // Frame 2: `big_temp` retires into `spare`; `mounted_slack` reuses `spare` so its `glyphs`
    // Vec has substantial over-allocated capacity.
    ts.begin_frame();
    let mounted_slack = ts.layout_rich("Short label reusing spare", &[], style, 2.0, None);
    let _ = cached(&mut ts, &mounted_slack, [0.0, 0.0], 1.0, false, all.clone());
    let slack_key = Rc::as_ptr(&mounted_slack) as usize;
    let slack_entry = ts
        .glyph_cache
        .entries
        .iter()
        .find(|(k, _)| k.layout == slack_key)
        .expect("mounted_slack entry")
        .1;
    let slack_len = slack_entry.glyphs.len();
    assert!(
        slack_entry.glyphs.capacity() > slack_len,
        "spare reuse should leave Vec capacity slack",
    );

    // Advance to frame 121: `stale_old` and `owned_mounted` have age 120 (<= 120), so soft trim
    // keeps all 5 entries while shrinking `mounted_slack`'s Vec slack.
    for _ in 0..119 {
        ts.begin_frame();
    }
    assert_eq!(ts.glyph_cache.frame, 121);
    let _ = cached(&mut ts, &stale_recent, [0.0, 0.0], 1.0, false, all);
    drop(stale_recent);

    ts.trim_unused();
    assert_eq!(ts.glyph_cache.len(), 5, "age == 120 stays warm during soft trim");
    let slack_after = ts
        .glyph_cache
        .entries
        .iter()
        .find(|(k, _)| k.layout == slack_key)
        .expect("mounted_slack kept")
        .1
        .glyphs
        .capacity();
    assert_eq!(slack_after, slack_len, "trim_unused shrinks per-entry Vec slack");

    // Frame 122: `stale_old` now has age 121 (> 120) and is held only by `ts.layouts`, so
    // `trim_unused()` evicts it while keeping mounted `Keep::Owned` (`strong_count() == 1`),
    // mounted cached (`strong_count() == 2`), and recently painted cache-only entries.
    ts.begin_frame();
    assert_eq!(ts.glyph_cache.frame, 122);
    ts.trim_unused();
    assert_eq!(ts.glyph_cache.len(), 4, "stale cache-only entry older than 120 frames must evict");
    assert!(
        !ts.glyph_cache.entries.keys().any(|k| k.layout == stale_old_key),
        "stale cache-only layout must be evicted",
    );
    assert!(
        ts.glyph_cache.entries.keys().any(|k| k.layout == owned_key),
        "mounted Keep::Owned layout must survive trim_unused past 120 frames",
    );
    assert_eq!(
        ts.glyph_cache.bytes(),
        ts.glyph_cache.entries.values().map(Entry::size).sum::<usize>()
    );
    if procwatch::gauges_enabled() {
        assert_eq!(ts.glyph_cache.gauge_bytes(), ts.glyph_cache.retained_bytes());
    }
    drop((mounted, owned_mounted, mounted_slack));
}

/// Active soft trim (`trim_with(false, ...)`) keeps mounted (`refs > 1`) entries warm for
/// `< MOUNTED_COLD_FRAMES` (600) frames, evicts them once unpainted for `>= 600` frames while
/// preserving visible painted entries, enforces `ACTIVE_SOFT_BYTES` (1.5 MiB) on >120-frame LRU
/// entries, and keeps `rune.text.caches` gauge synced.
#[test]
fn active_soft_trim_evicts_cold_mounted_entries_and_enforces_active_soft_bytes() {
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
    assert_eq!(cached(&mut ts, &cold_mounted, [0.0, 0.0], 1.0, false, all.clone()), want_cold);
    drop((cold_mounted, visible));

    // Exceed ACTIVE_SOFT_BYTES with mounted entries aged 121..599 frames: LRU evicts down to 1.5 MiB.
    let mut ts2 = TextSystem::default();
    ts2.set_glyph_inks(Color::WHITE, &[]);
    ts2.begin_frame();
    let mut held = Vec::new();
    for i in 0..120 {
        let l = ts2.layout_rich(&format!("mounted {i} {}", PROSE.repeat(10)), &[], style, 2.0, Some(300.0));
        let _ = cached(&mut ts2, &l, [0.0, 0.0], 1.0, false, all.clone());
        held.push(l);
        if ts2.glyph_cache.bytes() > ACTIVE_SOFT_BYTES + (256 << 10) {
            break;
        }
    }
    assert!(ts2.glyph_cache.bytes() > ACTIVE_SOFT_BYTES);
    for _ in 0..121 {
        ts2.begin_frame();
    }
    let hot = ts2.layout_rich("Current visible header", &[], style, 2.0, None);
    let hot_key = Rc::as_ptr(&hot).addr();
    let _ = cached(&mut ts2, &hot, [0.0, 0.0], 1.0, false, all);
    ts2.trim_unused();
    assert!(
        ts2.glyph_cache.bytes() <= ACTIVE_SOFT_BYTES,
        "active soft trim exceeded ACTIVE_SOFT_BYTES: {} > {ACTIVE_SOFT_BYTES}",
        ts2.glyph_cache.bytes(),
    );
    assert!(ts2.glyph_cache.entries.keys().any(|k| k.layout == hot_key), "fresh entry must survive");
    assert_eq!(ts2.glyph_cache.bytes(), ts2.glyph_cache.entries.values().map(Entry::size).sum::<usize>());
    if procwatch::gauges_enabled() {
        assert_eq!(ts2.glyph_cache.gauge_bytes(), ts2.glyph_cache.retained_bytes());
    }
    drop((held, hot));
}
