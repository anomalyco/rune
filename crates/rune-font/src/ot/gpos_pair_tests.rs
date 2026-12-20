use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use core::cell::Cell;

use super::buffer::UnicodeBuffer;
use super::context::OuterContext;
use super::gdef::Gdef;
use super::gpos::Gpos;
use super::gpos_pair::{
    COV_FALLBACK, COV_UNCOVERED, PAIR_CACHE_MIN_GLYPHS, fill_class_def, fill_coverage_bits,
    fill_coverage_idx, pair_cache_index, record_pair_lut_warmup,
};
use super::layout::{GlyphInfo, class_def, coverage_index, lookup_flag};
use super::parity_tests::{build_layout_langs, build_lookup, cov1, pi16, pu16, pu32};
use super::shape::{Direction, ShapePlan};
use super::shaper::{ShapeOptions, ShaperData};
use crate::be::{F2Dot14, GlyphId, tags};
use crate::hvar::ItemVariationStore;
use crate::sfnt::FontRef;

const GPOS_SINGLE: u16 = 1;
const GPOS_PAIR: u16 = 2;
const GPOS_EXTENSION: u16 = 9;
const VF_X_ADV: u16 = 0x0004;
const VF_X_ADV_DEV: u16 = 0x0040;
const VF_X_PLA: u16 = 0x0001;

const INTER_REGULAR: &[u8] = include_bytes!("../../../rune-text-fonts/assets/Inter-Regular.ttf");

type GlyphSnap = (u16, u32, u32, u32, u32, u8, i32);

fn glyph(gid: u16) -> GlyphInfo {
    GlyphInfo { gid: GlyphId(gid), ..GlyphInfo::default() }
}

fn snapshot(glyphs: &[GlyphInfo]) -> Vec<GlyphSnap> {
    glyphs
        .iter()
        .map(|g| {
            (
                g.gid.0,
                g.x_offset.to_bits(),
                g.y_offset.to_bits(),
                g.x_advance.to_bits(),
                g.y_advance.to_bits(),
                g.attach_type,
                g.attach_chain,
            )
        })
        .collect()
}

fn assert_parity(
    gpos: &Gpos<'_>,
    lookup_idx: u16,
    lookup_mask: u32,
    feat_mask: u64,
    gdef: Option<&Gdef<'_>>,
    ivs: Option<ItemVariationStore<'_>>,
    coords: &[F2Dot14],
    input: &[GlyphInfo],
    initial_budget: usize,
    label: &str,
) -> (Vec<GlyphInfo>, usize) {
    let prev_non_mark = vec![u32::MAX; input.len()];
    let mut got = input.to_vec();
    let mut want = input.to_vec();
    let mut got_stack = Vec::new();
    let mut want_stack = Vec::new();
    let mut got_budget = initial_budget;
    let mut want_budget = initial_budget;
    gpos.apply_lookup(
        lookup_idx,
        lookup_mask,
        feat_mask,
        Direction::Ltr,
        gdef,
        OuterContext::EMPTY,
        ivs,
        coords,
        &prev_non_mark,
        &mut got,
        &mut got_stack,
        &mut got_budget,
    );
    gpos.apply_lookup_uncached(
        lookup_idx,
        lookup_mask,
        feat_mask,
        Direction::Ltr,
        gdef,
        OuterContext::EMPTY,
        ivs,
        coords,
        &prev_non_mark,
        &mut want,
        &mut want_stack,
        &mut want_budget,
    );
    assert_eq!(got_budget, want_budget, "{label}: budget mismatch (init={initial_budget})");
    assert_eq!(snapshot(&got), snapshot(&want), "{label}: glyph mismatch (init={initial_budget})");
    (got, got_budget)
}

fn build_lookup_with_flag(ltype: u16, flag: u16, subs: &[&[u8]]) -> Vec<u8> {
    let mut o = Vec::new();
    pu16(&mut o, ltype);
    pu16(&mut o, flag);
    pu16(&mut o, subs.len() as u16);
    let mut off = 6 + subs.len() * 2;
    for s in subs {
        pu16(&mut o, off as u16);
        off += s.len();
    }
    for s in subs {
        o.extend_from_slice(s);
    }
    o
}

fn ext_sub(inner_type: u16, inner: &[u8]) -> Vec<u8> {
    let mut o = Vec::new();
    pu16(&mut o, 1);
    pu16(&mut o, inner_type);
    pu32(&mut o, 8);
    o.extend_from_slice(inner);
    o
}

