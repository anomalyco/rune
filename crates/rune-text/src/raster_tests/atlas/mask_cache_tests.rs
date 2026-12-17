use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use crate::*;
use crate::atlas::mask_cache::*;
use crate::atlas::mask_cache::Entry;
use crate::atlas::mask_cache::codec::decode;

impl crate::TextSystem {
    fn mask_snapshot(&self, stamp: u64) -> Snapshot {
        self.raster.mask_snapshot(&self.atlas, &self.font_state.fonts, stamp)
    }
}

static ICON: Icon = Icon {
    name: "corner",
    view: 16.0,
    body: r#"<path d="M2 2h9v4H6v8H2z" fill="currentColor"/>"#,
};

const ASKS: [((u32, f32), Facing); 3] = [((18, 18.0), Facing::Upright), ((18, 18.0), Facing::Mirrored), ((17, 16.5), Facing::Upright)];

/// Each of [`ASKS`]' slots as the atlas holds it, border included, in the order asked.
fn slots(text: &mut TextSystem) -> Vec<Vec<u8>> {
    ASKS.iter().map(|&(size, facing)| {
        let before = text.atlas.icons.len();
        assert!(text.icon_quad_sized(&ICON, size, [0.0, 0.0], facing).is_some());
        assert_eq!(text.atlas.icons.len(), before + 1, "each ask is an atlas entry of its own");
        let short = ((size.0 as f32 - size.1) * 64.0).round() as u32;
        let key = crate::atlas::IconKey { icon: IconCacheKey::Static(&ICON as *const Icon as usize), size: size.0 | (short << 24) | (u32::from(facing == Facing::Mirrored) << 31), stroke_scale: crate::icon::stroke_scale::DEFAULT_STROKE_SCALE_Q };
        let g = text.atlas.icons[&key].expect("placed");
        let page = text.atlas.page_data(usize::from(g.page)).expect("its page");
        (0..u32::from(g.h)).flat_map(|row| {
            let at = ((u32::from(g.y) + row) * ATLAS_SIZE + u32::from(g.x)) as usize;
            page[at..at + usize::from(g.w)].iter().copied()
        }).collect()
    }).collect()
}

/// The icons a launch drew are in what it saves, and the next launch's atlas holds the same
/// texels for them: upright, mirrored and at a fractional size.
#[test]
fn a_saved_icon_is_placed_texel_for_texel() {
    let mut first = TextSystem::default();
    let drawn = slots(&mut first);
    assert_ne!(drawn[0], drawn[1], "the mirrored drawing differs, or the test proves nothing about facing");
    let cache = decode(&first.mask_snapshot(7).encode(), Some(7)).expect("this build's cache");
    assert_eq!(cache.len(), ASKS.len());
    let mut second = TextSystem::default();
    second.raster.masks.offered = Some(Arc::new(cache));
    assert_eq!(slots(&mut second), drawn);
    // And what the second launch saves still holds them (they are its masks in use).
    let again = decode(&second.mask_snapshot(7).encode(), Some(7)).expect("this build's cache");
    assert_eq!(again.len(), ASKS.len());
}

/// The texels come from the cache, not from a second drawing: a cache whose bytes are changed
/// shows through.
#[test]
fn a_cached_icon_is_not_drawn_again() {
    let mut first = TextSystem::default();
    let drawn = slots(&mut first);
    let mut cache = decode(&first.mask_snapshot(7).encode(), Some(7)).expect("this build's cache");
    cache.data.fill(0x5a);
    let mut second = TextSystem::default();
    second.raster.masks.offered = Some(Arc::new(cache));
    let placed = slots(&mut second);
    for (placed, drawn) in placed.iter().zip(&drawn) {
        assert_eq!(placed.len(), drawn.len());
        assert_eq!(placed.iter().filter(|&&t| t == 0x5a).count(), placed.len() - border(placed.len()));
    }
}

/// Texels in a square slot's one-texel border.
fn border(texels: usize) -> usize {
    let side = texels.isqrt();
    4 * side - 4
}

/// Another build's cache (another link stamp) is no cache, and an icon whose saved mask is of
/// another canvas is drawn afresh.
#[test]
fn another_builds_icons_are_drawn_afresh() {
    let mut first = TextSystem::default();
    let drawn = slots(&mut first);
    let bytes = first.mask_snapshot(7).encode();
    assert!(decode(&bytes, Some(8)).is_none());
    let mut cache = decode(&bytes, Some(7)).expect("this build's cache");
    cache.data.fill(0x5a);
    for entry in cache.entries.values_mut() { entry.w -= 1; }
    let mut second = TextSystem::default();
    second.raster.masks.offered = Some(Arc::new(cache));
    assert_eq!(slots(&mut second), drawn);
}

#[test]
fn saved_icons_keep_distinct_stroke_scales_apart() {
    static STROKED: Icon = Icon {
        name: "stroked-line",
        view: 24.0,
        body: r#"<path d="M2 12H22" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="butt"/>"#,
    };
    let read_slot = |text: &mut TextSystem, scale: f32| -> Vec<u8> {
        let q = text.icon_quad_sized_scaled(&STROKED, (24, 24.0), [0.0, 0.0], Facing::Upright, scale).expect("placed");
        let (scale_q, _) = crate::icon::stroke_scale::quantize(scale);
        let key = crate::atlas::IconKey { icon: IconCacheKey::Static(&STROKED as *const Icon as usize), size: 24, stroke_scale: scale_q };
        let g = text.atlas.icons[&key].expect("entry");
        let page = text.atlas.page_data(usize::from(g.page)).expect("page");
        let _ = q;
        (0..u32::from(g.h)).flat_map(|row| {
            let at = ((u32::from(g.y) + row) * ATLAS_SIZE + u32::from(g.x)) as usize;
            page[at..at + usize::from(g.w)].iter().copied()
        }).collect()
    };

    let mut first = TextSystem::default();
    let half = read_slot(&mut first, 0.5);
    let two = read_slot(&mut first, 2.0);
    assert_ne!(half, two);

    let cache = decode(&first.mask_snapshot(9).encode(), Some(9)).expect("cache");
    assert_eq!(cache.len(), 2);

    let mut second = TextSystem::default();
    second.raster.masks.offered = Some(Arc::new(cache));
    assert_eq!(read_slot(&mut second, 0.5), half);
    assert_eq!(read_slot(&mut second, 2.0), two);
}

/// A cache file made of `count` table entries and `data` bytes, under a build's stamp.
fn cache_bytes(stamp: u64, count: u32, table: &[u8], data: &[u8]) -> Vec<u8> {
    let mut b = MAGIC.to_vec();
    b.extend_from_slice(&FORMAT.to_le_bytes());
    b.extend_from_slice(&stamp.to_le_bytes());
    b.extend_from_slice(&count.to_le_bytes());
    b.extend_from_slice(table);
    b.extend_from_slice(data);
    b
}

