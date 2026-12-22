//! Differential and invariant tests for per-page GPU outline key indexing, O(1) `GpuMask` and
//! pending-fill counters, and `CPU_FLUSH_SCRATCH` rest/trim epoch hooks.

use std::collections::hash_map::Entry;

use super::*;
use fill::{COVERAGE_LCD_BGR, Fill, ResidencyEffect, ResidencyEvent};

struct Rng(u64);

impl Rng {
    fn below(&mut self, bound: usize) -> usize {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) as usize) % bound
    }
}

fn glyph_key(id: u32) -> GlyphKey {
    GlyphKey::new(19, 0, id, 16f32.to_bits(), 0, 0, 0, 0, 0, 0, false)
}

fn make_fill(record: u32, coverage: u32) -> Fill {
    Fill { record, hint: 0, scale: 1.0, radius: 0.0, pen: [0.0; 2], coverage }
}

fn backed_outlines() -> crate::outline::OutlineStore {
    crate::outline::OutlineStore::from_texels(vec![[0u32; 4]; 4])
}

fn map_snapshot(map: &GlyphMap<Residency>) -> Vec<(u32, u8, [u16; 5], u32, u32)> {
    let mut rows: Vec<_> = map
        .iter()
        .map(|(k, r)| match *r {
            Residency::Blank => (k.glyph(), 0u8, [0u16; 5], 0u32, 0u32),
            Residency::Uploaded(g) => (k.glyph(), 1, [u16::from(g.page), g.x, g.y, g.w, g.h], 0, 0),
            Residency::Pending(g, f) => (k.glyph(), 2, [u16::from(g.page), g.x, g.y, g.w, g.h], f.record, f.coverage),
            Residency::Filled(g, f) => (k.glyph(), 3, [u16::from(g.page), g.x, g.y, g.w, g.h], f.record, f.coverage),
            Residency::GpuMask(g) => (k.glyph(), 4, [u16::from(g.page), g.x, g.y, g.w, g.h], 0, 0),
        })
        .collect();
    rows.sort_unstable();
    rows
}

fn fills_snapshot(fills: &[Vec<GlyphKey>]) -> Vec<(usize, Vec<u32>)> {
    fills
        .iter()
        .enumerate()
        .filter(|(_, q)| !q.is_empty())
        .map(|(p, q)| {
            let mut ids: Vec<u32> = q.iter().map(|k| k.glyph()).collect();
            ids.sort_unstable();
            (p, ids)
        })
        .collect()
}

fn assert_index_matches_map(atlas: &Atlas, ctx: &str) {
    let (mut gpu_only, mut gpu_masks, mut pending) = ([0u32; MAX_OVERFLOW_PAGES], [0u32; MAX_OVERFLOW_PAGES], 0u32);
    let mut expected: [Vec<u32>; MAX_OVERFLOW_PAGES] = std::array::from_fn(|_| Vec::new());
    for (&k, &r) in &atlas.map {
        let (Residency::Pending(g, _) | Residency::Filled(g, _) | Residency::GpuMask(g)) = r else { continue };
        let p = usize::from(g.page);
        gpu_only[p] += 1;
        if matches!(r, Residency::Pending(..)) { pending += 1; }
        if matches!(r, Residency::GpuMask(_)) { gpu_masks[p] += 1; }
        expected[p].push(k.glyph());
    }
    assert!(atlas.gpu_keys.len() <= atlas.page_count(), "{ctx}: gpu_keys len");
    assert_eq!(atlas.gpu_only_counts, gpu_only, "{ctx}: gpu_only_counts");
    assert_eq!(atlas.gpu_mask_counts, gpu_masks, "{ctx}: gpu_mask_counts");
    assert_eq!(atlas.pending_fill_total, pending, "{ctx}: pending_fill_total");
    assert_eq!(atlas.outline_fills, gpu_only.iter().any(|&c| c > 0), "{ctx}: outline_fills");
    assert_eq!(atlas.has_gpu_masks(), gpu_masks.iter().any(|&c| c > 0), "{ctx}: has_gpu_masks");
    let total_gpu: usize = expected.iter().map(Vec::len).sum();
    assert_eq!(atlas.gpu_key_index.len(), total_gpu, "{ctx}: gpu_key_index len");
    for p in 0..=MAX_OVERFLOW_PAGES {
        assert_eq!(atlas.has_gpu_masks_on_page(p), p < MAX_OVERFLOW_PAGES && gpu_masks[p] > 0, "{ctx}: p{p}");
        if p < MAX_OVERFLOW_PAGES {
            expected[p].sort_unstable();
            let actual = match atlas.gpu_keys.get(p) { Some(v) => v.as_slice(), None => &[] };
            assert_eq!(actual.len(), expected[p].len(), "{ctx}: gpu_keys[{p}] cardinality");
            let mut ids: Vec<u32> = actual.iter().map(|k| k.glyph()).collect();
            ids.sort_unstable();
            assert_eq!(ids, expected[p], "{ctx}: gpu_keys[{p}] exact set");
            for (idx, &k) in actual.iter().enumerate() {
                assert_eq!(atlas.gpu_key_index.get(&k).copied(), Some(idx as u32), "{ctx}: index p{p}[{idx}]");
            }
        }
    }
}