fn single_pos_xadv(gids: &[u16], dx: i16) -> Vec<u8> {
    let mut o = Vec::new();
    pu16(&mut o, 1);
    pu16(&mut o, 8);
    pu16(&mut o, VF_X_ADV);
    pi16(&mut o, dx);
    o.extend_from_slice(&cov1(gids));
    o
}

fn pair_set_xadv(entries: &[(u16, i16)]) -> Vec<u8> {
    let mut o = Vec::new();
    pu16(&mut o, entries.len() as u16);
    for &(second, dx) in entries {
        pu16(&mut o, second);
        pi16(&mut o, dx);
    }
    o
}

fn pair_set_both(entries: &[(u16, i16, i16)]) -> Vec<u8> {
    let mut o = Vec::new();
    pu16(&mut o, entries.len() as u16);
    for &(second, dx1, dx2) in entries {
        pu16(&mut o, second);
        pi16(&mut o, dx1);
        pi16(&mut o, dx2);
    }
    o
}

fn pair_set_empty_values(seconds: &[u16]) -> Vec<u8> {
    let mut o = Vec::new();
    pu16(&mut o, seconds.len() as u16);
    for &second in seconds {
        pu16(&mut o, second);
    }
    o
}

fn pair_fmt1(vf1: u16, vf2: u16, sets: &[(u16, &[u8])]) -> Vec<u8> {
    let firsts: Vec<u16> = sets.iter().map(|&(g, _)| g).collect();
    let cov = cov1(&firsts);
    let cov_off = 10 + sets.len() * 2;
    let mut o = Vec::new();
    pu16(&mut o, 1);
    pu16(&mut o, cov_off as u16);
    pu16(&mut o, vf1);
    pu16(&mut o, vf2);
    pu16(&mut o, sets.len() as u16);
    let mut ps_off = cov_off + cov.len();
    for &(_, ps) in sets {
        pu16(&mut o, ps_off as u16);
        ps_off += ps.len();
    }
    o.extend_from_slice(&cov);
    for &(_, ps) in sets {
        o.extend_from_slice(ps);
    }
    o
}

fn class_def_fmt1(start: u16, classes: &[u16]) -> Vec<u8> {
    let mut o = Vec::new();
    pu16(&mut o, 1);
    pu16(&mut o, start);
    pu16(&mut o, classes.len() as u16);
    for &c in classes {
        pu16(&mut o, c);
    }
    o
}

fn pair_fmt2(
    firsts: &[u16],
    vf1: u16,
    vf2: u16,
    cd1: &[u8],
    cd2: &[u8],
    c1_count: u16,
    c2_count: u16,
    records: &[u8],
) -> Vec<u8> {
    let cov = cov1(firsts);
    let cov_off = 16 + records.len();
    let cd1_off = cov_off + cov.len();
    let cd2_off = cd1_off + cd1.len();
    let mut o = Vec::new();
    pu16(&mut o, 2);
    pu16(&mut o, cov_off as u16);
    pu16(&mut o, vf1);
    pu16(&mut o, vf2);
    pu16(&mut o, cd1_off as u16);
    pu16(&mut o, cd2_off as u16);
    pu16(&mut o, c1_count);
    pu16(&mut o, c2_count);
    o.extend_from_slice(records);
    o.extend_from_slice(&cov);
    o.extend_from_slice(cd1);
    o.extend_from_slice(cd2);
    o
}

fn wrap_gpos(lookup: Vec<u8>) -> Vec<u8> {
    build_layout_langs(tags::DFLT, &[0], &[], &[(tags::KERN, &[0])], &[lookup])
}

fn gdef_with_marks(start: u16, classes: &[u16]) -> Vec<u8> {
    let mut o = Vec::new();
    for v in [1u16, 0, 12, 0, 0, 0] {
        pu16(&mut o, v);
    }
    o.extend_from_slice(&class_def_fmt1(start, classes));
    o
}

fn build_test_ivs(deltas: &[i16]) -> Vec<u8> {
    let mut o = Vec::new();
    pu16(&mut o, 1);
    pu32(&mut o, 12);
    pu16(&mut o, 1);
    pu32(&mut o, 22);
    pu16(&mut o, 1);
    pu16(&mut o, 1);
    for v in [0i16, 16384, 16384] {
        pi16(&mut o, v);
    }
    for v in [deltas.len() as u16, 1, 1, 0] {
        pu16(&mut o, v);
    }
    for &d in deltas {
        pi16(&mut o, d);
    }
    o
}