#[test]
fn a_cache_entry_larger_than_the_file_is_no_cache() {
    let mut entry = [0u8; ENTRY_BYTES];
    entry[KEY_BYTES..KEY_BYTES + 4].copy_from_slice(&0x3fff_ffffu32.to_le_bytes()); // width
    entry[KEY_BYTES + 4..KEY_BYTES + 8].copy_from_slice(&u32::MAX.to_le_bytes()); // height
    let bytes = cache_bytes(7, 1, &entry, &[]);
    assert!(decode(&bytes, Some(7)).is_none(), "w * h overflows the texel count");
}

#[test]
fn a_cache_entry_count_larger_than_the_file_is_no_cache() {
    let bytes = cache_bytes(7, u32::MAX, &[0u8; ENTRY_BYTES], &[]);
    assert!(decode(&bytes, Some(7)).is_none(), "the table would run past the bytes");
}

#[test]
fn a_cache_mask_bigger_than_an_atlas_page_is_no_cache() {
    let mut entry = [0u8; ENTRY_BYTES];
    entry[KEY_BYTES..KEY_BYTES + 4].copy_from_slice(&65_536u32.to_le_bytes()); // width
    entry[KEY_BYTES + 4..KEY_BYTES + 8].copy_from_slice(&65_536u32.to_le_bytes()); // height
    let bytes = cache_bytes(7, 1, &entry, &[]);
    assert!(decode(&bytes, Some(7)).is_none(), "no mask is larger than a page");
}

#[test]
fn blank_entries_count_toward_snapshot_budget() {
    let icons: Vec<(StableKey, Item)> = (0..25_000u32)
        .map(|i| {
            let id = (u64::from(i) << 32) | u64::from(i);
            (StableKey::from_icon_id(id, 16, 0), Item::Blank)
        })
        .collect();
    let snap = Snapshot {
        stamp: 11,
        items: Vec::new(),
        icons,
        fills: Vec::new(),
        store: None,
        rebuild: None,
        gpu_coords: FxHashMap::default(),
        apple_pipeline: None,
        fonts: FxHashMap::default(),
        earlier: None,
    };
    let encoded = snap.encode();
    let header_bytes = MAGIC.len() + 16;
    assert!(
        encoded.len() <= header_bytes + BUDGET,
        "blank entries pushed encoded snapshot ({}) past header + BUDGET ({})",
        encoded.len(),
        header_bytes + BUDGET,
    );
    let cache = decode(&encoded, Some(11)).expect("valid bounded cache");
    assert_eq!(cache.len(), BUDGET / ENTRY_BYTES);
}

/// Local `OfferedSlot` and per-`Masks` boot snapshots drop once startup settles (`Saving::Written`
/// via `SavingEvent::Settle`, or idle `rest()` when no sink/stamp is active), preserve newer
/// `offer()` snapshots via `Arc::ptr_eq`, and leave later windows rasterizing cleanly.
#[test]
fn offered_mask_cache_releases_after_settle_and_rest() {
    let mut source = TextSystem::default();
    let drawn = slots(&mut source);
    let encoded = source.mask_snapshot(13).encode();
    let decoded = decode(&encoded, Some(13)).expect("valid snapshot");
    assert_eq!(decoded.len(), ASKS.len());

    // Isolated local slot: zero shared-state interference with parallel tests.
    let slot = OfferedSlot::new();
    slot.set(decoded);
    assert!(slot.is_present());

    let mut win1 = Masks::default();
    let mut win2 = Masks::default();
    win1.offered = slot.get();
    win2.offered = slot.get();
    let weak = Arc::downgrade(win1.offered.as_ref().expect("win1 offered"));

    // Soft trim and idle rest before win1's write finishes keep the slot warm for startup.
    win1.trim_with(&slot, false, true);
    win1.trim_with(&slot, true, true);
    assert!(slot.is_present());
    assert!(win1.offered.is_some());

    // Once win1 finishes writing (done == true), trim_with routes through Saving::step(Settle),
    // transitions Writing -> Written, drops win1.offered, and clears the matching slot.
    win1.saving.writing(Arc::new(AtomicBool::new(true)), 1);
    win1.trim_with(&slot, false, true);
    assert!(matches!(win1.saving, Saving::Written { .. }));
    assert!(win1.offered.is_none());
    assert!(!slot.is_present());

    // win2 drops its stale clone on rest() once the slot retired it, freeing the MaskCache.
    win2.trim_with(&slot, true, true);
    assert!(win2.offered.is_none());
    assert!(weak.upgrade().is_none(), "last Arc<MaskCache> must drop after rest()");

    // A later window opened post-boot starts cleanly with no offered snapshot and draws identically.
    let mut late = TextSystem::default();
    late.raster.masks.offered = slot.get();
    assert!(late.raster.masks.offered.is_none());
    assert_eq!(slots(&mut late), drawn);

    // Arc::ptr_eq guard: a settled window never discards a newer offer() placed in the slot.
    slot.set(decode(&encoded, Some(13)).expect("v1"));
    let mut older = Masks::default();
    older.offered = slot.get();
    let older_weak = Arc::downgrade(older.offered.as_ref().expect("older offered"));
    slot.set(decode(&encoded, Some(13)).expect("v2"));
    let newer_arc = slot.get().expect("v2 present");
    older.saving.writing(Arc::new(AtomicBool::new(true)), 1);
    older.trim_with(&slot, false, true);
    assert!(older.offered.is_none());
    assert!(older_weak.upgrade().is_none(), "old snapshot dropped");
    assert!(slot.holds_same(&newer_arc), "newer offer() must remain intact");
    drop(newer_arc);

    // Without a save sink / build stamp, soft trim keeps it, while idle rest releases the matching slot.
    let mut ro = Masks::default();
    ro.offered = slot.get();
    let ro_weak = Arc::downgrade(ro.offered.as_ref().expect("ro offered"));
    ro.trim_with(&slot, false, false);
    assert!(slot.is_present());
    assert!(ro.offered.is_some());
    ro.trim_with(&slot, true, false);
    assert!(ro.offered.is_none());
    assert!(!slot.is_present());
    assert!(ro_weak.upgrade().is_none());
}