fn ref_push_fill(fills: &mut Vec<Vec<GlyphKey>>, page: usize, key: GlyphKey) {
    if fills.len() <= page { fills.resize_with(page + 1, Vec::new); }
    fills[page].push(key);
}

fn ref_evict_pending(map: &mut GlyphMap<Residency>, evicted: &[GlyphKey]) {
    for &key in evicted {
        if let Entry::Occupied(occ) = map.entry(key) && matches!(occ.get(), Residency::Pending(..)) {
            occ.remove();
        }
    }
}

fn ref_sync_evicted(
    before: [u64; MAX_OVERFLOW_PAGES],
    after: [u64; MAX_OVERFLOW_PAGES],
    map: &mut GlyphMap<Residency>,
    fills: &mut [Vec<GlyphKey>],
) {
    for p in 0..MAX_OVERFLOW_PAGES {
        if before[p] != 0 && before[p] != after[p] {
            map.retain(|_, v| v.mask().is_none_or(|g| usize::from(g.page) != p));
            if let Some(q) = fills.get_mut(p) { q.clear(); }
        }
    }
}

fn ref_flush_cpu_only(outlines: &crate::outline::OutlineStore, map: &mut GlyphMap<Residency>, fills: &mut [Vec<GlyphKey>]) {
    if !fills.iter().any(|q| !q.is_empty()) { return; }
    let mut evicted = Vec::new();
    for (page, keys) in fills.iter_mut().enumerate() {
        keys.retain(|&key| {
            let Some(entry) = map.get_mut(&key) else { return true };
            if let Residency::Pending(g, fill) = *entry && usize::from(g.page) == page && fill.is_lcd_bgr() {
                if !outlines.has_cpu_record(fill.record, fill.hint) { evicted.push(key); }
                else { for _ in entry.step(ResidencyEvent::FilledOnCpu) {} }
                false
            } else { true }
        });
    }
    ref_evict_pending(map, &evicted);
}

fn ref_take_fills_as(
    outlines: &crate::outline::OutlineStore,
    map: &mut GlyphMap<Residency>,
    fills: &mut Vec<Vec<GlyphKey>>,
    ran: ResidencyEvent,
) {
    if !fills.iter().any(|q| !q.is_empty()) { return; }
    let cpu_only = matches!(ran, ResidencyEvent::FilledOnCpu);
    let (mut deferred, mut evicted) = (Vec::new(), Vec::new());
    for (page, keys) in fills.iter_mut().enumerate() {
        for key in keys.drain(..) {
            let Some(entry) = map.get_mut(&key) else { continue };
            if let Residency::Pending(g, fill) = *entry && usize::from(g.page) == page {
                if cpu_only && !outlines.has_cpu_record(fill.record, fill.hint) {
                    if fill.is_lcd_bgr() { evicted.push(key); } else { deferred.push((page, key)); }
                    continue;
                }
                if !cpu_only && fill.is_lcd_bgr() { evicted.push(key); continue; }
                for _ in entry.step(ran) {}
            }
        }
    }
    ref_evict_pending(map, &evicted);
    for (page, key) in deferred { ref_push_fill(fills, page, key); }
}