#[test]
fn lengths_direct_extension_formats_and_advance_second_match_uncached() {
    let ps1 = pair_set_xadv(&[(2, -15), (4, 8)]);
    let ps2 = pair_set_xadv(&[(3, -7)]);
    let sub_fmt1 = pair_fmt1(VF_X_ADV, 0, &[(1, &ps1), (2, &ps2)]);

    let ps_both = pair_set_both(&[(3, -12, 6)]);
    let sub_both = pair_fmt1(VF_X_ADV, VF_X_PLA, &[(2, &ps_both)]);

    let cd1 = class_def_fmt1(1, &[1, 0, 2]);
    let cd2 = class_def_fmt1(1, &[0, 1, 1]);
    let mut recs = Vec::new();
    for d in [0i16, 0, 0, -25, 0, 11] {
        pi16(&mut recs, d);
    }
    let sub_fmt2 = pair_fmt2(&[1, 3], VF_X_ADV, 0, &cd1, &cd2, 3, 2, &recs);

    let ext1 = ext_sub(GPOS_PAIR, &sub_fmt1);
    let ext_both = ext_sub(GPOS_PAIR, &sub_both);
    let ext2 = ext_sub(GPOS_PAIR, &sub_fmt2);

    let tables = [
        ("direct-1", wrap_gpos(build_lookup(GPOS_PAIR, &[&sub_fmt1]))),
        ("direct-2", wrap_gpos(build_lookup(GPOS_PAIR, &[&sub_fmt1, &sub_fmt2]))),
        ("direct-3-vf2", wrap_gpos(build_lookup(GPOS_PAIR, &[&sub_both, &sub_fmt1, &sub_fmt2]))),
        ("ext-2", wrap_gpos(build_lookup(GPOS_EXTENSION, &[&ext1, &ext2]))),
        ("ext-3-vf2", wrap_gpos(build_lookup(GPOS_EXTENSION, &[&ext_both, &ext1, &ext2]))),
    ];

    let pattern = [1u16, 2, 3, 1, 4, 2, 3, 3, 2, 5, 1, 3];
    for (name, raw) in &tables {
        let gpos = Gpos::parse(raw).unwrap();
        for len in 8..=68 {
            let input: Vec<GlyphInfo> = (0..len).map(|i| glyph(pattern[i % pattern.len()])).collect();
            let (got, _) = assert_parity(&gpos, 0, 0, 0, None, None, &[], &input, 10_000, name);
            if *name == "direct-3-vf2" {
                // `sub_both` adjusts `(2, 3)` at indices `(5, 6)` and skips index 6 as next `left`.
                assert_eq!(got[5].x_advance, -12.0);
                assert_eq!(got[6].x_offset, 6.0);
                assert_eq!(got[6].x_advance, 0.0);
            }
        }
    }
}

#[test]
fn zero_delta_match_stops_before_later_subtable_and_handles_notdef() {
    let ps_notdef = pair_set_empty_values(&[0]);
    let ps_zero = pair_set_empty_values(&[2]);
    let sub0 = pair_fmt1(0, 0, &[(0, &ps_notdef), (1, &ps_zero)]);

    let ps_notdef_hit = pair_set_xadv(&[(0, -99)]);
    let ps_one_hit = pair_set_xadv(&[(2, -50)]);
    let sub1 = pair_fmt1(VF_X_ADV, 0, &[(0, &ps_notdef_hit), (1, &ps_one_hit)]);

    let raw = wrap_gpos(build_lookup(GPOS_PAIR, &[&sub0, &sub1]));
    let gpos = Gpos::parse(&raw).unwrap();

    let mut input = Vec::new();
    for _ in 0..16 {
        input.extend([glyph(0), glyph(0), glyph(1), glyph(2), glyph(9)]);
    }
    let (got, _) = assert_parity(&gpos, 0, 0, 0, None, None, &[], &input, 10_000, "zero-delta");
    assert!(got.iter().all(|g| g.x_advance == 0.0));

    // Also verify `(0, 0)` cache miss does not collide with empty sentinel `attempts == 0`.
    let ps_other = pair_set_xadv(&[(2, -10)]);
    let miss_raw = wrap_gpos(build_lookup(GPOS_PAIR, &[&pair_fmt1(VF_X_ADV, 0, &[(1, &ps_other)])]));
    let miss_gpos = Gpos::parse(&miss_raw).unwrap();
    let (miss_got, rem) =
        assert_parity(&miss_gpos, 0, 0, 0, None, None, &[], &input, 1_000, "notdef-miss");
    assert_eq!(miss_got[2].x_advance, -10.0);
    assert_eq!(miss_got[0].x_advance, 0.0);
    assert_eq!(rem, 1_000 - input.len());
}