#[test]
fn mask_snapshot_rebuilds_windfoil_fills_after_gpu_outline_drop() {
    let mut cpu = TextSystem::default();
    let mut gpu = TextSystem::default();
    for ts in [&mut cpu, &mut gpu] {
        ts.set_font_smoothing(FontSmoothing::WindfoilChromium);
        ts.atlas.outlines.set_support(outline::Support::Drawn);
    }
    let style = TextStyle::new(15.0, 400.0);
    let lc = cpu.layout_rich("Disk cache 123", &[], style, 1.0, None);
    let lg = gpu.layout_rich("Disk cache 123", &[], style, 1.0, None);
    let mut qc = Vec::new();
    let mut qg = Vec::new();
    cpu.glyphs_for_layout(&lc, 1.0, [0.0, 0.0], true, &mut qc);
    gpu.glyphs_for_layout(&lg, 1.0, [0.0, 0.0], true, &mut qg);

    gpu.atlas.outlines.drain_dirty_rects(|_, _, _, _, _| {});
    gpu.atlas.outlines.set_backing(outline::OutlineBacking::Gpu);
    assert_eq!(gpu.atlas.outlines.cpu_texel_bytes(), 0);

    let cpu_bytes = cpu.mask_snapshot(77).encode();
    let gpu_bytes = gpu.mask_snapshot(77).encode();
    let cpu_cache = decode(&cpu_bytes, Some(77)).expect("cpu cache decodes");
    let gpu_cache = decode(&gpu_bytes, Some(77)).expect("gpu cache decodes");
    assert!(!gpu_cache.entries.is_empty(), "gpu snapshot must save Windfoil fills");
    assert_eq!(gpu_cache.entries.len(), cpu_cache.entries.len());
    for (k, ce) in &cpu_cache.entries {
        let ge = gpu_cache.entries.get(k).expect("same glyph key in gpu snapshot");
        assert_eq!((ge.w, ge.h, ge.left, ge.top, ge.lcd()), (ce.w, ce.h, ce.left, ce.top, ce.lcd()));
        assert_eq!(
            &gpu_cache.data[ge.range()],
            &cpu_cache.data[ce.range()],
            "rebuilt mask bytes in gpu snapshot must match cpu snapshot byte-for-byte",
        );
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn mask_snapshot_reconstructs_promoted_gpu_masks_after_rest() {
    let mut cpu = TextSystem::default();
    let mut gpu = TextSystem::default();
    for ts in [&mut cpu, &mut gpu] {
        ts.set_font_smoothing(FontSmoothing::WindfoilChromium);
        ts.atlas.outlines.set_support(outline::Support::Drawn);
    }
    gpu.atlas.set_backing(crate::AtlasBacking::Gpu);
    assert!(!gpu.atlas.outlines.set_backing(outline::OutlineBacking::Gpu));

    let style = TextStyle::new(15.0, 400.0);
    let lc = cpu.layout_rich("Warm boot cache 987", &[], style, 1.0, None);
    let lg = gpu.layout_rich("Warm boot cache 987", &[], style, 1.0, None);
    let (mut qc, mut qg) = (Vec::new(), Vec::new());
    cpu.glyphs_for_layout(&lc, 1.0, [0.0, 0.0], true, &mut qc);
    gpu.glyphs_for_layout(&lg, 1.0, [0.0, 0.0], true, &mut qg);

    let mut i = 1u32;
    while gpu.atlas.outlines.rows() <= outline::OutlineStore::MIN_ROWS {
        assert_ne!(gpu.atlas.outlines.hint([i as f64, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]), 0);
        i += 1;
    }
    gpu.atlas.outlines.drain_dirty_rects(|_, _, _, _, _| {});
    assert!(!gpu.atlas.take_fills().is_empty());
    gpu.rest();
    assert_eq!(gpu.atlas.outlines.rows(), 0);
    assert!(gpu.atlas.has_gpu_masks());

    let cpu_cache = decode(&cpu.mask_snapshot(78).encode(), Some(78)).expect("cpu cache decodes");
    let gpu_cache = decode(&gpu.mask_snapshot(78).encode(), Some(78)).expect("gpu cache decodes");
    assert!(!gpu_cache.entries.is_empty(), "promoted GpuMasks must serialize into boot cache");
    assert_eq!(gpu_cache.entries.len(), cpu_cache.entries.len());
    for (k, ce) in &cpu_cache.entries {
        let ge = gpu_cache.entries.get(k).expect("same glyph key after GpuMask promotion");
        assert_eq!((ge.w, ge.h, ge.left, ge.top, ge.lcd()), (ce.w, ce.h, ce.left, ce.top, ce.lcd()));
        assert_eq!(
            &gpu_cache.data[ge.range()],
            &cpu_cache.data[ce.range()],
            "reconstructed GpuMask bytes must match CPU boot snapshot byte-for-byte",
        );
    }
}
#[test]
fn mask_snapshot_skips_unmapped_record_or_hint_instead_of_writing_blank_masks() {
    let mut ts = TextSystem::default();
    ts.set_font_smoothing(FontSmoothing::WindfoilChromium);
    ts.atlas.outlines.set_support(outline::Support::Drawn);
    let style = TextStyle::new(15.0, 400.0);
    let layout = ts.layout_rich("AB", &[], style, 1.0, None);
    let mut quads = Vec::new();
    ts.glyphs_for_layout(&layout, 1.0, [0.0, 0.0], true, &mut quads);
    ts.atlas.outlines.drain_dirty_rects(|_, _, _, _, _| {});
    ts.atlas.outlines.set_backing(outline::OutlineBacking::Gpu);

    // Snapshot with missing record metadata: every fill whose record fails to remap must be
    // omitted rather than written as an all-zero mask.
    let mut snap_missing_rec = ts.mask_snapshot(88);
    if let Some(ref mut rb) = snap_missing_rec.rebuild {
        rb.records.clear();
    }
    let decoded_rec = decode(&snap_missing_rec.encode(), Some(88)).expect("valid cache");
    assert!(decoded_rec.entries.is_empty(), "unmapped record fills must be skipped, not written blank");

    // Snapshot where every fill expects a non-zero hint that is missing from `rebuild.hints`:
    // those fills must also be skipped rather than silently falling back to hint = 0.
    let mut snap_missing_hint = ts.mask_snapshot(89);
    for q in &mut snap_missing_hint.fills {
        q.fill.hint = 9999;
    }
    if let Some(ref mut rb) = snap_missing_hint.rebuild {
        rb.hints.clear();
    }
    let decoded_hint = decode(&snap_missing_hint.encode(), Some(89)).expect("valid cache");
    assert!(decoded_hint.entries.is_empty(), "unmapped non-zero hint fills must be skipped");
}

#[test]
fn trim_masks_retires_unreferenced_font_hashes_and_preserves_live_ones() {
    let mut ts = TextSystem::default();
    ts.set_font_smoothing(FontSmoothing::WindfoilChromium);
    ts.atlas.outlines.set_support(outline::Support::Drawn);
    let style = TextStyle::new(15.0, 400.0);
    let layout = ts.layout_rich("Live glyphs", &[], style, 1.0, None);
    let mut quads = Vec::new();
    ts.glyphs_for_layout(&layout, 1.0, [0.0, 0.0], true, &mut quads);
    assert!(!ts.raster.masks.font_hashes.is_empty(), "live Windfoil glyphs record their font hash");

    let live_ids: Vec<u64> = ts.raster.masks.font_hashes.keys().copied().collect();
    let stale_id = 0xDEAD_BEEF_u64;
    ts.raster.masks.font_hashes.insert(stale_id, 1234);

    ts.trim_masks(true);
    assert!(
        !ts.raster.masks.font_hashes.contains_key(&stale_id),
        "unreferenced font hash must be retired from masks.font_hashes on trim_masks",
    );
    for id in &live_ids {
        assert!(
            ts.raster.masks.font_hashes.contains_key(id) && ts.mask_font_blob(*id).is_some(),
            "font hash and collection blob referenced by live atlas masks/outlines must be preserved",
        );
    }

    // Once atlas masks and outlines clear, the previously live font hashes retire on trim_masks too.
    ts.atlas.map.clear();
    ts.atlas.outlines.release();
    ts.trim_masks(true);
    assert!(ts.raster.masks.font_hashes.is_empty(), "all unreferenced font hashes retire once atlas & outlines clear");
}

#[test]
fn trim_masks_prunes_evicted_icon_keys_and_preserves_live_ones() {
    let mut ts = TextSystem::default();
    let _ = slots(&mut ts);
    assert_eq!(ts.atlas.icons.len(), ASKS.len());
    assert_eq!(ts.raster.masks.icons.len(), ASKS.len());

    // Simulate an in-flight background save (`Saving::Writing`) while evicting two of the three
    // atlas icon entries: pruning must drop only evicted keys even when `masks.fonts` is empty.
    ts.raster.masks.saving = Saving::Writing { done: Arc::new(AtomicBool::new(false)), placed: 1 };
    let live_key = *ts.atlas.icons.keys().next().expect("at least one live icon key");
    ts.atlas.icons.retain(|k, _| *k == live_key);
    assert_eq!(ts.atlas.icons.len(), 1);

    ts.trim_masks(false);
    assert_eq!(ts.raster.masks.icons.len(), 1, "evicted icon keys must be pruned from masks.icons");
    assert!(ts.raster.masks.icons.contains_key(&live_key), "live atlas icon key must be preserved");

    // Inflate `masks.icons` capacity with stale keys and verify `trim_masks` shrinks it back down.
    let dummy_stable = StableKey::icon(&ICON, 16, 0);
    for i in 0..128u32 {
        let stale = crate::atlas::IconKey {
            icon: IconCacheKey::Static(0x1000 + i as usize),
            size: 16 + i,
            stroke_scale: 0,
        };
        ts.raster.masks.icons.insert(stale, dummy_stable);
    }
    assert!(ts.raster.masks.icons.capacity() >= 128);
    ts.atlas.icons.clear();
    ts.trim_masks(true);
    assert!(ts.raster.masks.icons.is_empty());
    assert!(ts.raster.masks.icons.capacity() <= 32, "masks.icons capacity must shrink after pruning");
}

#[test]
fn packed_mask_cache_sizes_format_v2_wire_roundtrip_and_bounds_rejection() {
    assert_eq!(std::mem::size_of::<StableKey>(), 32);
    assert_eq!(std::mem::size_of::<Entry>(), 16);

    // Verify FORMAT = 2 wire encoding matches legacy 40-byte key layout byte-for-byte.
    let gkey = GlyphKey::new(0xAAAA, 513, 0x0012_3456, 16.0f32.to_bits(), 0x1122_3344_5566_7788, 59, 3, 0x3E80_0000, 0x65, 12, true);
    let stable_mask = StableKey::of(&gkey, 0x0102_0304_0506_0708);
    let stable_color = StableKey::color(&gkey.for_color(), 0x0102_0304_0506_0708);
    let icon_id = 0xFEDC_BA98_7654_3210u64;
    let stable_icon = StableKey::from_icon_id(icon_id, 24 | (1u32 << 31), 0x0180);

    let mut wire_mask = Vec::new();
    stable_mask.put(&mut wire_mask);
    assert_eq!(wire_mask.len(), KEY_BYTES);
    assert_eq!(&wire_mask[0..8], &0x0102_0304_0506_0708u64.to_le_bytes());
    assert_eq!(&wire_mask[8..16], &0x1122_3344_5566_7788u64.to_le_bytes());
    assert_eq!(&wire_mask[16..20], &513u32.to_le_bytes());
    assert_eq!(&wire_mask[20..24], &0x0012_3456u32.to_le_bytes());
    assert_eq!(&wire_mask[24..28], &16.0f32.to_bits().to_le_bytes());
    assert_eq!(&wire_mask[28..32], &0x3E80_0000u32.to_le_bytes());
    assert_eq!(&wire_mask[32..40], &[59, 3, 0x65, 12, 1, 0, 0, 0]);
    assert_eq!(StableKey::read(&wire_mask), Some(stable_mask));

    let mut wire_icon = Vec::new();
    stable_icon.put(&mut wire_icon);
    assert_eq!(&wire_icon[0..8], &ICON_FONT.to_le_bytes());
    assert_eq!(&wire_icon[8..16], &icon_id.to_le_bytes());
    assert_eq!(&wire_icon[16..20], &0x0180u32.to_le_bytes());
    assert_eq!(&wire_icon[20..24], &((icon_id >> 32) as u32).to_le_bytes());
    assert_eq!(StableKey::read(&wire_icon), Some(stable_icon));

    // Full FORMAT = 2 decode round-trip for LCD mask, RGBA colour glyph, and icon entries.
    let mut table = Vec::new();
    let mut data = Vec::new();
    let push_row = |k: StableKey, w: u32, h: u32, left: i32, top: i32, lcd: bool, color: bool, bytes: &[u8], table: &mut Vec<u8>, data: &mut Vec<u8>| {
        k.put(table);
        for v in [w | (u32::from(lcd) << 31) | (u32::from(color) << 30), h, left as u32, top as u32] {
            table.extend_from_slice(&v.to_le_bytes());
        }
        data.extend_from_slice(bytes);
    };
    push_row(stable_mask, 6, 2, -3, 11, true, false, &[11u8; 12], &mut table, &mut data);
    push_row(stable_color, 2, 2, -1, 14, false, true, &[22u8; 16], &mut table, &mut data);
    push_row(stable_icon, 3, 3, 0, 0, false, false, &[33u8; 9], &mut table, &mut data);

    let decoded = decode(&cache_bytes(42, 3, &table, &data), Some(42)).expect("valid FORMAT=2 cache");
    assert_eq!(decoded.len(), 3);
    assert!(decoded.color);
    let em = decoded.entries[&stable_mask];
    assert_eq!((em.w, em.h, em.left, em.top, em.lcd(), em.color()), (6, 2, -3, 11, true, false));
    assert_eq!(&decoded.data[em.range()], &[11u8; 12]);
    let ec = decoded.entries[&stable_color];
    assert_eq!((ec.w, ec.h, ec.left, ec.top, ec.lcd(), ec.color()), (2, 2, -1, 14, false, true));
    assert_eq!(&decoded.data[ec.range()], &[22u8; 16]);
    let ei = decoded.entries[&stable_icon];
    assert_eq!((ei.w, ei.h, ei.left, ei.top, ei.lcd(), ei.color()), (3, 3, 0, 0, false, false));
    assert_eq!(&decoded.data[ei.range()], &[33u8; 9]);

    // A single wide bearing outside i16 skips only that entry (advancing offset cleanly) and keeps sibling entries intact.
    let mut mixed_table = Vec::new();
    let mut mixed_data = Vec::new();
    push_row(stable_color, 2, 2, i32::from(i16::MAX) + 1, 14, false, true, &[77u8; 16], &mut mixed_table, &mut mixed_data);
    push_row(stable_mask, 6, 2, -3, 11, true, false, &[11u8; 12], &mut mixed_table, &mut mixed_data);
    let partial = decode(&cache_bytes(42, 2, &mixed_table, &mixed_data), Some(42)).expect("wide bearing must not discard sibling entries");
    assert_eq!(partial.len(), 1);
    assert!(!partial.entries.contains_key(&stable_color));
    assert_eq!(&partial.data[partial.entries[&stable_mask].range()], &[11u8; 12]);

    // Snapshot::encode also omits wide-bearing entries while preserving valid siblings.
    let snap = Snapshot {
        stamp: 43,
        items: Vec::new(),
        icons: vec![
            (stable_color, Item::Bytes(Mask { w: 2, h: 2, left: i32::from(i16::MAX) + 1, top: 0, lcd: false, color: true }, vec![77u8; 16])),
            (stable_icon, Item::Bytes(Mask { w: 3, h: 3, left: 0, top: 0, lcd: false, color: false }, vec![33u8; 9])),
        ],
        fills: Vec::new(),
        store: None,
        rebuild: None,
        gpu_coords: FxHashMap::default(),
        apple_pipeline: None,
        fonts: FxHashMap::default(),
        earlier: None,
    };
    let encoded = decode(&snap.encode(), Some(43)).expect("encoded snapshot decodes");
    assert_eq!(encoded.len(), 1);
    assert!(encoded.entries.contains_key(&stable_icon));

    // Out-of-range key fields are rejected by StableKey::read rather than silently aliased.
    let mut bad_subpx = [0u8; KEY_BYTES];
    bad_subpx[32] = GlyphKey::MAX_SUBPX + 1;
    assert!(StableKey::read(&bad_subpx).is_none());

    let mut bad_glyph = [0u8; KEY_BYTES];
    bad_glyph[20..24].copy_from_slice(&(GlyphKey::MAX_GLYPH + 1).to_le_bytes());
    assert!(StableKey::read(&bad_glyph).is_none());
}

#[test]
fn rest_evicts_unshown_color_glyph_and_retires_its_font_hash_in_same_pass() {
    let mut ts = TextSystem::default();
    let stale_id = 0x1001_u64;
    let active_id = 0x1002_u64;
    ts.raster.masks.font_hashes.insert(stale_id, 10);
    ts.raster.masks.font_hashes.insert(active_id, 20);

    let stale_px = rune_image::pixels::Pixels::new();
    stale_px.set(1, 1, vec![3, 4, 5, 255]);
    let active_px = rune_image::pixels::Pixels::new();
    active_px.set(2, 2, vec![9; 16]);
    ts.raster.color_pixels = vec![stale_px, active_px];
    ts.raster.color_used = vec![false, true];
    let stale_key = GlyphKey::new(stale_id, 0, 100, 16.0f32.to_bits(), 0, 0, 0, 0, 0, 0, false);
    let active_key = GlyphKey::new(active_id, 0, 101, 16.0f32.to_bits(), 0, 0, 0, 0, 0, 0, false);
    ts.raster.color_glyphs.insert(stale_key, ColorGlyph { index: 1, used: false, left: 0, top: 0, w: 1024, h: 512 });
    ts.raster.color_glyphs.insert(active_key, ColorGlyph { index: 2, used: false, left: 0, top: 0, w: 2, h: 2 });
    ts.raster.color_bytes = 1024 * 512 * 4 + 16;

    // Active trim_unused() preserves live colour slots without renumbering.
    ts.trim_unused();
    assert_eq!(ts.raster.color_pixels.len(), 2);
    assert!(ts.raster.masks.font_hashes.contains_key(&stale_id));

    // Single idle rest() pass evicts the unshown burst AND retires its font hash.
    ts.rest();
    assert!(!ts.raster.color_glyphs.contains_key(&stale_key));
    assert!(ts.raster.color_glyphs.contains_key(&active_key));
    assert_eq!(ts.raster.color_bytes, 16);
    assert!(!ts.raster.masks.font_hashes.contains_key(&stale_id), "evicted colour glyph font hash must retire on same rest()");
    assert!(ts.raster.masks.font_hashes.contains_key(&active_id), "active colour glyph font hash must stay resident");
}

#[cfg(not(target_arch = "wasm32"))]
fn promoted_gpu_text_system_at_phases(
    smoothing: FontSmoothing,
    text: &str,
    size: f32,
    x_phases: &[f32],
) -> TextSystem {
    let mut ts = TextSystem::default();
    ts.set_font_smoothing(smoothing);
    ts.atlas.outlines.set_support(outline::Support::Drawn);
    ts.atlas.set_backing(crate::AtlasBacking::Gpu);
    assert!(!ts.atlas.outlines.set_backing(outline::OutlineBacking::Gpu));

    let style = TextStyle::new(size, 400.0);
    let layout = ts.layout_rich(text, &[], style, 1.0, None);
    let mut quads = Vec::new();
    for &dx in x_phases {
        quads.clear();
        ts.glyphs_for_layout(&layout, 1.0, [dx, 0.0], true, &mut quads);
    }

    let mut i = 1u32;
    while ts.atlas.outlines.rows() <= outline::OutlineStore::MIN_ROWS {
        assert_ne!(ts.atlas.outlines.hint([i as f64, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]), 0);
        i += 1;
    }
    ts.atlas.outlines.drain_dirty_rects(|_, _, _, _, _| {});
    assert!(!ts.atlas.take_fills().is_empty());
    ts.rest();
    assert_eq!(ts.atlas.outlines.rows(), 0);
    assert!(ts.atlas.has_gpu_masks());
    ts
}

#[cfg(not(target_arch = "wasm32"))]
fn promoted_gpu_text_system(smoothing: FontSmoothing, text: &str, size: f32) -> TextSystem {
    promoted_gpu_text_system_at_phases(smoothing, text, size, &[0.0])
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn item_gpu_mask_encodes_bit_identically_to_synchronous_reconstruct_gpu_mask() {
    use crate::atlas::fill::Residency;
    use crate::atlas::glyph_emit::{DIRECT_WRITE_KEY, WINDFOIL_KEY};

    for (smoothing, size, stamp) in [
        (FontSmoothing::WindfoilChromium, 15.0f32, 91u64),
        (FontSmoothing::Windfoil, 14.0f32, 92u64),
    ] {
        // Render at four quarter-pixel x phases so multiple subpixel keys share outlines in
        // `GpuMaskScratch` while matching the independent full-capacity synchronous path.
        let ts = promoted_gpu_text_system_at_phases(
            smoothing,
            "Bit-exact Windfoil cache 0123456789!",
            size,
            &[0.0, 0.25, 0.5, 0.75],
        );
        let mut sync_items = Vec::new();
        let mut expected_keys = Vec::new();
        let mut gpu_mask_count = 0usize;
        for (key, residency) in ts.atlas.map.iter() {
            if key.apple() & (WINDFOIL_KEY | DIRECT_WRITE_KEY) != WINDFOIL_KEY
                || !ts.raster.masks.font_hashes.contains_key(&key.font)
            {
                continue;
            }
            let stable = StableKey::of(key, ts.raster.masks.font_hashes[&key.font]);
            expected_keys.push(stable);
            match *residency {
                Residency::Blank => sync_items.push((*key, Item::Blank)),
                Residency::GpuMask(g) => {
                    let bytes = ts
                        .reconstruct_gpu_mask(key, g)
                        .expect("every promoted GpuMask entry must reconstruct");
                    gpu_mask_count += 1;
                    sync_items.push((
                        *key,
                        Item::Bytes(
                            Mask {
                                w: u32::from(g.w),
                                h: u32::from(g.h),
                                left: i32::from(g.left),
                                top: i32::from(g.top),
                                lcd: g.lcd,
                                color: false,
                            },
                            bytes,
                        ),
                    ));
                }
                _ => panic!("expected only Blank or promoted GpuMask entries after rest()"),
            }
        }
        assert!(gpu_mask_count >= 20, "expected many promoted GpuMask entries ({smoothing:?})");
        let sync_snap = Snapshot {
            stamp,
            items: sync_items,
            icons: Vec::new(),
            fills: Vec::new(),
            store: None,
            rebuild: None,
            gpu_coords: FxHashMap::default(),
            apple_pipeline: None,
            fonts: ts.raster.masks.font_hashes.iter().filter_map(|(&id, &hash)| ts.font_state.fonts.blob_by_id(id).map(|blob| (id, (blob, Some(hash))))).collect(),
            earlier: None,
        };
        let sync_bytes = sync_snap.encode();
        let deferred_bytes = ts.mask_snapshot(stamp).encode();
        assert_eq!(
            deferred_bytes, sync_bytes,
            "FORMAT = 2 wire bytes for Item::GpuMask must match synchronous reconstruct_gpu_mask bit-for-bit ({smoothing:?})",
        );
        let decoded = decode(&deferred_bytes, Some(stamp)).expect("deferred snapshot decodes");
        let sync_decoded = decode(&sync_bytes, Some(stamp)).expect("sync snapshot decodes");
        assert_eq!(decoded.len(), sync_decoded.len());
        assert_eq!(decoded.data, sync_decoded.data);
        for key in expected_keys {
            let de = decoded.entries.get(&key).expect("expected StableKey present in decoded snapshot");
            let se = sync_decoded.entries.get(&key).expect("expected StableKey present in sync snapshot");
            assert_eq!((de.w, de.h, de.left, de.top, de.lcd()), (se.w, se.h, se.left, se.top, se.lcd()));
            assert_eq!(&decoded.data[de.range()], &sync_decoded.data[se.range()]);
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn snapshot_encode_stops_reconstructing_gpu_masks_once_budget_is_reached() {
    let ts = promoted_gpu_text_system(
        FontSmoothing::WindfoilChromium,
        "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789",
        15.0,
    );
    let snap = ts.mask_snapshot(93);
    let gpu_total = snap.items.iter().filter(|(_, item)| matches!(item, Item::GpuMask(_))).count();
    assert!(gpu_total >= 20, "expected many promoted GpuMask entries, got {gpu_total}");
    assert!(
        snap.items.iter().all(|(_, item)| matches!(item, Item::GpuMask(m) if m.w > 0 && m.h > 0)),
        "alphanumeric glyphs should all be non-empty GpuMask descriptors",
    );

    let mut small_budget = 0usize;
    for (_, item) in snap.items.iter().take(3) {
        if let Item::GpuMask(m) = item {
            small_budget += ENTRY_BYTES + (m.w as usize) * (m.h as usize);
        }
    }

    let (encoded, reconstructed) = snap.encode_with_budget_counted(small_budget);
    assert_eq!(
        reconstructed, 3,
        "encode must stop reconstructing GpuMask entries once the budget is full",
    );
    assert!(encoded.len() <= MAGIC.len() + 16 + small_budget);
    let decoded = decode(&encoded, Some(93)).expect("budgeted snapshot decodes");
    assert_eq!(decoded.len(), 3);

    // Leaving only ENTRY_BYTES of slack (room for a 0-byte entry, not any non-empty glyph) must
    // still skip every remaining GpuMask before running outline reconstruction.
    let (encoded_slack, reconstructed_slack) = ts
        .mask_snapshot(94)
        .encode_with_budget_counted(small_budget + ENTRY_BYTES);
    assert_eq!(
        reconstructed_slack, 3,
        "non-fitting GpuMask entries must be skipped before reconstruction",
    );
    let decoded_slack = decode(&encoded_slack, Some(94)).expect("slack snapshot decodes");
    assert_eq!(decoded_slack.len(), 3);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn mask_snapshot_defers_gpu_mask_reconstruction_off_ui_thread() {
    let ts = promoted_gpu_text_system(
        FontSmoothing::WindfoilChromium,
        "Deferred off-thread snapshot 456",
        15.0,
    );
    let snap = ts.mask_snapshot(95);
    let gpu_items = snap.items.iter().filter(|(_, item)| matches!(item, Item::GpuMask(_))).count();
    let eager_bytes = snap.items.iter().filter(|(_, item)| matches!(item, Item::Bytes(..))).count();
    assert!(gpu_items >= 10, "promoted GpuMasks must be captured as Item::GpuMask descriptors");
    assert_eq!(
        eager_bytes, 0,
        "mask_snapshot must not eagerly rasterize Residency::GpuMask into Item::Bytes on the calling thread",
    );
    assert!(snap.store.is_none(), "mask_snapshot must not allocate an OutlineStore for GpuMask entries");
    assert!(snap.rebuild.is_none(), "mask_snapshot must not allocate OutlineRebuild when fills is empty");

    let encoded = std::thread::spawn(move || snap.encode())
        .join()
        .expect("mask-cache worker thread");
    let decoded = decode(&encoded, Some(95)).expect("off-thread encoded snapshot decodes");
    assert!(decoded.len() >= gpu_items);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn gpu_mask_scratch_wraps_cleanly_on_overflow_and_matches_full_store() {
    use crate::atlas::fill::Residency;
    use crate::raster::windfoil::{
        GpuMaskScratch, gpu_mask_needs_cg_hint, reconstruct_gpu_mask_with_scratch,
    };

    for (smoothing, size) in [
        (FontSmoothing::WindfoilChromium, 15.0f32),
        (FontSmoothing::Windfoil, 14.0f32),
    ] {
        let ts = promoted_gpu_text_system(
            smoothing,
            "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789!@#$%&*",
            size,
        );
        let entries: Vec<(GlyphKey, crate::atlas::AtlasGlyph)> = ts
            .atlas
            .map
            .iter()
            .filter_map(|(k, r)| match *r {
                Residency::GpuMask(g) if ts.raster.masks.font_hashes.contains_key(&k.font) => Some((*k, g)),
                _ => None,
            })
            .collect();
        assert!(entries.len() >= 40, "expected enough glyphs to force 1-row scratch overflow");

        // Cap scratch to 1 row (1,024 texels) so normal glyphs force multiple in-place wraps
        // (and any single outline exceeding 1 row exercises the one-shot full-capacity fallback).
        let mut scratch = GpuMaskScratch::with_max_rows(1);
        for &(key, g) in &entries {
            let blob = ts.mask_font_blob(key.font).expect("retained font blob");
            let coords: &[i16] = ts
                .raster.outline_coords
                .get(&(key.font, key.index(), key.coords))
                .map_or(&[], |c| c.as_ref());
            let apple_pipeline =
                (key.skew() == 0 && gpu_mask_needs_cg_hint(key.apple())).then(|| ts.apple_pipeline());
            assert!(
                reconstruct_gpu_mask_with_scratch(
                    &mut scratch,
                    &key,
                    u32::from(g.w),
                    u32::from(g.h),
                    g.lcd,
                    blob.as_ref(),
                    coords,
                    apple_pipeline,
                ),
                "reconstruct_gpu_mask_with_scratch must succeed across wrap/fallback ({smoothing:?})",
            );
            let expected = ts
                .reconstruct_gpu_mask(&key, g)
                .expect("full-capacity reconstruct_gpu_mask must succeed");
            assert_eq!(
                scratch.bytes, expected,
                "wrapped/fallback scratch mask bytes must match full-capacity store bit-for-bit ({smoothing:?})",
            );
        }
        assert!(
            scratch.store_generation() >= 1,
            "1-row scratch store must have wrapped at least once ({smoothing:?})",
        );

        // Subsequent glyphs continue reusing the cleanly reset scratch store accurately.
        for &(key, g) in entries.iter().take(5) {
            let blob = ts.mask_font_blob(key.font).expect("retained font blob");
            let coords: &[i16] = ts
                .raster.outline_coords
                .get(&(key.font, key.index(), key.coords))
                .map_or(&[], |c| c.as_ref());
            let apple_pipeline =
                (key.skew() == 0 && gpu_mask_needs_cg_hint(key.apple())).then(|| ts.apple_pipeline());
            assert!(reconstruct_gpu_mask_with_scratch(
                &mut scratch,
                &key,
                u32::from(g.w),
                u32::from(g.h),
                g.lcd,
                blob.as_ref(),
                coords,
                apple_pipeline,
            ));
            let expected = ts.reconstruct_gpu_mask(&key, g).expect("full-capacity reconstruct");
            assert_eq!(scratch.bytes, expected);
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn snapshot_encode_skips_duplicate_and_out_of_range_gpu_masks_before_reconstruction() {
    use crate::atlas::fill::Residency;

    let ts = promoted_gpu_text_system(FontSmoothing::WindfoilChromium, "AB", 15.0);
    let mut entries = ts.atlas.map.iter().filter_map(|(k, r)| match *r {
        Residency::GpuMask(g) if ts.raster.masks.font_hashes.contains_key(&k.font) => Some((
            *k,
            Mask {
                w: u32::from(g.w),
                h: u32::from(g.h),
                left: i32::from(g.left),
                top: i32::from(g.top),
                lcd: g.lcd,
                color: false,
            },
        )),
        _ => None,
    });
    let (k1, m1) = entries.next().expect("first promoted GpuMask");
    let (k2, m2) = entries.next().expect("second promoted GpuMask");
    assert_ne!(k1, k2);

    let snap = Snapshot {
        stamp: 97,
        items: vec![
            (k1, Item::GpuMask(m1)),
            // Duplicate StableKey already in `seen`: must skip before reconstruction.
            (k1, Item::GpuMask(m1)),
            // Out-of-range i16 bearings: must skip before reconstruction and not poison `seen`.
            (k2, Item::GpuMask(Mask { left: i32::from(i16::MAX) + 1, ..m2 })),
            (k2, Item::GpuMask(Mask { top: i32::from(i16::MIN) - 1, ..m2 })),
            // Valid k2 after out-of-range entries: must reconstruct and encode cleanly.
            (k2, Item::GpuMask(m2)),
        ],
        icons: Vec::new(),
        fills: Vec::new(),
        store: None,
        rebuild: None,
        gpu_coords: ts.raster.outline_coords.clone(),
        apple_pipeline: None,
        fonts: ts.raster.masks.font_hashes.iter().filter_map(|(&id, &hash)| ts.font_state.fonts.blob_by_id(id).map(|blob| (id, (blob, Some(hash))))).collect(),
        earlier: None,
    };

    let (encoded, reconstructed) = snap.encode_with_budget_counted(BUDGET);
    assert_eq!(
        reconstructed, 2,
        "duplicate StableKey and out-of-range i16 bearings must skip GpuMask reconstruction",
    );
    let decoded = decode(&encoded, Some(97)).expect("encoded snapshot decodes");
    assert_eq!(decoded.len(), 2);
}

#[test]
fn mask_cache_skips_and_self_heals_poisoned_all_zero_nonempty_masks() {
    use crate::atlas::fill::Residency;

    note_dual_source(true);
    let style = TextStyle::new(14.0, 400.0);
    let layout_sample = |ts: &mut TextSystem, mode: FontSmoothing| {
        ts.atlas.outlines.set_support(outline::Support::MasksOnly);
        let _ = ts.set_respect_user_font_smoothing(false);
        ts.set_font_smoothing(mode);
        let l = ts.layout_rich("Worktree General", &[], style, 1.25, None);
        let mut q = Vec::new();
        ts.begin_frame();
        ts.glyphs_for_layout(&l, 1.25, [0.0, 0.0], true, &mut q);
        assert!(!q.is_empty());
        for (page, fills) in ts.atlas.take_cpu_fills() {
            for f in fills {
                let mut bytes = Vec::new();
                outline::fill_mask(&ts.atlas.outlines, &f.fill, [f.rect[0], f.rect[1]], f.rect[2], f.rect[3], &mut bytes);
                ts.atlas.write_cpu_fill(page, f.rect, &bytes);
            }
        }
    };
    // 1. mask_snapshot skips all-zero non-empty masks (both grayscale and real LCD) while keeping siblings.
    for (mode, expect_lcd) in [(FontSmoothing::WindfoilChromium, false), (FontSmoothing::WindfoilRgb, true)] {
        let mut ts = TextSystem::default();
        layout_sample(&mut ts, mode);
        let (poison_key, g) = ts.atlas.map.iter().find_map(|(&k, r)| match *r {
            Residency::Uploaded(g) if g.w > 0 && g.h > 0 && g.page == 0 => Some((k, g)),
            _ => None,
        }).expect("uploaded non-empty glyph");
        assert_eq!(g.lcd, expect_lcd, "mode {mode:?} must exercise expected LCD flag");
        for row in 0..u32::from(g.h) {
            let start = (u32::from(g.y) + row) as usize * ATLAS_SIZE as usize + usize::from(g.x);
            ts.atlas.data[start..start + usize::from(g.w)].fill(0);
        }
        let poison_stable = StableKey::of(&poison_key, ts.raster.masks.font_hashes[&poison_key.font]);
        let decoded = decode(&ts.mask_snapshot(101).encode(), Some(101)).expect("healed cache");
        assert!(!decoded.entries.contains_key(&poison_stable) && !decoded.is_empty());
    }
    // 2. decode strips poisoned alpha + LCD entries from raw persisted bytes, keeping valid siblings.
    let (mut table, mut data) = (Vec::new(), Vec::new());
    let mk = |g: u32| StableKey::of(&GlyphKey::new(1, 0, g, 14.0f32.to_bits(), 0, 0, 0, 0, 1, 0, false), 1);
    let (k_alpha, k_lcd, k_good) = (mk(65), mk(66), mk(67));
    for (k, w, h, lcd, bytes) in [(k_alpha, 8u32, 10u32, false, vec![0u8; 80]), (k_lcd, 18, 10, true, vec![0u8; 180]), (k_good, 6, 4, false, vec![42u8; 24])] {
        k.put(&mut table);
        for v in [w | (u32::from(lcd) << 31), h, 0u32, 10u32] { table.extend_from_slice(&v.to_le_bytes()); }
        data.extend_from_slice(&bytes);
    }
    let decoded = decode(&cache_bytes(102, 3, &table, &data), Some(102)).expect("decode succeeds");
    assert_eq!(decoded.len(), 1);
    assert!(decoded.entries.contains_key(&k_good));
    // 3. cached_mask rejects in-memory all-zero entries so a fresh TextSystem re-rasterizes ink.
    let mut seed = TextSystem::default();
    layout_sample(&mut seed, FontSmoothing::WindfoilChromium);
    let mut poisoned = decode(&seed.mask_snapshot(103).encode(), Some(103)).expect("seed cache");
    let victim = *poisoned.entries.values().find(|e| e.w > 0 && e.h > 0).expect("non-empty");
    poisoned.data[victim.range()].fill(0);
    let mut fresh = TextSystem::default();
    fresh.raster.masks.offered = Some(Arc::new(poisoned));
    layout_sample(&mut fresh, FontSmoothing::WindfoilChromium);
    for r in fresh.atlas.map.values() {
        if let Residency::Uploaded(g) = *r && g.w > 0 && g.h > 0 {
            let bytes = fresh.atlas.copy_mask_bytes(usize::from(g.page), u32::from(g.x), u32::from(g.y), u32::from(g.w), u32::from(g.h)).expect("bytes");
            assert!(bytes.iter().any(|&b| b > 0), "poisoned cached glyph must re-rasterize with ink");
        }
    }
}


#[test]
fn replaced_font_blob_stays_resolvable_until_atlas_reset() {
    use crate::fonts::blob::FontBlob;
    use crate::fonts::default_fonts::DEFAULT_FONTS;

    let mut ts = TextSystem::with_config(
        FontConfig::new()
            .with_font(DEFAULT_FONTS[0].to_vec())
            .families("Inter", "Inter")
            .system_fonts(false),
    );
    ts.set_font_smoothing(FontSmoothing::WindfoilChromium);
    ts.atlas.outlines.set_support(outline::Support::Drawn);

    let style = TextStyle::new(15.0, 400.0);
    let layout = ts.layout_rich("Replaced font check", &[], style, 1.0, None);
    let mut quads = Vec::new();
    ts.glyphs_for_layout(&layout, 1.0, [0.0, 0.0], true, &mut quads);
    assert!(!quads.is_empty());

    let old_id = *ts
        .raster.masks
        .font_hashes
        .keys()
        .next()
        .expect("live Windfoil glyph recorded font_id");
    assert!(ts.font_state.fonts.blob_by_id(old_id).is_some());
    assert!(ts.mask_font_blob(old_id).is_some());

    // Replace the registered Inter Regular face with a fresh FontBlob (same family/weight/style,
    // new monotonic blob id), mirroring `add_font` replacement.
    let replacement = FontBlob::from_vec(DEFAULT_FONTS[0].to_vec());
    let new_id = replacement.id();
    assert_ne!(new_id, old_id);
    let replaced = crate::fonts::face_weights::replace_blob_with(
        &mut ts.font_state.fonts,
        &mut ts.font_state.family_aliases,
        replacement,
        &[],
    );
    assert!(!replaced.is_empty());

    // While live atlas masks still reference `old_id`, `blob_by_id` / `mask_font_blob` must
    // keep resolving `old_id` (even across `trim_masks`).
    assert_eq!(ts.font_state.fonts.blob_by_id(old_id).map(|b| b.id()), Some(old_id));
    assert_eq!(ts.mask_font_blob(old_id).map(|b| b.id()), Some(old_id));
    ts.trim_masks(true);
    assert_eq!(ts.font_state.fonts.blob_by_id(old_id).map(|b| b.id()), Some(old_id));

    // Once the atlas resets (`release_masks`), retired blobs are pruned cleanly while the new blob remains.
    ts.release_masks();
    assert!(ts.font_state.fonts.blob_by_id(old_id).is_none());
    assert!(ts.mask_font_blob(old_id).is_none());
    assert_eq!(ts.font_state.fonts.blob_by_id(new_id).map(|b| b.id()), Some(new_id));
}