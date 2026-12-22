//! Unit tests for pooled `TextQuads::evict_order_scratch` reuse and chunked partial-selection
//! LRU eviction parity in [`TextQuads::evict_lru_to`].

#![forbid(unsafe_code)]

use std::collections::BTreeSet;

use rune_motion::NodeId;

use super::super::{GlideKey, IDLE_TEXT_QUAD_BYTES, QuadMeta, Slot, TextQuads};
use crate::render::{Instance, KIND_GLYPH};
use crate::text::LayoutId;

fn next_u64(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

fn slot_key(slot: Slot) -> (u64, u32, u8) {
    (slot.node.0, slot.piece, slot.phase)
}

fn sample_glyph(x: f32) -> Instance {
    Instance {
        rect: [x, 10.0, 8.0, 12.0],
        radii: [0.0; 4],
        fill: [1.0; 4],
        border: [0.0; 4],
        params: [0.0, KIND_GLYPH, 0.0, 1.0],
        uv: [0.0; 4],
        clip: [0.0, 0.0, 400.0, 400.0],
        fade: [0; 4],
    }
}

fn sample_meta(key: u64) -> QuadMeta {
    QuadMeta {
        key,
        origin: [0.0, 10.0],
        cull: [8.0, 22.0, 0.0, 10.0],
        bounds: [0.0, 10.0, 8.0, 22.0],
        margin: 40.0,
        lead: [0.0, 0.0],
        min_half_dist: [0.0, 0.0],
        dyadic_pens: [true, true],
        ltr_unindented: true,
    }
}

fn populate_small(tq: &mut TextQuads, start_id: u64, count: usize, glyphs: &[Instance]) {
    let meta = sample_meta(1);
    let pages = [(0u16, 2u32)];
    for offset in 0..count {
        tq.insert(NodeId(start_id + offset as u64), 0, LayoutId::default(), meta, true, &glyphs[..2], &pages);
    }
}

fn assert_gauge_parity(tq: &TextQuads, label: &str) {
    if procwatch::gauges_enabled() {
        assert_eq!(tq.gauge_bytes(), tq.retained_bytes(), "{label}");
    }
}

#[test]
fn partial_selection_matches_full_sort_reference() {
    let glyph_pool: Vec<Instance> = (0usize..16).map(|i| sample_glyph(i as f32 * 8.0)).collect();
    let meta = sample_meta(7);
    let mut rng = 0xD1B5_4A32_D192_ED03u64;

    for n in [0usize, 1, 7, 32, 33, 256, 257, 1024] {
        for mode in 0u8..9 {
            let mut tq = TextQuads::new();
            tq.set_limits(usize::MAX, usize::MAX);
            for i in 0..n {
                let cnt = (next_u64(&mut rng) % 16) as usize;
                let glide = GlideKey { phase: u8::from(i % 4 == 3), carry: [0, 0] };
                let page_arr = [(0u16, cnt as u32)];
                let pages = &page_arr[..usize::from(cnt > 0)];
                tq.insert_glided(NodeId(i as u64 + 1), i % 3, glide, LayoutId::default(), meta, true, &glyph_pool[..cnt], pages);
            }

            // Assign strictly distinct, shuffled stamps so ordering is independent of insertion
            // order while preserving the unique monotonic-stamp invariant.
            let mut stamps: Vec<u64> = (1u64..=(n as u64)).map(|v| v * 3 + 1).collect();
            for i in (1..stamps.len()).rev() {
                let j = (next_u64(&mut rng) as usize) % (i + 1);
                stamps.swap(i, j);
            }
            for (idx, entry) in tq.entries.values_mut().enumerate() {
                entry.stamp = stamps[idx];
            }
            tq.stamp = (n as u64 + 1) * 3;

            let total_bytes = tq.bytes();
            let seed = next_u64(&mut rng);
            let is_eligible = |slot: Slot| match mode {
                7 => false,
                8 => (slot.node.0.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ seed) & 1 == 0,
                _ => true,
            };
            let oldest = stamps.iter().copied().min().unwrap_or(u64::MAX);
            let picked = if stamps.is_empty() { u64::MAX } else { stamps[(next_u64(&mut rng) as usize) % stamps.len()] };
            let r_e = (next_u64(&mut rng) as usize) % (n + 2);
            let r_b = (next_u64(&mut rng) as usize) % (total_bytes + 1);
            let (max_entries, max_bytes, keep_stamp) = match mode {
                0 => ((next_u64(&mut rng) as usize) % (n + 1), usize::MAX, u64::MAX),
                1 => (usize::MAX, r_b, u64::MAX),
                2 => (r_e, r_b, u64::MAX),
                3 => (r_e, r_b, oldest),
                4 => (r_e, r_b, picked),
                5 => (usize::MAX, 0, u64::MAX),
                6 => (0, 0, picked),
                7 => (0, 0, u64::MAX),
                _ => (r_e, r_b, if next_u64(&mut rng).is_multiple_of(2) { u64::MAX } else { picked }),
            };
            let stash = mode.is_multiple_of(2);

            let snapshot: Vec<(u64, Slot, usize, bool)> =
                tq.entries.iter().map(|(&slot, e)| (e.stamp, slot, e.heap_bytes(), is_eligible(slot))).collect();
            let mut expected_bytes = total_bytes;
            let mut expected_alive: BTreeSet<(u64, u32, u8)> =
                snapshot.iter().map(|&(_, slot, _, _)| slot_key(slot)).collect();
            let mut expected_glide = snapshot.iter().filter(|&&(_, slot, _, _)| slot.phase != 0).count();
            if expected_alive.len() > max_entries || expected_bytes > max_bytes {
                let mut order: Vec<(u64, Slot, usize)> = snapshot
                    .iter()
                    .copied()
                    .filter(|&(_, _, _, ok)| ok)
                    .map(|(st, slot, cost, _)| (st, slot, cost))
                    .collect();
                order.sort_unstable_by_key(|&(st, _, _)| st);
                for (st, slot, cost) in order {
                    if expected_alive.len() <= max_entries && expected_bytes <= max_bytes {
                        break;
                    }
                    if st != keep_stamp && expected_alive.remove(&slot_key(slot)) {
                        expected_bytes -= cost;
                        if slot.phase != 0 {
                            expected_glide -= 1;
                        }
                    }
                }
            }

            tq.evict_lru_to(max_entries, max_bytes, keep_stamp, stash, |slot, _| is_eligible(slot));

            let actual_alive: BTreeSet<(u64, u32, u8)> = tq.entries.keys().copied().map(slot_key).collect();
            assert_eq!(actual_alive, expected_alive, "n={n} mode={mode}");
            assert_eq!(tq.len(), expected_alive.len(), "n={n} mode={mode}");
            assert_eq!(tq.bytes(), expected_bytes, "n={n} mode={mode}");
            assert_eq!(tq.glide_len(), expected_glide, "n={n} mode={mode}");
            if !stash {
                assert_eq!(tq.spare_pool_len(), 0, "n={n} mode={mode}");
            }
            assert!(tq.evict_order_scratch.is_empty(), "n={n} mode={mode}");
            tq.sync_gauge();
            assert_gauge_parity(&tq, "post-evict_lru_to");
        }
    }
}

#[test]
fn evict_order_scratch_reuses_shrinks_clears_and_tracks_retained_bytes() {
    let small: Vec<Instance> = (0usize..4).map(|i| sample_glyph(i as f32 * 8.0)).collect();
    let mut tq = TextQuads::new();
    tq.set_limits(usize::MAX, usize::MAX);
    populate_small(&mut tq, 1, 80, &small);

    // First eviction populates `evict_order_scratch`; subsequent smaller evictions reuse it in place.
    tq.set_limits(64, usize::MAX);
    assert_eq!(tq.len(), 48);
    let ptr0 = tq.evict_order_scratch.as_ptr().addr();
    let cap0 = tq.evict_order_scratch.capacity();
    assert!(cap0 >= 80 && tq.evict_order_scratch.is_empty());
    assert_gauge_parity(&tq, "after initial evict");

    populate_small(&mut tq, 100, 17, &small);
    assert_eq!(tq.len(), 48);
    assert_eq!((tq.evict_order_scratch.as_ptr().addr(), tq.evict_order_scratch.capacity()), (ptr0, cap0));
    assert!(tq.evict_order_scratch.is_empty());
    assert_gauge_parity(&tq, "after repeat evict");

    // Empty-eligible exit path restores the pooled buffer without dropping it.
    tq.evict_lru_to(0, 0, u64::MAX, false, |_, _| false);
    assert_eq!((tq.evict_order_scratch.as_ptr().addr(), tq.evict_order_scratch.capacity()), (ptr0, cap0));

    // `retained_bytes()` includes exact `evict_order_scratch` capacity in bytes.
    let with_scratch = tq.retained_bytes();
    let scratch_bytes = cap0 * size_of::<(u64, Slot)>();
    assert!(scratch_bytes > 0);
    tq.evict_order_scratch = Vec::new();
    assert_eq!(with_scratch - tq.retained_bytes(), scratch_bytes);
    tq.sync_gauge();
    assert_gauge_parity(&tq, "after manual scratch drop");

    // Active `trim_unused` reuses warm scratch within budget across repeated soft-cap trims.
    let big = vec![sample_glyph(0.0); 1024];
    let meta = sample_meta(9);
    let mut trim_tq = TextQuads::new();
    for id in 1u64..=60 {
        trim_tq.insert(NodeId(id), 0, LayoutId::default(), meta, true, &big, &[(0, 1024)]);
    }
    trim_tq.trim_unused(|_| true, |id| id.0 <= 16);
    let trim_ptr = trim_tq.evict_order_scratch.as_ptr().addr();
    let trim_cap = trim_tq.evict_order_scratch.capacity();
    assert!(trim_cap >= 44 && trim_tq.evict_order_scratch.is_empty());
    assert_gauge_parity(&trim_tq, "after first trim_unused");

    for id in 101u64..=112 {
        trim_tq.insert(NodeId(id), 0, LayoutId::default(), meta, true, &big, &[(0, 1024)]);
    }
    trim_tq.trim_unused(|_| true, |id| id.0 <= 16);
    assert_eq!((trim_tq.evict_order_scratch.as_ptr().addr(), trim_tq.evict_order_scratch.capacity()), (trim_ptr, trim_cap));
    assert_gauge_parity(&trim_tq, "after repeat trim_unused");

    // Idle `rest` frees `evict_order_scratch` even when live entries remain and `evict_lru_to` runs.
    assert!(trim_tq.bytes() > IDLE_TEXT_QUAD_BYTES);
    trim_tq.rest(true, |_| true);
    assert!(!trim_tq.entries.is_empty());
    assert_eq!(trim_tq.evict_order_scratch.capacity(), 0);
    assert_gauge_parity(&trim_tq, "after non-empty idle rest");

    trim_tq.rest(true, |_| false);
    assert_eq!((trim_tq.evict_order_scratch.capacity(), trim_tq.retained_bytes()), (0, 0));
    assert_gauge_parity(&trim_tq, "after empty idle rest");

    // Oversized scratch shrinks to `len.saturating_mul(2).max(64)` on active `trim_unused`.
    tq.set_limits(usize::MAX, usize::MAX);
    populate_small(&mut tq, 1_000, 600, &small);
    tq.evict_lru_to(500, usize::MAX, u64::MAX, false, |_, _| true);
    assert!(tq.evict_order_scratch.capacity() >= 600);
    tq.trim_unused(|id| id.0 >= 1_595, |_| true);
    assert_eq!(tq.len(), 5);
    assert_eq!(tq.evict_order_scratch.capacity(), 64);
    assert_gauge_parity(&tq, "after active trim shrink");

    // Zero-limit `evict` (via `set_limits`) and `clear` release `evict_order_scratch` to 0.
    for (lim_e, lim_b, base_id) in [(0usize, 1024usize, 2_000u64), (1024, 0, 3_000)] {
        tq.set_limits(usize::MAX, usize::MAX);
        populate_small(&mut tq, base_id, 100, &small);
        tq.evict_lru_to(50, usize::MAX, u64::MAX, false, |_, _| true);
        assert!(tq.evict_order_scratch.capacity() >= 100);
        tq.set_limits(lim_e, lim_b);
        assert_eq!(tq.evict_order_scratch.capacity(), 0);
        assert_gauge_parity(&tq, "after zero-limit evict");
    }

    tq.set_limits(usize::MAX, usize::MAX);
    populate_small(&mut tq, 4_000, 100, &small);
    tq.evict_lru_to(50, usize::MAX, u64::MAX, false, |_, _| true);
    assert!(tq.evict_order_scratch.capacity() >= 100);
    tq.clear();
    assert_eq!((tq.evict_order_scratch.capacity(), tq.retained_bytes()), (0, 0));
    assert_gauge_parity(&tq, "after clear");
}