#[test]
fn hash_collision_eviction_preserves_exact_values_and_budget() {
    let target_slot = pair_cache_index((1u32 << 16) | 2);
    let mut collider: Option<(u16, u16)> = None;
    'search: for a in 2u16..200 {
        for b in 2u16..200 {
            if pair_cache_index((u32::from(a) << 16) | u32::from(b)) == target_slot {
                collider = Some((a, b));
                break 'search;
            }
        }
    }
    let (ca, cb) = collider.expect("32-slot cache must collide within search range");

    let ps1 = pair_set_xadv(&[(2, -11)]);
    let sub0 = pair_fmt1(VF_X_ADV, 0, &[(1, &ps1)]);
    let psc = pair_set_xadv(&[(cb, 27)]);
    let sub1 = pair_fmt1(VF_X_ADV, 0, &[(ca, &psc)]);
    let raw = wrap_gpos(build_lookup(GPOS_PAIR, &[&sub0, &sub1]));
    let gpos = Gpos::parse(&raw).unwrap();

    let mut input = Vec::new();
    for _ in 0..20 {
        input.extend([glyph(1), glyph(2), glyph(ca), glyph(cb)]);
    }
    for budget in [0usize, 1, 2, 3, 4, 5, 10, 50, 500] {
        assert_parity(&gpos, 0, 0, 0, None, None, &[], &input, budget, "collision");
    }
}

#[test]
fn masks_hidden_ignorables_and_gdef_marks_match_uncached() {
    let ps1 = pair_set_xadv(&[(2, -20)]);
    let ps8 = pair_set_xadv(&[(2, -5)]);
    let sub0 = pair_fmt1(VF_X_ADV, 0, &[(1, &ps1), (8, &ps8)]);
    let raw = wrap_gpos(build_lookup_with_flag(GPOS_PAIR, lookup_flag::IGNORE_MARKS, &[&sub0, &sub0]));
    let gpos = Gpos::parse(&raw).unwrap();

    // Mark gid 7 as GlyphClass::Mark (3).
    let gdef_raw = gdef_with_marks(7, &[3]);
    let gdef = Gdef::parse(&gdef_raw).unwrap();

    let mut input = Vec::new();
    for i in 0..16u32 {
        let mut a = glyph(1);
        a.mask = if i % 2 == 0 { 0b01 } else { 0 };
        a.feat_mask = 0b10;
        let mut mark = glyph(7);
        mark.mask = 0b01;
        mark.feat_mask = 0b10;
        let mut ign = glyph(8);
        ign.mask = 0b01;
        ign.feat_mask = 0b10;
        ign.hidden_ignorable = true;
        let mut b = glyph(2);
        b.mask = 0; // lookup_mask is NOT checked on `second`.
        b.feat_mask = if i % 3 == 0 { 0 } else { 0b10 };
        input.extend([a, mark, ign, b]);
    }
    for budget in [0usize, 1, 2, 3, 7, 15, 1_000] {
        assert_parity(&gpos, 0, 0b01, 0b10, Some(&gdef), None, &[], &input, budget, "masks-marks");
    }
}