#[test]
fn randomized_residency_index_matches_full_map_reference() {
    let pixels = vec![7u8; 12 * 12];
    for seed in [1u64, 0x9E37_79B9_7F4A_7C15, 0xD1B5_4A32_D192_ED03, 42] {
        let mut rng = Rng(seed);
        let mut atlas = Atlas::new();
        atlas.set_backing(AtlasBacking::Gpu);
        atlas.outlines = backed_outlines();
        let (mut ref_map, mut ref_fills): (GlyphMap<Residency>, Vec<Vec<GlyphKey>>) = (GlyphMap::default(), Vec::new());
        for step in 0..400usize {
            let (op, key, before) = (rng.below(16), glyph_key(rng.below(20) as u32), atlas.page_gens());
            match op {
                0..=3 => {
                    let bgr = rng.below(5) == 0;
                    let (w, h) = if !bgr && rng.below(6) == 0 { (1800, 1200) } else { (12, 12) };
                    let fill = make_fill(if rng.below(4) == 0 { 99 } else { 1 }, if bgr { COVERAGE_LCD_BGR } else { 0 });
                    let placed = atlas.reserve(key, w, h, 0, 0, fill);
                    ref_sync_evicted(before, atlas.page_gens(), &mut ref_map, &mut ref_fills);
                    if let Some(g) = placed {
                        ref_map.insert(key, Residency::Pending(g, fill));
                        ref_push_fill(&mut ref_fills, usize::from(g.page), key);
                    }
                }
                4 => {
                    let next = if rng.below(3) == 0 {
                        Some(Residency::Blank)
                    } else {
                        let placed = atlas.put(12, 12, &pixels, 0, 0);
                        ref_sync_evicted(before, atlas.page_gens(), &mut ref_map, &mut ref_fills);
                        placed.map(Residency::Uploaded)
                    };
                    if let Some(res) = next {
                        if let Some(prev) = atlas.map.insert(key, res) { atlas.untrack_gpu_residency(key, prev); }
                        ref_map.insert(key, res);
                    }
                }
                5 => {
                    ref_flush_cpu_only(&atlas.outlines, &mut ref_map, &mut ref_fills);
                    ref_take_fills_as(&atlas.outlines, &mut ref_map, &mut ref_fills, ResidencyEvent::FillRan);
                    assert!(atlas.take_fills().len() <= MAX_OVERFLOW_PAGES);
                }
                6 => {
                    ref_take_fills_as(&atlas.outlines, &mut ref_map, &mut ref_fills, ResidencyEvent::FilledOnCpu);
                    assert!(atlas.take_cpu_fills().len() <= MAX_OVERFLOW_PAGES);
                }
                7 => {
                    ref_flush_cpu_only(&atlas.outlines, &mut ref_map, &mut ref_fills);
                    assert!(!atlas.flush_cpu_only_fills() || !atlas.map.is_empty());
                }
                8..=9 => {
                    let page = rng.below(MAX_OVERFLOW_PAGES.min(4) + 1);
                    let rows = match rng.below(3) {
                        0 => (0, ATLAS_SIZE),
                        1 => { let y = rng.below(ATLAS_SIZE as usize) as u32; (y, (y + 16).min(ATLAS_SIZE)) }
                        _ => (ATLAS_SIZE - 4, ATLAS_SIZE),
                    };
                    let ev = ResidencyEvent::RowsUploaded { page: page as u16, rows };
                    let mut evicted = Vec::new();
                    for (&k, entry) in ref_map.iter_mut() {
                        for eff in entry.step(ev) {
                            match eff {
                                ResidencyEffect::Queue => ref_push_fill(&mut ref_fills, page, k),
                                ResidencyEffect::Evict => evicted.push(k),
                            }
                        }
                    }
                    for k in evicted { ref_map.remove(&k); }
                    atlas.rows_uploaded(page, rows);
                }
                10 => {
                    let ok = !ref_fills.iter().any(|q| !q.is_empty())
                        && !ref_map.values().any(|r| matches!(r, Residency::Pending(..)));
                    if ok {
                        for entry in ref_map.values_mut() {
                            if let Residency::Filled(g, _) = *entry { *entry = Residency::GpuMask(g); }
                        }
                    }
                    assert_eq!(atlas.promote_settled_outlines(), ok);
                }
                11 => {
                    let mut evicted = Vec::new();
                    for (&k, entry) in ref_map.iter_mut() {
                        match *entry {
                            Residency::Filled(g, f) => {
                                *entry = Residency::Pending(g, f);
                                ref_push_fill(&mut ref_fills, usize::from(g.page), k);
                            }
                            Residency::GpuMask(_) => evicted.push(k),
                            Residency::Blank | Residency::Uploaded(_) | Residency::Pending(..) => {}
                        }
                    }
                    for k in evicted { ref_map.remove(&k); }
                    atlas.refill_gpu_masks();
                }
                12 => {
                    let page = rng.below(MAX_OVERFLOW_PAGES.min(4) + 1);
                    ref_map.retain(|_, v| v.mask().is_none_or(|g| usize::from(g.page) != page));
                    if let Some(q) = ref_fills.get_mut(page) { q.clear(); }
                    atlas.evict_page(page);
                }
                13 => { ref_map.retain(|_, e| !e.uses_outline_record()); ref_fills.clear(); atlas.forget_outline_records(); }
                14 => { ref_map.retain(|_, e| !e.outline_filled()); ref_fills.clear(); atlas.forget_outline_masks(); }
                _ => match rng.below(4) {
                    0 => {
                        atlas.release_masks_keeping_backing();
                        ref_map.clear();
                        ref_fills.clear();
                        assert_eq!(atlas.gpu_keys.capacity(), 0);
                        assert_eq!(atlas.gpu_key_index.capacity(), 0);
                    }
                    1 => { atlas.begin_frame(0); ref_sync_evicted(before, atlas.page_gens(), &mut ref_map, &mut ref_fills); }
                    2 => {
                        let reclaimed = atlas.reclaim_idle_pages();
                        ref_sync_evicted(before, atlas.page_gens(), &mut ref_map, &mut ref_fills);
                        assert!(reclaimed || atlas.page_count() >= 1);
                    }
                    _ => { atlas.trim_unused(); atlas.outlines = backed_outlines(); }
                },
            }
            let ctx = format!("seed={seed} step={step} op={op}");
            assert_index_matches_map(&atlas, &ctx);
            assert_eq!(map_snapshot(&atlas.map), map_snapshot(&ref_map), "{ctx}: map");
            assert_eq!(fills_snapshot(&atlas.fills), fills_snapshot(&ref_fills), "{ctx}: fills");
        }
    }
}

