//! Unit tests for monotonic [`PairCursor`] suppression, [`emit_unpaired_middle_bounds`], and `u16`
//! uniqueness bitmasks on the `<= FAST_STACK_MAX` same-length fast path.

use bytemuck::Zeroable;

use crate::render::{Instance, KIND_GLYPH, KIND_LAYER, KIND_RECT, NO_CLIP};

use super::super::super::Area;
use super::super::fast::{FAST_STACK_MAX, StackHashMasks, classify_stack_hashes};
use super::super::{CountEntry, Counts, Scratch, bounds, changed, changed_general, hash};
use super::{PairCursor, SymPair, emit_unpaired_middle_bounds};

fn solid_rect(x: f32, y: f32, w: f32, h: f32, fill: [f32; 4]) -> Instance {
    Instance {
        rect: [x, y, w, h],
        fill,
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn glyph(x: f32, y: f32, tag: f32) -> Instance {
    Instance {
        rect: [x, y, 8.0, 14.0],
        fill: [tag, 0.85, 0.9, 1.0],
        params: [0.0, KIND_GLYPH, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn layer_marker(x: f32, y: f32) -> Instance {
    Instance {
        rect: [x, y, 64.0, 64.0],
        params: [0.0, KIND_LAYER, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn pair(old_idx: usize, new_idx: usize, old_hash: u64, new_hash: u64) -> SymPair {
    SymPair { old_hash, new_hash, old_idx, new_idx, inter: [0; 4] }
}

fn push_bounds(out: &mut Vec<[u32; 4]>, inst: &Instance, size: (u32, u32)) {
    if let Some(r) = bounds(inst, size) {
        out.push(r);
    }
}

fn reference_classify(old_h: &[u64], new_h: &[u64]) -> Option<StackHashMasks> {
    assert_eq!(old_h.len(), new_h.len());
    for &h in old_h {
        if new_h.contains(&h) {
            let old_c = old_h.iter().filter(|&&x| x == h).count();
            let new_c = new_h.iter().filter(|&&x| x == h).count();
            if old_c == new_c {
                return None;
            }
        }
    }
    let (mut old_first, mut old_unique_only) = (0u16, 0u16);
    for (a, &h) in old_h.iter().enumerate() {
        let bit = 1u16 << a;
        if !old_h[..a].contains(&h) {
            old_first |= bit;
        }
        if old_h.iter().filter(|&&x| x == h).count() == 1 && !new_h.contains(&h) {
            old_unique_only |= bit;
        }
    }
    let (mut new_first_only, mut new_unique_only) = (0u16, 0u16);
    for (b, &h) in new_h.iter().enumerate() {
        let bit = 1u16 << b;
        if !new_h[..b].contains(&h) && !old_h.contains(&h) {
            new_first_only |= bit;
        }
        if new_h.iter().filter(|&&x| x == h).count() == 1 && !old_h.contains(&h) {
            new_unique_only |= bit;
        }
    }
    Some(StackHashMasks { old_first, old_unique_only, new_first_only, new_unique_only })
}

#[test]
fn pair_cursor_matches_linear_scan_across_shapes_and_boundaries() {
    let cases: &[(&str, &[(usize, usize)], usize)] = &[
        ("empty", &[], 6),
        ("all_paired", &[(0, 0), (1, 1), (2, 2), (3, 3)], 4),
        ("alternating", &[(0, 1), (2, 3), (4, 5)], 7),
        ("boundaries_0_and_last", &[(0, 0), (15, 15)], 16),
        ("skewed_indices", &[(0, 4), (2, 5), (7, 9)], 12),
    ];
    for &(label, raw, limit) in cases {
        let paired: Vec<SymPair> =
            raw.iter().map(|&(o, n)| pair(o, n, o as u64, n as u64)).collect();
        let mut cursor = PairCursor::new(&paired);
        for idx in 0..limit {
            assert_eq!(
                cursor.contains_old(idx),
                paired.iter().any(|p| p.old_idx == idx),
                "{label}: old_idx {idx}",
            );
            assert_eq!(
                cursor.contains_new(idx),
                paired.iter().any(|p| p.new_idx == idx),
                "{label}: new_idx {idx}",
            );
        }
        // Skipped queries still advance past intermediate entries without losing later matches.
        let mut skipped = PairCursor::new(&paired);
        for idx in (0..limit).step_by(3) {
            assert_eq!(
                skipped.contains_old(idx),
                paired.iter().any(|p| p.old_idx == idx),
                "{label}: skipped old_idx {idx}",
            );
            assert_eq!(
                skipped.contains_new(idx),
                paired.iter().any(|p| p.new_idx == idx),
                "{label}: skipped new_idx {idx}",
            );
        }
        // Repeated query at the same index stays idempotent.
        if let Some(&(o0, n0)) = raw.first() {
            let mut repeat = PairCursor::new(&paired);
            assert!(repeat.contains_old(o0), "{label}: first old repeat");
            assert!(repeat.contains_old(o0), "{label}: second old repeat");
            assert!(repeat.contains_new(n0), "{label}: first new repeat");
            assert!(repeat.contains_new(n0), "{label}: second new repeat");
        }
    }
}

#[test]
fn emit_unpaired_middle_bounds_suppresses_only_paired_occurrences() {
    let size = (800u32, 600u32);
    let fill = [0.2, 0.4, 0.6, 1.0];
    let r_old0 = solid_rect(10.0, 10.0, 80.0, 60.0, fill);
    let r_old1_colliding = solid_rect(200.0, 10.0, 40.0, 30.0, fill);
    let r_old_layer = layer_marker(0.0, 0.0);
    let r_new0 = solid_rect(12.0, 10.0, 78.0, 60.0, fill);
    let r_new1_colliding = solid_rect(320.0, 10.0, 50.0, 20.0, fill);
    let r_new_extra = glyph(420.0, 20.0, 0.5);

    // Assign identical hashes to `r_old0`/`r_old1_colliding` and `r_new0`/`r_new1_colliding` to
    // prove suppression keys strictly on `old_idx`/`new_idx`, never on hash value.
    let (h_old, h_layer, h_new, h_extra) = (11u64, 22u64, 33u64, 44u64);
    let old = [r_old0, r_old_layer, r_old1_colliding];
    let new = [r_new0, r_new_extra, r_new1_colliding];
    let old_hashes = [h_old, h_layer, h_old];
    let new_hashes = [h_new, h_extra, h_new];
    let mut counts = Counts::default();
    counts.insert(h_old, CountEntry { net: 2, seen_old: true, seen_new: false, at: 0 });
    counts.insert(h_layer, CountEntry { net: 1, seen_old: true, seen_new: false, at: 1 });
    counts.insert(h_new, CountEntry { net: -2, seen_old: false, seen_new: true, at: old.len() });
    counts.insert(
        h_extra,
        CountEntry { net: -1, seen_old: false, seen_new: true, at: old.len() + 1 },
    );

    // Paired `(0, 0)`: suppresses only index 0 on each side and skips `Kind::Layer` at `old[1]`.
    let paired = [pair(0, 0, h_old, h_new)];
    let mut each = Vec::new();
    emit_unpaired_middle_bounds(&old, &new, &old_hashes, &new_hashes, &counts, &paired, size, &mut each);
    let mut expected = Vec::new();
    push_bounds(&mut expected, &r_old1_colliding, size);
    push_bounds(&mut expected, &r_new_extra, size);
    push_bounds(&mut expected, &r_new1_colliding, size);
    assert_eq!(each, expected);

    // All non-zero non-layer occurrences paired: emits nothing.
    let all_paired = [pair(0, 0, h_old, h_new), pair(2, 2, h_old, h_new)];
    let mut counts_only_rects = Counts::default();
    counts_only_rects.insert(h_old, CountEntry { net: 1, seen_old: true, seen_new: false, at: 0 });
    counts_only_rects.insert(h_layer, CountEntry { net: 1, seen_old: true, seen_new: false, at: 1 });
    counts_only_rects.insert(h_new, CountEntry { net: -1, seen_old: false, seen_new: true, at: old.len() });
    counts_only_rects.insert(h_extra, CountEntry { net: 0, seen_old: true, seen_new: true, at: 0 });
    each.clear();
    emit_unpaired_middle_bounds(
        &old, &new, &old_hashes, &new_hashes, &counts_only_rects, &all_paired, size, &mut each,
    );
    assert!(each.is_empty());

    // Empty `paired`: emits one `e.at` bound per non-zero non-layer entry (unordered map).
    each.clear();
    emit_unpaired_middle_bounds(&old, &new, &old_hashes, &new_hashes, &counts, &[], size, &mut each);
    let mut expected_empty = Vec::new();
    push_bounds(&mut expected_empty, &r_old0, size);
    push_bounds(&mut expected_empty, &r_new0, size);
    push_bounds(&mut expected_empty, &r_new_extra, size);
    each.sort_unstable();
    expected_empty.sort_unstable();
    assert_eq!(each, expected_empty);
}

#[test]
fn classify_stack_hashes_matches_reference_across_boundaries_and_fuzz() {
    // Explicit boundaries: m = 0, m = 1, m = 16 (full bit 15), duplicates, and cancellations.
    let distinct_old: [u64; FAST_STACK_MAX] = std::array::from_fn(|i| 100u64 + i as u64);
    let distinct_new: [u64; FAST_STACK_MAX] = std::array::from_fn(|i| 200u64 + i as u64);
    let full = classify_stack_hashes(&distinct_old, &distinct_new);
    assert_eq!(
        full,
        Some(StackHashMasks {
            old_first: u16::MAX,
            old_unique_only: u16::MAX,
            new_first_only: u16::MAX,
            new_unique_only: u16::MAX,
        }),
    );
    assert_eq!(classify_stack_hashes(&[], &[]), reference_classify(&[], &[]));
    assert_eq!(classify_stack_hashes(&[7u64], &[7u64]), None);
    assert_eq!(classify_stack_hashes(&[7u64], &[8u64]), reference_classify(&[7u64], &[8u64]));
    assert_eq!(classify_stack_hashes(&[1u64; 16], &[1u64; 16]), None);
    assert_eq!(
        classify_stack_hashes(&[1u64; 16], &[2u64; 16]),
        Some(StackHashMasks {
            old_first: 1u16,
            old_unique_only: 0u16,
            new_first_only: 1u16,
            new_unique_only: 0u16,
        }),
    );
    // Unequal cross-side counts (2 old vs 1 new, and 1 old vs 2 new) do not delegate; shared hash
    // stays excluded from `new_first_only` and both `*_unique_only` masks.
    assert_eq!(
        classify_stack_hashes(&[5u64, 5u64, 9u64], &[5u64, 8u64, 8u64]),
        Some(StackHashMasks {
            old_first: 0b101u16,
            old_unique_only: 0b100u16,
            new_first_only: 0b010u16,
            new_unique_only: 0u16,
        }),
    );
    assert_eq!(
        classify_stack_hashes(&[5u64, 6u64], &[5u64, 5u64]),
        Some(StackHashMasks {
            old_first: 0b11u16,
            old_unique_only: 0b10u16,
            new_first_only: 0u16,
            new_unique_only: 0u16,
        }),
    );
    // Cancellation right at slot 15.
    let mut cancel_new = distinct_new;
    cancel_new[15] = distinct_old[15];
    assert_eq!(classify_stack_hashes(&distinct_old, &cancel_new), None);

    // Deterministic xorshift64 parity sweep across m = 0..=FAST_STACK_MAX and tiny alphabets.
    let mut seed = 0x5234_3942_36a5_9c17u64;
    let mut next_u64 = || -> u64 {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let mut old_buf = [0u64; FAST_STACK_MAX];
    let mut new_buf = [0u64; FAST_STACK_MAX];
    for step in 0..2_000usize {
        let m = step % (FAST_STACK_MAX + 1);
        let alpha = match step % 4 {
            0 => 2u64,
            1 => 4u64,
            2 => 8u64,
            _ => 32u64,
        };
        for k in 0..m {
            old_buf[k] = next_u64() % alpha;
            new_buf[k] = next_u64() % alpha;
        }
        assert_eq!(
            classify_stack_hashes(&old_buf[..m], &new_buf[..m]),
            reference_classify(&old_buf[..m], &new_buf[..m]),
            "step={step} m={m} alpha={alpha}",
        );
    }
}

#[test]
fn damage_diff_end_to_end_parity_for_stack_boundary_duplicates_and_gaps() {
    let size = (1920u32, 1080u32);
    let fill_a = [0.15, 0.25, 0.45, 1.0];
    let fill_b = [0.35, 0.2, 0.3, 1.0];

    // 1. Exact `m = 16` boundary: paired resizing panel sits at bit 15, duplicates at slots 0..2.
    let dup = glyph(12.0, 12.0, 0.25);
    let mut old16 = Vec::with_capacity(FAST_STACK_MAX);
    let mut new16 = Vec::with_capacity(FAST_STACK_MAX);
    for k in 0..(FAST_STACK_MAX - 1) {
        let y = 40.0 + k as f32 * 20.0;
        old16.push(if k < 2 { dup } else { glyph(40.0, y, 1.0 + k as f32) });
        new16.push(if k == 2 { dup } else { glyph(120.0, y, 50.0 + k as f32) });
    }
    old16.push(solid_rect(400.0, 100.0, 320.0, 240.0, fill_a));
    new16.push(solid_rect(416.0, 100.0, 304.0, 240.0, fill_a));
    let (mut sf16, mut sg16) = (Scratch::default(), Scratch::default());
    assert_eq!(changed(&old16, &new16, size, &mut sf16), changed_general(&old16, &new16, size, &mut sg16));
    assert_eq!(sf16.counts_capacity(), 0);
    assert_eq!(sf16.sym_pairs.len(), 1);
    assert_eq!((sf16.sym_pairs[0].old_idx, sf16.sym_pairs[0].new_idx), (15, 15));

    // 2. `m = 17` (> `FAST_STACK_MAX`): sorted path with two paired panels and `PairCursor`.
    let mut old17 = Vec::with_capacity(FAST_STACK_MAX + 1);
    let mut new17 = Vec::with_capacity(FAST_STACK_MAX + 1);
    old17.push(solid_rect(100.0, 100.0, 260.0, 200.0, fill_a));
    new17.push(solid_rect(112.0, 100.0, 248.0, 200.0, fill_a));
    for k in 1..FAST_STACK_MAX {
        let y = 400.0 + k as f32 * 18.0;
        old17.push(glyph(40.0, y, 2.0 + k as f32));
        new17.push(glyph(90.0, y, 80.0 + k as f32));
    }
    old17.push(solid_rect(900.0, 100.0, 260.0, 200.0, fill_b));
    new17.push(solid_rect(916.0, 100.0, 244.0, 200.0, fill_b));
    let (mut sf17, mut sg17) = (Scratch::default(), Scratch::default());
    assert_eq!(changed(&old17, &new17, size, &mut sf17), changed_general(&old17, &new17, size, &mut sg17));
    assert_eq!(sf17.counts_capacity(), 0);
    assert_eq!(sf17.sym_pairs.len(), 2);
    assert_eq!((sf17.sym_pairs[0].old_idx, sf17.sym_pairs[0].new_idx), (0, 0));
    assert_eq!((sf17.sym_pairs[1].old_idx, sf17.sym_pairs[1].new_idx), (16, 16));

    // 3. Duplicate-heavy stack cases without pairing: unequal counts stay HashMap-free, equal
    //    counts delegate cleanly to the general path.
    let (ga, gb, gc, gd) = (
        glyph(10.0, 10.0, 1.0),
        glyph(10.0, 30.0, 2.0),
        glyph(10.0, 50.0, 3.0),
        glyph(10.0, 70.0, 4.0),
    );
    let dup_cases: &[(&str, &[Instance], &[Instance], bool)] = &[
        ("2-old-1-new", &[ga, ga, gb], &[gc, gd, ga], true),
        ("1-old-2-new", &[ga, gc, gd], &[gb, ga, ga], true),
        ("0-old-2-new", &[gb, gc], &[ga, ga], true),
        ("2-old-2-new-cancel", &[ga, gb, ga, gc], &[gb, ga, gd, ga], false),
    ];
    for &(label, o, n, expect_fast) in dup_cases {
        let (mut sf, mut sg) = (Scratch::default(), Scratch::default());
        assert_eq!(changed(o, n, size, &mut sf), changed_general(o, n, size, &mut sg), "{label}");
        if expect_fast {
            assert_eq!(sf.counts_capacity(), 0, "{label}: must stay HashMap-free");
        }
    }

    // 4. Unequal-length gaps exercise `emit_unpaired_middle_bounds` end-to-end with two pairs.
    let anchor = glyph(1800.0, 10.0, 99.0);
    let p_old0 = solid_rect(100.0, 100.0, 260.0, 200.0, fill_a);
    let p_new0 = solid_rect(112.0, 100.0, 248.0, 200.0, fill_a);
    let p_old1 = solid_rect(600.0, 100.0, 260.0, 200.0, fill_b);
    let p_new1 = solid_rect(612.0, 100.0, 248.0, 200.0, fill_b);
    assert_ne!(hash(&p_old0), hash(&p_new0));
    let old_gap = [p_old0, ga, anchor, p_old1, gb];
    let new_gap = [p_new0, anchor, p_new1, gc];
    let (mut s_a, mut s_b) = (Scratch::default(), Scratch::default());
    let area = changed(&old_gap, &new_gap, size, &mut s_a);
    assert_eq!(area, changed_general(&old_gap, &new_gap, size, &mut s_b));
    assert!(matches!(area, Area::Rects(rects) if !rects.is_empty()));
    assert_eq!(s_a.sym_pairs.len(), 2);
    assert_eq!((s_a.sym_pairs[0].old_idx, s_a.sym_pairs[0].new_idx), (0, 0));
    assert_eq!((s_a.sym_pairs[1].old_idx, s_a.sym_pairs[1].new_idx), (3, 2));
}