#[test]
fn low_budget_cold_miss_and_cached_subtable_two_hit_match_uncached() {
    let ps1 = pair_set_xadv(&[(2, -10)]);
    let sub0 = pair_fmt1(VF_X_ADV, 0, &[(1, &ps1)]);
    let ps3 = pair_set_xadv(&[(4, -30)]);
    let sub1 = pair_fmt1(VF_X_ADV, 0, &[(3, &ps3)]);
    let raw = wrap_gpos(build_lookup(GPOS_PAIR, &[&sub0, &sub1]));
    let gpos = Gpos::parse(&raw).unwrap();

    // pos 0: (3,4) -> 2 attempts (cached); pos 1: (4,5) -> 2; pos 2: (5,3) -> 2; pos 3: (3,4) -> 2 (hit).
    let mut input = vec![glyph(3), glyph(4), glyph(5), glyph(3), glyph(4), glyph(6)];
    input.resize(PAIR_CACHE_MIN_GLYPHS + 2, glyph(7));

    for budget in 0usize..=20 {
        assert_parity(&gpos, 0, 0, 0, None, None, &[], &input, budget, "budget-sweep");
    }
    // Cold `(3, 4)` with budget 1 stops mid-probe without applying subtable 1.
    let (cold, rem_cold) = assert_parity(&gpos, 0, 0, 0, None, None, &[], &input, 1, "cold-1");
    assert_eq!(rem_cold, 0);
    assert_eq!(cold[0].x_advance, 0.0);

    // Warm cached `(3, 4)` at pos 3 sees remaining budget 1 < attempts 2 and must NOT apply `-30`.
    let (warm, rem_warm) = assert_parity(&gpos, 0, 0, 0, None, None, &[], &input, 7, "warm-1");
    assert_eq!(rem_warm, 0);
    assert_eq!(warm[0].x_advance, -30.0);
    assert_eq!(warm[3].x_advance, 0.0);

    // feat_mask-rejected `second` (pos N-3) and trailing missing `second` (pos N-1) both charge
    // `subtable_count`; pos N-2 itself fails `feat_mask` and is skipped at zero cost.
    let n = PAIR_CACHE_MIN_GLYPHS;
    let mut trailing = vec![glyph(7); n];
    for g in &mut trailing {
        g.feat_mask = 1;
    }
    trailing[n - 3] = glyph(3);
    trailing[n - 3].feat_mask = 1;
    trailing[n - 2] = glyph(4);
    trailing[n - 2].feat_mask = 0;
    trailing[n - 1] = glyph(7);
    trailing[n - 1].feat_mask = 1;
    let (tr, tr_rem) =
        assert_parity(&gpos, 0, 0, 1, None, None, &[], &trailing, 1_000, "trailing-reject");
    assert_eq!(tr[n - 3].x_advance, 0.0);
    assert_eq!(tr_rem, 1_000 - (n - 1) * 2);
}

#[test]
fn mixed_overflow_and_malformed_lookups_fall_back_cleanly() {
    let ps1 = pair_set_xadv(&[(2, -9)]);
    let sub_pair = pair_fmt1(VF_X_ADV, 0, &[(1, &ps1)]);
    let sub_single = single_pos_xadv(&[1], 4);
    let ext_pair = ext_sub(GPOS_PAIR, &sub_pair);
    let ext_single = ext_sub(GPOS_SINGLE, &sub_single);
    let bad_ext = vec![0, 2, 0, 2, 0, 0, 0, 8];
    let bad_pair_fmt = vec![0, 3, 0, 0];
    let trunc_pair = vec![0, 1];
    let nine_subs: Vec<&[u8]> = vec![sub_pair.as_slice(); 9];

    let cases = [
        ("mixed-ext", wrap_gpos(build_lookup(GPOS_EXTENSION, &[&ext_pair, &ext_single]))),
        ("bad-ext", wrap_gpos(build_lookup(GPOS_EXTENSION, &[&bad_ext]))),
        ("bad-fmt", wrap_gpos(build_lookup(GPOS_PAIR, &[&bad_pair_fmt, &sub_pair]))),
        ("trunc", wrap_gpos(build_lookup(GPOS_PAIR, &[&trunc_pair]))),
        ("nine-subs", wrap_gpos(build_lookup(GPOS_PAIR, &nine_subs))),
    ];
    let input: Vec<GlyphInfo> = (0..PAIR_CACHE_MIN_GLYPHS + 4)
        .map(|i| glyph(if i % 2 == 0 { 1 } else { 2 }))
        .collect();
    for (name, raw) in &cases {
        let gpos = Gpos::parse(raw).unwrap();
        for budget in [0usize, 1, 2, 9, 1_000] {
            assert_parity(&gpos, 0, 0, 0, None, None, &[], &input, budget, name);
        }
    }
}