#[test]
fn duplicates_cross_page_overwrites_and_flush_all_keep_index_exact() {
    let mut atlas = Atlas::new();
    atlas.set_backing(AtlasBacking::Gpu);
    atlas.outlines = backed_outlines();
    let (anchor, ca, cb) = (glyph_key(1), glyph_key(2), glyph_key(5));
    assert!(atlas.reserve(anchor, 12, 12, 0, 0, make_fill(1, 0)).is_some());
    assert_eq!(atlas.take_fills().len(), 1);
    for _ in 0..20 {
        assert!(atlas.reserve(ca, 12, 12, 0, 0, make_fill(1, 0)).is_some());
        assert!(atlas.reserve(ca, 12, 12, 0, 0, make_fill(1, 0)).is_some());
        assert!(atlas.reserve(cb, 12, 12, 0, 0, make_fill(1, 0)).is_some());
        assert_eq!(atlas.pending_fill_total, 2);
        assert!(atlas.flush_all_fills_on_cpu());
    }
    assert_eq!(atlas.gpu_keys[0], [anchor]);
    assert!(atlas.reserve(ca, 12, 12, 0, 0, make_fill(1, 0)).is_some());
    assert!(atlas.reserve(cb, 12, 12, 0, 0, make_fill(1, 0)).is_some());
    assert_eq!(atlas.take_fills().len(), 1);
    assert!(atlas.promote_settled_outlines());
    assert_eq!(atlas.gpu_mask_counts[0], 3);
    atlas.rows_uploaded(0, (0, ATLAS_SIZE));
    assert_index_matches_map(&atlas, "after duplicate eviction");
    assert!(!atlas.has_gpu_masks());

    atlas.evict_page(0);
    let k = glyph_key(3);
    assert!(atlas.reserve(k, 12, 12, 0, 0, make_fill(1, 0)).is_some());
    assert_eq!(atlas.reserve(glyph_key(4), 2040, 2025, 0, 0, make_fill(1, 0)).expect("blk").page, 0);
    assert_eq!(atlas.reserve(k, 12, 12, 0, 0, make_fill(1, 0)).expect("page 1").page, 1);
    assert_index_matches_map(&atlas, "after cross-page overwrite");
    atlas.fills.clear();
    assert!(!atlas.promote_settled_outlines());
    atlas.evict_page(0);
    assert_eq!(atlas.gpu_keys[0].capacity(), 0);
    atlas.forget_outline_records();
    atlas.trim_unused();
    assert_eq!(atlas.gpu_keys.capacity(), 0);
    assert_eq!(atlas.gpu_key_index.capacity(), 0);
    assert_index_matches_map(&atlas, "after trim");
    // A, B, A re-reserve keeps [A, B]; selective CPU materialization of A leaves exact [B].
    atlas.evict_page(0);
    let (ka, kb) = (glyph_key(10), glyph_key(11));
    assert!(atlas.reserve(ka, 12, 12, 0, 0, make_fill(1, 0)).is_some());
    assert!(atlas.reserve(kb, 12, 12, 0, 0, make_fill(1, 0)).is_some());
    assert!(atlas.reserve(ka, 12, 12, 0, 0, make_fill(1, 0)).is_some());
    assert_eq!(atlas.gpu_keys[0], [ka, kb]);
    let ga = atlas.map.get(&ka).and_then(Residency::mask).expect("ka");
    let prev = atlas.map.insert(ka, Residency::Uploaded(ga)).expect("prev ka");
    atlas.untrack_gpu_residency(ka, prev);
    assert_eq!(atlas.gpu_keys[0], [kb]);
    assert!(!atlas.gpu_key_index.contains_key(&ka));
    assert_index_matches_map(&atlas, "after A,B,A and selective materialize");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn cpu_flush_scratch_rest_trim_epoch_and_reentrancy() {
    use fill::cpu_flush::{
        CPU_FLUSH_SCRATCH, CpuFlushScratch, SOFT_FILL_FLOOR, SOFT_GROUP_FLOOR, ScratchGuard, trim_scratch,
    };
    use rune_core::rest_hooks::{run_thread_rest_hooks, run_thread_trim_hooks};

    std::thread::spawn(|| {
        let parked = || CPU_FLUSH_SCRATCH.with_borrow(|s| s.as_ref().map_or(0, CpuFlushScratch::retained_bytes));
        assert_eq!(parked(), 0);
        let mut a = ScratchGuard::take();
        a.scratch.pages.reserve(4096);
        let a_bytes = a.scratch.retained_bytes();
        run_thread_rest_hooks();
        let mut b = ScratchGuard::take();
        b.scratch.pages.reserve(64);
        let b_bytes = b.scratch.retained_bytes();
        assert!(a_bytes > b_bytes && b_bytes > 0);
        drop(a);
        assert_eq!(parked(), 0);
        drop(b);
        assert_eq!(parked(), b_bytes);

        let mut c = ScratchGuard::take();
        c.scratch.pages.reserve(8192);
        run_thread_rest_hooks();
        let mut d = ScratchGuard::take();
        d.scratch.pages.reserve(64);
        let d_bytes = d.scratch.retained_bytes();
        drop(d);
        drop(c);
        assert_eq!(parked(), d_bytes);

        let mut e = ScratchGuard::take();
        e.scratch.pages.reserve(4096);
        run_thread_trim_hooks();
        drop(e);
        assert_eq!(parked(), 0);

        let mut f = ScratchGuard::take();
        f.scratch.pages.reserve(4096);
        f.scratch.queued.reserve(4096);
        f.scratch.evicted.reserve(4096);
        drop(f);
        run_thread_trim_hooks();
        CPU_FLUSH_SCRATCH.with_borrow(|slot| {
            if let Some(s) = slot.as_ref() {
                assert!(s.pages.capacity() <= SOFT_FILL_FLOOR);
                assert!(s.queued.capacity() <= SOFT_FILL_FLOOR);
                assert!(s.evicted.capacity() <= SOFT_GROUP_FLOOR);
            }
        });
        run_thread_rest_hooks();
        assert_eq!(parked(), 0);

        let mut g = ScratchGuard::take();
        g.scratch.pages.reserve(256);
        let g_bytes = g.scratch.retained_bytes();
        CPU_FLUSH_SCRATCH.with_borrow_mut(|_held| {
            let mut h = ScratchGuard::take();
            h.scratch.pages.reserve(256);
            drop(h);
        });
        drop(g);
        assert_eq!(parked(), g_bytes);
        trim_scratch(true);
        assert_eq!(parked(), 0);
    })
    .join()
    .expect("scratch lifecycle thread");
}

#[cfg(all(panic = "unwind", not(target_arch = "wasm32")))]
#[test]
fn cpu_flush_scratch_discards_on_unwind() {
    use fill::cpu_flush::{CPU_FLUSH_SCRATCH, CpuFlushScratch, ScratchGuard, trim_scratch};

    std::thread::spawn(|| {
        let parked = || CPU_FLUSH_SCRATCH.with_borrow(|s| s.as_ref().map_or(0, CpuFlushScratch::retained_bytes));
        let mut warm = ScratchGuard::take();
        warm.scratch.pages.reserve(256);
        drop(warm);
        let res = std::panic::catch_unwind(|| {
            let mut guard = ScratchGuard::take();
            guard.scratch.pages.reserve(4096);
            panic!("intentional unwind");
        });
        assert!(res.is_err());
        assert_eq!(parked(), 0);
        assert!(CPU_FLUSH_SCRATCH.with_borrow(Option::is_none));
        let mut after = ScratchGuard::take();
        after.scratch.pages.reserve(128);
        let bytes = after.scratch.retained_bytes();
        drop(after);
        assert_eq!(parked(), bytes);
        trim_scratch(true);
    })
    .join()
    .expect("scratch unwind thread");
}