#[test]
fn variable_font_variation_index_deltas_match_and_do_not_leak_across_coords() {
    let ivs_raw = build_test_ivs(&[-20, 40]);
    let ivs = ItemVariationStore::parse(&ivs_raw).unwrap();

    // Format 1: PairSet-relative VariationIndex (outer=0, inner=0 -> -20).
    let mut ps1 = Vec::new();
    pu16(&mut ps1, 1);
    pu16(&mut ps1, 2);
    pi16(&mut ps1, -10);
    pu16(&mut ps1, 8);
    for v in [0u16, 0, 0x8000] {
        pu16(&mut ps1, v);
    }
    let sub1 = pair_fmt1(VF_X_ADV | VF_X_ADV_DEV, 0, &[(1, &ps1)]);

    // Format 2: subtable-relative VariationIndex (outer=0, inner=1 -> +40).
    let cov = cov1(&[3]);
    let cd1 = class_def_fmt1(3, &[0]);
    let cd2 = class_def_fmt1(4, &[0]);
    let dev_off = (16 + 4 + cov.len() + cd1.len() + cd2.len()) as u16;
    let mut rec = Vec::new();
    pi16(&mut rec, 5);
    pu16(&mut rec, dev_off);
    let mut sub2 = pair_fmt2(&[3], VF_X_ADV | VF_X_ADV_DEV, 0, &cd1, &cd2, 1, 1, &rec);
    for v in [0u16, 1, 0x8000] {
        pu16(&mut sub2, v);
    }

    let raw = wrap_gpos(build_lookup(GPOS_PAIR, &[&sub1, &sub2]));
    let gpos = Gpos::parse(&raw).unwrap();

    let mut input = Vec::new();
    for _ in 0..16 {
        input.extend([glyph(1), glyph(2), glyph(3), glyph(4)]);
    }

    for &(coord, exp1, exp3) in &[
        (F2Dot14::ZERO, -10.0f32, 5.0f32),
        (F2Dot14::from_raw(8192), -20.0f32, 25.0f32),
        (F2Dot14::ONE, -30.0f32, 45.0f32),
    ] {
        let coords = [coord];
        let (got, _) =
            assert_parity(&gpos, 0, 0, 0, None, Some(ivs), &coords, &input, 10_000, "var-font");
        assert_eq!(got[0].x_advance, exp1);
        assert_eq!(got[4].x_advance, exp1);
        assert_eq!(got[2].x_advance, exp3);
        assert_eq!(got[6].x_advance, exp3);
    }
}

#[test]
fn inter_regular_long_latin_runs_match_uncached_across_all_gpos_lookups() {
    let font = FontRef::from_data(INTER_REGULAR).unwrap();
    let cmap = font.cmap().unwrap();
    let gdef = font.gdef().unwrap();
    let gpos = font.gpos().unwrap().expect("Inter-Regular has GPOS");

    let mut row_precomp = String::from("A_000064 ");
    let mut row_decomp = String::from("A_000064 ");
    for _ in 0..9 {
        row_precomp.push_str("words here. ");
        row_decomp.push_str("words here. ");
    }
    row_precomp.push_str("caf\u{00E9} end.");
    row_decomp.push_str("cafe\u{0301} end.");

    let mut pairs = String::new();
    for _ in 0..10 {
        pairs.push_str("AV To Wa AV. ");
    }

    let below_threshold = &pairs[..PAIR_CACHE_MIN_GLYPHS - 1];
    let mid_cached = &pairs[..39];
    assert_eq!(below_threshold.len(), 15);
    assert!((PAIR_CACHE_MIN_GLYPHS..64).contains(&mid_cached.len()));
    let mut saw_nonzero_pair_delta = false;
    for (text, expect_cached) in [
        (row_precomp.as_str(), true),
        (row_decomp.as_str(), true),
        (pairs.as_str(), true),
        (mid_cached, true),
        (below_threshold, false),
    ] {
        let input: Vec<GlyphInfo> =
            text.chars().map(|ch| glyph(cmap.map(ch).unwrap_or(GlyphId(0)).0)).collect();
        assert_eq!(input.len() >= PAIR_CACHE_MIN_GLYPHS, expect_cached, "{text:?}");
        for idx in 0..gpos.lookup_count() {
            let Some(header) = gpos.layout.lookup(idx) else {
                continue;
            };
            let is_pair = header.lookup_type == GPOS_PAIR
                || (header.lookup_type == GPOS_EXTENSION
                    && header.subtable(0, GPOS_EXTENSION).is_some_and(|(k, _)| k == GPOS_PAIR));
            if !is_pair {
                continue;
            }
            let (got, _) =
                assert_parity(&gpos, idx, 0, 0, gdef.as_ref(), None, &[], &input, 100_000, text);
            if got.iter().any(|g| g.x_advance != 0.0 || g.x_offset != 0.0) {
                saw_nonzero_pair_delta = true;
            }
            // Also verify parity under tight budget truncation on the real font.
            assert_parity(&gpos, idx, 0, 0, gdef.as_ref(), None, &[], &input, 17, text);
        }
    }
    assert!(saw_nonzero_pair_delta, "expected at least one Inter-Regular PairPos adjustment");
}
fn cov2(ranges: &[(u16, u16, u16)]) -> Vec<u8> {
    let mut o = Vec::new();
    pu16(&mut o, 2);
    pu16(&mut o, ranges.len() as u16);
    for &(s, e, idx) in ranges {
        pu16(&mut o, s);
        pu16(&mut o, e);
        pu16(&mut o, idx);
    }
    o
}

fn class_def_fmt2(ranges: &[(u16, u16, u16)]) -> Vec<u8> {
    let mut o = Vec::new();
    pu16(&mut o, 2);
    pu16(&mut o, ranges.len() as u16);
    for &(s, e, cls) in ranges {
        pu16(&mut o, s);
        pu16(&mut o, e);
        pu16(&mut o, cls);
    }
    o
}

#[test]
fn coverage_and_class_def_scatter_parity_and_malformed_fallback() {
    let mut trunc_cov1 = cov1(&[1, 3, 5, 7]);
    trunc_cov1.pop();
    let mut trunc_cov2 = cov2(&[(1, 3, 0), (10, 12, 3)]);
    trunc_cov2.truncate(12);
    let mut bad_fmt = Vec::new();
    pu16(&mut bad_fmt, 3);
    pu16(&mut bad_fmt, 1);

    let cov_cases: Vec<(&str, Vec<u8>)> = vec![
        ("empty", Vec::new()),
        ("short-hdr", vec![0, 1]),
        ("unknown-fmt", bad_fmt.clone()),
        ("f1-empty", cov1(&[])),
        ("f1-valid", cov1(&[0, 1, 15, 63, 64, 2047, 2048, 4000])),
        ("f1-dup", cov1(&[2, 2, 5])),
        ("f1-unsorted", cov1(&[5, 1, 3])),
        ("f1-unsorted-tail", cov1(&[5000, 1, 2])),
        ("f1-trunc", trunc_cov1),
        ("f2-empty", cov2(&[])),
        ("f2-valid-clamp", cov2(&[(0, 3, 0), (62, 65, 4), (2046, 2055, 8)])),
        ("f2-fallback-idx", cov2(&[(4, 6, COV_FALLBACK - 1), (2047, 2047, u16::MAX)])),
        ("f2-full-u16", cov2(&[(0, u16::MAX, 0)])),
        ("f2-inverted", cov2(&[(5, 3, 0)])),
        ("f2-overlap", cov2(&[(1, 5, 0), (5, 8, 5)])),
        ("f2-unsorted", cov2(&[(10, 12, 0), (2, 4, 3)])),
        ("f2-unsorted-tail", cov2(&[(2047, 2050, 10), (10, 12, 0)])),
        ("f2-trunc", trunc_cov2),
    ];

    for lut_len in [16usize, 2048] {
        let words = lut_len.div_ceil(64);
        for (name, raw) in &cov_cases {
            let mut got_idx = vec![COV_UNCOVERED; lut_len];
            let mut got_bits = vec![0u64; words];
            fill_coverage_idx(raw, &mut got_idx);
            fill_coverage_bits(raw, lut_len, &mut got_bits);
            for g in 0..lut_len {
                let want = coverage_index(raw, GlyphId(g as u16));
                let want_idx =
                    want.map_or(COV_UNCOVERED, |ci| ci.min(usize::from(COV_FALLBACK)) as u16);
                assert_eq!(got_idx[g], want_idx, "cov_idx {name} len={lut_len} g={g}");
                let got_bit = (got_bits[g >> 6] & (1u64 << (g & 63))) != 0;
                assert_eq!(got_bit, want.is_some(), "cov_bits {name} len={lut_len} g={g}");
            }
        }
    }

    let mut trunc_cd1_even = class_def_fmt1(2, &[1, 2, 3, 4, 5, 6]);
    trunc_cd1_even.truncate(12); // header (6) + 3 complete u16 entries
    let mut trunc_cd1_odd = class_def_fmt1(2, &[1, 2, 3, 4]);
    trunc_cd1_odd.truncate(11); // header (6) + 2 complete u16 + 1 stray byte
    let mut trunc_cd2 = class_def_fmt2(&[(0, 3, 2), (8, 12, 5)]);
    trunc_cd2.truncate(12);

    let cd_cases: Vec<(&str, Vec<u8>)> = vec![
        ("empty", Vec::new()),
        ("short-hdr", vec![0, 1, 0, 0]),
        ("unknown-fmt", bad_fmt),
        ("f1-valid-sat", class_def_fmt1(0, &[0, 1, 254, 255, 300, u16::MAX])),
        ("f1-clamp", class_def_fmt1(2046, &[7, 8, 9, 10])),
        ("f1-past-end", class_def_fmt1(3000, &[4, 5])),
        ("f1-trunc-even", trunc_cd1_even),
        ("f1-trunc-odd", trunc_cd1_odd),
        ("f2-valid-clamp", class_def_fmt2(&[(0, 2, 1), (10, 20, 255), (2046, 2060, 500)])),
        ("f2-full-u16", class_def_fmt2(&[(0, u16::MAX, 42)])),
        ("f2-inverted", class_def_fmt2(&[(6, 4, 3)])),
        ("f2-overlap", class_def_fmt2(&[(1, 5, 2), (5, 9, 4)])),
        ("f2-unsorted", class_def_fmt2(&[(10, 12, 2), (1, 3, 4)])),
        ("f2-unsorted-tail", class_def_fmt2(&[(2047, 2050, 9), (10, 12, 3)])),
        ("f2-trunc", trunc_cd2),
    ];

    for lut_len in [16usize, 2048] {
        for (name, raw) in &cd_cases {
            let mut got = vec![0u8; lut_len];
            fill_class_def(raw, &mut got);
            for g in 0..lut_len {
                let want = class_def(raw, GlyphId(g as u16)).min(u16::from(u8::MAX)) as u8;
                assert_eq!(got[g], want, "class_def {name} len={lut_len} g={g}");
            }
        }
    }
}

#[test]
fn shape_plan_pair_lut_128_glyph_warmup_gate() {
    fn assert_plan_traits<T: Send + Clone + core::fmt::Debug>() {}
    assert_plan_traits::<ShapePlan>();

    let sat = Cell::new(u16::MAX - 2);
    assert!(record_pair_lut_warmup(&sat, 100));
    assert_eq!(sat.get(), u16::MAX);
    let edge = Cell::new(0);
    assert!(!record_pair_lut_warmup(&edge, 127));
    assert!(record_pair_lut_warmup(&edge, 1));

    let font = FontRef::from_data(INTER_REGULAR).unwrap();
    let data = ShaperData::new(&font);
    let shaper = data.shaper(&font).build();
    let shape_rep = |plan: &ShapePlan, n: usize| {
        let mut ub = UnicodeBuffer::new();
        ub.set_direction(Direction::Ltr);
        ub.set_script(tags::LATN);
        for _ in 0..n {
            ub.push_str("A");
        }
        drop(shaper.shape(ub, ShapeOptions::new().plan(Some(plan))));
    };

    let plan = ShapePlan::for_shaper(&shaper, Direction::Ltr, Some(tags::LATN), None, &[]).unwrap();
    for _ in 0..200 {
        shape_rep(&plan, 1);
    }
    assert!(plan.gpos_pair_luts.get().is_none(), "single-glyph calls must not warm pair LUT");
    shape_rep(&plan, 64);
    shape_rep(&plan, 63);
    assert!(plan.gpos_pair_luts.get().is_none(), "127 cumulative glyphs stays below gate");
    shape_rep(&plan, 2);
    assert!(plan.gpos_pair_luts.get().is_some(), "129 cumulative glyphs triggers pair LUT");

    let one_shot =
        ShapePlan::for_shaper(&shaper, Direction::Ltr, Some(tags::LATN), None, &[]).unwrap();
    shape_rep(&one_shot, 128);
    assert!(one_shot.gpos_pair_luts.get().is_some(), "single 128-glyph run triggers pair LUT");
}
