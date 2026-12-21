use alloc::vec;
use alloc::vec::Vec;

use super::buffer::{BufferClusterLevel, UnicodeBuffer, Variation};
use super::context::OuterContext;
use super::digest::{NO_DIGEST, hash_table};
use super::gdef::{Gdef, GlyphClass};
use super::gsub::{GSUB_EXTENSION, GSUB_LIGATURE, Gsub};
use super::gsub_lig::{GsubLigLuts, GsubRunState, MAX_LIG_LUT_BYTES};
use super::layout::{GlyphInfo, LookupEntry, lookup_flag};
use super::parity_tests::{
    base_tables, build_layout_langs, build_lookup, build_sfnt, cov1, gsub_single2, pi16, pu16, pu32,
};
use super::shape::{Direction, ShapeBuffer, ShapePlan};
use super::shaper::{ShapeOptions, ShaperData, ShaperInstance, TableView};
use crate::be::{GlyphId, tags};
use crate::sfnt::FontRef;

const INTER_REGULAR: &[u8] = include_bytes!("../../../rune-text-fonts/assets/Inter-Regular.ttf");
const IBM_PLEX_MONO: &[u8] =
    include_bytes!("../../../rune-text-fonts/assets/IBMPlexMono-Regular.ttf");
const INTER_VARIABLE: &[u8] =
    include_bytes!("../../../../themes/opencode/assets/fonts/InterVariable.ttf");

const GSUB_SINGLE: u16 = 1;
const GSUB_MULTIPLE: u16 = 2;
const GSUB_ALTERNATE: u16 = 3;
const GSUB_CONTEXT: u16 = 5;
const GSUB_REVERSE_CHAIN: u16 = 8;
const GPOS_PAIR: u16 = 2;
const VF_X_ADV: u16 = 0x0004;

type SlotSnap = (u16, u32, u32, u32, u32, u32);
type GsubSnap = (u16, u32, u16, u8, u8, bool);

fn snap_slots(slots: &[GlyphInfo]) -> Vec<SlotSnap> {
    slots
        .iter()
        .map(|g| {
            (
                g.gid.0,
                g.cluster,
                g.x_advance.to_bits(),
                g.y_advance.to_bits(),
                g.x_offset.to_bits(),
                g.y_offset.to_bits(),
            )
        })
        .collect()
}

fn snap_gsub(slots: &[GlyphInfo]) -> Vec<GsubSnap> {
    slots
        .iter()
        .map(|g| (g.gid.0, g.cluster, g.lig_id, g.lig_comp, g.lig_num_comps, g.substituted))
        .collect()
}

fn slot(gid: u16) -> GlyphInfo {
    GlyphInfo {
        gid: GlyphId(gid),
        allow_rtlm: true,
        ..GlyphInfo::default()
    }
}

fn cov2(ranges: &[(u16, u16, u16)]) -> Vec<u8> {
    let mut o = Vec::new();
    pu16(&mut o, 2);
    pu16(&mut o, u16::try_from(ranges.len()).unwrap());
    for &(start, end, start_idx) in ranges {
        pu16(&mut o, start);
        pu16(&mut o, end);
        pu16(&mut o, start_idx);
    }
    o
}

fn build_lookup_flag(ltype: u16, flag: u16, subs: &[&[u8]]) -> Vec<u8> {
    let mut o = Vec::new();
    pu16(&mut o, ltype);
    pu16(&mut o, flag);
    pu16(&mut o, u16::try_from(subs.len()).unwrap());
    let mut off = 6 + subs.len() * 2;
    for s in subs {
        pu16(&mut o, u16::try_from(off).unwrap());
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

fn lig_sub(cov: &[u8], sets: &[Vec<(u16, u16, Vec<u16>)>]) -> Vec<u8> {
    let mut encoded_sets = Vec::with_capacity(sets.len());
    for set in sets {
        let mut s = Vec::new();
        pu16(&mut s, u16::try_from(set.len()).unwrap());
        let mut loff = 2 + set.len() * 2;
        for (_, _, tail) in set {
            pu16(&mut s, u16::try_from(loff).unwrap());
            loff += 4 + tail.len() * 2;
        }
        for (lig_gid, comp_count, tail) in set {
            pu16(&mut s, *lig_gid);
            pu16(&mut s, *comp_count);
            for &c in tail {
                pu16(&mut s, c);
            }
        }
        encoded_sets.push(s);
    }
    let mut o = Vec::new();
    pu16(&mut o, 1);
    let cov_off = 6 + encoded_sets.len() * 2;
    pu16(&mut o, u16::try_from(cov_off).unwrap());
    pu16(&mut o, u16::try_from(encoded_sets.len()).unwrap());
    let mut soff = cov_off + cov.len();
    for s in &encoded_sets {
        pu16(&mut o, u16::try_from(soff).unwrap());
        soff += s.len();
    }
    o.extend_from_slice(cov);
    for s in &encoded_sets {
        o.extend_from_slice(s);
    }
    o
}

fn lig2(lig_gid: u16, comp1: u16) -> (u16, u16, Vec<u16>) {
    (lig_gid, 2, vec![comp1])
}

fn gsub_multiple(first: u16, seq: &[u16]) -> Vec<u8> {
    let cov = cov1(&[first]);
    let mut o = Vec::new();
    pu16(&mut o, 1);
    pu16(&mut o, 8);
    pu16(&mut o, 1);
    pu16(&mut o, u16::try_from(8 + cov.len()).unwrap());
    o.extend_from_slice(&cov);
    pu16(&mut o, u16::try_from(seq.len()).unwrap());
    for &g in seq {
        pu16(&mut o, g);
    }
    o
}

fn gsub_alternate(first: u16, alts: &[u16]) -> Vec<u8> {
    gsub_multiple(first, alts)
}

fn gsub_reverse_chain_simple(from: u16, to: u16) -> Vec<u8> {
    let mut o = Vec::new();
    for v in [1u16, 12, 0, 0, 1, to] {
        pu16(&mut o, v);
    }
    o.extend_from_slice(&cov1(&[from]));
    o
}

fn ctx_fmt3(input: &[&[u8]], recs: &[(u16, u16)]) -> Vec<u8> {
    let mut o = Vec::new();
    pu16(&mut o, 3);
    pu16(&mut o, u16::try_from(input.len()).unwrap());
    pu16(&mut o, u16::try_from(recs.len()).unwrap());
    let mut off = 6 + input.len() * 2 + recs.len() * 4;
    for c in input {
        pu16(&mut o, u16::try_from(off).unwrap());
        off += c.len();
    }
    for &(seq_idx, lookup_idx) in recs {
        pu16(&mut o, seq_idx);
        pu16(&mut o, lookup_idx);
    }
    for c in input {
        o.extend_from_slice(c);
    }
    o
}

fn pair_fmt1_xadv(first: u16, second: u16, dx: i16) -> Vec<u8> {
    let cov = cov1(&[first]);
    let mut o = Vec::new();
    for v in [1u16, 12, VF_X_ADV, 0, 1, u16::try_from(12 + cov.len()).unwrap()] {
        pu16(&mut o, v);
    }
    o.extend_from_slice(&cov);
    pu16(&mut o, 1);
    pu16(&mut o, second);
    pi16(&mut o, dx);
    o
}

fn gdef_class_def1(start_gid: u16, classes: &[u16]) -> Vec<u8> {
    let mut o = Vec::new();
    for v in [1u16, 0, 12, 0, 0, 0, 1, start_gid, u16::try_from(classes.len()).unwrap()] {
        pu16(&mut o, v);
    }
    for &c in classes {
        pu16(&mut o, c);
    }
    o
}

fn make_entry(index: u16, value: u32) -> LookupEntry {
    LookupEntry {
        index,
        digest: NO_DIGEST,
        value,
        only_rtlm: false,
        mask: 0,
        feat_mask: 0,
        stage: 0,
    }
}

fn clear_all_ot_caches(plan: &mut ShapePlan) {
    plan.gsub_digests.clear();
    if let Some(l) = plan.gsub_lig_luts.get_mut() { l.clear(); } else { drop(plan.gsub_lig_luts.set(Default::default())); }
    plan.gpos_digests.clear();
    if let Some(l) = plan.gpos_pair_luts.get_mut() { l.clear(); } else { drop(plan.gpos_pair_luts.set(Default::default())); }
    for e in &mut plan.gsub_lookups {
        e.digest = NO_DIGEST;
    }
    for e in &mut plan.gpos_lookups {
        e.digest = NO_DIGEST;
    }
}

fn build_synth_font(
    num_glyphs: u16,
    cmap: &[(char, u16)],
    gsub: Option<Vec<u8>>,
    gpos: Option<Vec<u8>>,
    gdef: Option<Vec<u8>>,
) -> Vec<u8> {
    let mut tables = base_tables(num_glyphs, cmap, &[]);
    if let Some(t) = gsub {
        tables.push((tags::GSUB, t));
    }
    if let Some(t) = gpos {
        tables.push((tags::GPOS, t));
    }
    if let Some(t) = gdef {
        tables.push((tags::GDEF, t));
    }
    build_sfnt(tables)
}

fn assert_lookup_budget_parity(
    gsub: &Gsub<'_>,
    idx: u16,
    luts: &GsubLigLuts,
    gdef: Option<&Gdef<'_>>,
    input: &[GlyphInfo],
    mask: u32,
    feat_mask: u64,
    only_rtlm: bool,
    max_budget: usize,
    label: &str,
) -> Vec<GlyphInfo> {
    let lut = luts.get(idx).expect(label);
    let digest = gsub.build_context_digest(idx);
    let mut final_out = Vec::new();
    for initial in 0..=max_budget {
        for use_digest in [false, true] {
            let mut g_fast = input.to_vec();
            let mut g_plain = input.to_vec();
            let mut state = GsubRunState::new();
            state.ensure_fresh(&mut g_fast, gdef, None, true);
            let before = snap_gsub(&g_fast);
            let (mut lig_f, mut lig_p) = (1u16, 1u16);
            let (mut ed_f, mut ed_p) = (Vec::new(), Vec::new());
            let (mut b_f, mut b_p) = (initial, initial);
            let d = if use_digest { digest.as_ref() } else { None };
            let mutated = gsub
                .apply_lookup_fast(
                    idx, 1, only_rtlm, mask, feat_mask, d, Some(&state), Some(lut), gdef,
                    OuterContext::EMPTY, &mut g_fast, &mut lig_f, &mut ed_f, 128, &mut b_f,
                )
                .unwrap();
            gsub.apply_lookup(
                idx, 1, only_rtlm, mask, feat_mask, None, gdef, OuterContext::EMPTY, &mut g_plain,
                &mut lig_p, &mut ed_p, 128, &mut b_p,
            )
            .unwrap();
            assert_eq!(b_f, b_p, "{label} initial={initial} use_digest={use_digest}");
            assert_eq!(lig_f, lig_p, "{label} initial={initial} use_digest={use_digest}");
            let after_f = snap_gsub(&g_fast);
            let after_p = snap_gsub(&g_plain);
            assert_eq!(after_f, after_p, "{label} initial={initial} use_digest={use_digest}");
            assert_eq!(mutated, after_f != before, "{label} mutated initial={initial}");
            if initial == max_budget && use_digest {
                final_out = g_fast;
            }
        }
    }
    final_out
}

#[test]
fn glyph_info_size_and_shaper_data_copy() {
    fn assert_copy<T: Copy + Clone + Default + PartialEq + Eq>() {}
    assert_eq!(core::mem::size_of::<GlyphInfo>(), 56);
    assert_copy::<ShaperData>();
}

#[test]
fn gsub_lig_lut_real_font_parity_and_heap_budget() {
    let inter = FontRef::from_data(INTER_REGULAR).unwrap();
    let iv = FontRef::from_data(INTER_VARIABLE).unwrap();
    let plex = FontRef::from_data(IBM_PLEX_MONO).unwrap();
    let iv_bold = ShaperInstance::from_variations(
        &iv,
        [Variation { tag: tags::WGHT, value: 670.0 }],
    );

    let samples = [
        "",
        "a",
        "-",
        "a quick brown fox jumps over the lazy dog",
        "A QUICK BROWN FOX JUMPS OVER THE LAZY DOG 0123456789",
        "N g h n r Nghnr ' $ G L m !36:= puw",
        "a\u{0301} e\u{0302} i\u{0307} i\u{0301} o\u{0308} u\u{0300} A\u{0301} O\u{0308} U\u{0301}",
        "B\u{20DD} B\u{20DE} A\u{20DD} 0\u{20DE} X\u{20DD}Y\u{20DE}",
        "-> => <- <=> ---> ===> != <= >= :: 1\u{2044}2 3\u{2044}4",
        "fi fl ffi ffl -- ++ == // /**/fn main() -> Result<(), E>",
    ];
    let cases: [(&str, &FontRef<'_>, Option<&ShaperInstance>, usize, usize); 4] = [
        ("inter", &inter, None, 5, 8_768),
        ("inter-var", &iv, None, 5, 8_768),
        ("inter-var-670", &iv, Some(&iv_bold), 5, 8_768),
        ("plex-mono", &plex, None, 2, 2_826),
    ];

    for (name, font, inst, want_luts, want_bytes) in cases {
        let data = ShaperData::new(font);
        let dflt = ShaperData::default();
        let shaper = data.shaper(font).instance(inst).build();
        let coords = inst.map_or(&[][..], ShaperInstance::coords);
        for dir in [Direction::Ltr, Direction::Rtl] {
            let plan_fast =
                ShapePlan::for_shaper(&shaper, dir, Some(tags::LATN), None, &[]).unwrap();
            assert!(plan_fast.gsub_lig_luts.get().is_none(), "{name} {dir:?}: lazy before shape");
            let luts = plan_fast.force_gsub_lig_luts(font, &data);
            assert_eq!(luts.len(), want_luts, "{name} {dir:?}");
            assert_eq!(luts.heap_bytes(), want_bytes, "{name} {dir:?}");
            assert!(luts.heap_bytes() <= MAX_LIG_LUT_BYTES, "{name} {dir:?}");
            assert!(luts.for_view(TableView::new(font, Some(&data))).is_some());
            assert!(luts.for_view(TableView::new(font, None)).is_none());
            assert!(luts.for_view(TableView::new(font, Some(&dflt))).is_none());

            let mut plan_plain = plan_fast.clone();
            clear_all_ot_caches(&mut plan_plain);
            let mut buf_f = ShapeBuffer::new();
            let mut buf_p = ShapeBuffer::new();
            for text in samples {
                let chars: Vec<(char, u32)> =
                    text.char_indices().map(|(i, c)| (c, i as u32)).collect();
                for cl in [
                    BufferClusterLevel::MonotoneGraphemes,
                    BufferClusterLevel::MonotoneCharacters,
                ] {
                    plan_fast
                        .shape_unicode_into(
                            font, Some(&data), coords, &chars, cl, &[], &[], &[], None, &mut buf_f,
                        )
                        .unwrap();
                    plan_plain
                        .shape_unicode_into(
                            font, None, coords, &chars, cl, &[], &[], &[], None, &mut buf_p,
                        )
                        .unwrap();
                    assert_eq!(
                        snap_slots(buf_f.raw_slots()),
                        snap_slots(buf_p.raw_slots()),
                        "{name} {dir:?} {cl:?} {text:?}",
                    );
                }
            }
        }
    }

    // Verify exact `[u64; 32]` avoids 512-bit modular false positives on Inter L5 / InterVar L4,
    // and verify Inter L8/L11 still ligate GDEF-unclassified `comp[1]` when `has_marks == false`.
    let inter_data = ShaperData::new(&inter);
    let inter_plan = ShapePlan::for_shaper(
        &inter_data.shaper(&inter).build(), Direction::Ltr, Some(tags::LATN), None, &[],
    ).unwrap();
    let inter_cmap = inter.cmap().unwrap();
    let inter_luts = inter_plan.force_gsub_lig_luts(&inter, &inter_data);
    let l5 = inter_luts.get(5).unwrap();
    assert!(!l5.is_uniform());
    for ch in ['N', 'g', 'h', 'n', 'r'] {
        let gid = inter_cmap.map_codepoint(ch as u32).unwrap();
        assert!(!l5.comp1_may_contain(gid), "Inter L5 false positive on {ch:?}");
    }
    let iv_data = ShaperData::new(&iv);
    let iv_plan = ShapePlan::for_shaper(
        &iv_data.shaper(&iv).build(), Direction::Ltr, Some(tags::LATN), None, &[],
    ).unwrap();
    let iv_cmap = iv.cmap().unwrap();
    let l4 = iv_plan.force_gsub_lig_luts(&iv, &iv_data).get(4).unwrap();
    for ch in [' ', '$', 'G', 'L', 'm'] {
        let gid = iv_cmap.map_codepoint(ch as u32).unwrap();
        assert!(!l4.comp1_may_contain(gid), "InterVariable L4 false positive on {ch:?}");
    }
    assert!(inter_luts.get(8).unwrap().is_uniform());
    assert!(inter_luts.get(11).unwrap().is_uniform());
    let inter_gsub = inter.gsub().unwrap().unwrap();
    let inter_gdef = inter.gdef().unwrap().unwrap();
    assert_eq!(inter_gdef.glyph_class(GlyphId(1901)), GlyphClass::Unclassified);
    assert_eq!(inter_gdef.glyph_class(GlyphId(1902)), GlyphClass::Unclassified);
    let mut probe = vec![slot(65), slot(1902)];
    let mut st = GsubRunState::new();
    st.ensure_fresh(&mut probe, Some(&inter_gdef), None, true);
    assert_eq!(st.cached_marks(), Some(false));
    let out8 = assert_lookup_budget_parity(
        &inter_gsub, 8, inter_luts, Some(&inter_gdef), &[slot(65), slot(1902)],
        0, 0, false, 16, "inter L8",
    );
    assert_eq!(out8.len(), 1);
    let out11 = assert_lookup_budget_parity(
        &inter_gsub, 11, inter_luts, Some(&inter_gdef), &[slot(65), slot(1901)],
        0, 0, false, 16, "inter L11",
    );
    assert_eq!(out11.len(), 1);
}

#[test]
fn gsub_lig_lut_exact_budget_parity() {
    // Lookup 0: uniform 1-subtable (1 lig each).
    let s_uni = lig_sub(&cov1(&[1, 2]), &[vec![lig2(10, 5)], vec![lig2(11, 6)]]);
    // Lookup 1: 2 overlapping subtables (per-glyph cost: gid 1 -> 2+2+1=5, gid 2 -> 2+1=3).
    let s_a = lig_sub(&cov1(&[1, 2]), &[vec![lig2(10, 5), lig2(12, 7)], vec![lig2(11, 6)]]);
    let s_b = lig_sub(&cov1(&[1]), &[vec![lig2(13, 8)]]);
    // Lookup 2: Extension wrapping 2 ligature subtables.
    let e_a = ext_sub(GSUB_LIGATURE, &s_a);
    let e_b = ext_sub(GSUB_LIGATURE, &s_b);
    // Lookup 3: Coverage format 2 (2..=4) + 1-component and 0-component ligatures (never match).
    let s_c2 = lig_sub(
        &cov2(&[(2, 4, 0)]),
        &[
            vec![(20, 1, vec![]), lig2(21, 9)],
            vec![(22, 0, vec![])],
            vec![(23, 3, vec![9, 10])],
        ],
    );
    // Lookup 4: high GIDs (>= 2048) in both coverage and comp[1].
    let s_hi = lig_sub(&cov1(&[1, 2100]), &[vec![lig2(30, 2105)], vec![lig2(31, 4)]]);
    // Lookup 5: overflow sentinel (`lig_count = 260 >= 255`) on gid 1, `lig_count = 2` on gid 2.
    let many: Vec<(u16, u16, Vec<u16>)> = (0..260u16).map(|i| lig2(100 + i, 500 + i)).collect();
    let s_ovf = lig_sub(&cov1(&[1, 2]), &[many, vec![lig2(40, 5), lig2(41, 6)]]);
    // Lookup 6: IGNORE_MARKS, Lookup 7: IGNORE_BASE_GLYPHS, Lookup 8: IGNORE_LIGATURES.
    let s_flag = lig_sub(&cov1(&[1, 4]), &[vec![(50, 2, vec![6])], vec![(51, 3, vec![6, 7])]]);

    let lookups = vec![
        build_lookup(GSUB_LIGATURE, &[&s_uni]),
        build_lookup(GSUB_LIGATURE, &[&s_a, &s_b]),
        build_lookup(GSUB_EXTENSION, &[&e_a, &e_b]),
        build_lookup(GSUB_LIGATURE, &[&s_c2]),
        build_lookup(GSUB_LIGATURE, &[&s_hi]),
        build_lookup(GSUB_LIGATURE, &[&s_ovf]),
        build_lookup_flag(GSUB_LIGATURE, lookup_flag::IGNORE_MARKS, &[&s_flag]),
        build_lookup_flag(GSUB_LIGATURE, lookup_flag::IGNORE_BASE_GLYPHS, &[&s_flag]),
        build_lookup_flag(GSUB_LIGATURE, lookup_flag::IGNORE_LIGATURES, &[&s_flag]),
    ];
    let gsub_raw = build_layout_langs(
        tags::DFLT, &[0], &[], &[(tags::LIGA, &[0, 1, 2, 3, 4, 5, 6, 7, 8])], &lookups,
    );
    // GDEF classes: 1=Base, 2=Base, 3=Mark, 4=Ligature, 5=Mark, 6=Base, 7=Ligature.
    let gdef_raw = gdef_class_def1(1, &[1, 1, 3, 2, 3, 1, 2]);
    let sfnt = build_synth_font(2200, &[], Some(gsub_raw), None, Some(gdef_raw));
    let font = FontRef::from_data(&sfnt).unwrap();
    let data = ShaperData::new(&font);
    let gsub = font.gsub().unwrap().unwrap();
    let gdef = font.gdef().unwrap().unwrap();
    let entries: Vec<LookupEntry> = (0..9u16).map(|i| make_entry(i, 1)).collect();
    let luts = GsubLigLuts::build(Some(gsub), TableView::new(&font, Some(&data)), None, &entries)
        .unwrap();
    assert!(luts.get(0).unwrap().is_uniform());
    assert!(!luts.get(1).unwrap().is_uniform());
    assert!(luts.get(2).is_some());
    assert!(luts.get(3).is_some());
    assert!(luts.get(4).is_some());
    assert!(luts.get(5).is_some());
    // Lookup 0 has `cov_has_high == false`, so even `gid 2100` gets exact cost 1.
    assert_eq!(luts.get(0).unwrap().exact_miss_cost(GlyphId(2100)), Some(1));
    assert_eq!(luts.get(4).unwrap().exact_miss_cost(GlyphId(2100)), None);
    assert_eq!(luts.get(5).unwrap().exact_miss_cost(GlyphId(1)), None);
    assert_eq!(luts.get(5).unwrap().exact_miss_cost(GlyphId(2)), Some(3));

    for idx in 0..=5u16 {
        let cap = if idx == 5 { 275 } else { 24 };
        for seq in [
            vec![slot(1)],
            vec![slot(99)],
            vec![slot(1), slot(2), slot(99)],
            vec![slot(1), slot(5), slot(2), slot(6)],
            vec![slot(1), slot(8), slot(2), slot(9), slot(10)],
            vec![slot(3), slot(9), slot(4), slot(9), slot(10)],
            vec![slot(1), slot(2105), slot(2100), slot(4), slot(2150)],
        ] {
            assert_lookup_budget_parity(&gsub, idx, &luts, Some(&gdef), &seq, 0, 0, false, cap, "std");
        }
    }

    // 0- and 1-component ligatures never match, while still consuming exact budget.
    let mut g_one = vec![slot(3), slot(9)];
    let (mut lig_id, mut edits, mut budget) = (1u16, Vec::new(), 10usize);
    gsub.apply_lookup(
        3, 1, false, 0, 0, None, Some(&gdef), OuterContext::EMPTY, &mut g_one, &mut lig_id,
        &mut edits, 32, &mut budget,
    ).unwrap();
    assert_eq!(g_one.len(), 2);
    // gid 3: 1 (subtable) + 1 (0-comp lig) = 2; gid 9 (uncovered): 1 -> total 3.
    assert_eq!(budget, 7);
    let mut g_one_comp = vec![slot(2), slot(88)];
    let mut b_one = 10usize;
    gsub.apply_lookup(
        3, 1, false, 0, 0, None, Some(&gdef), OuterContext::EMPTY, &mut g_one_comp, &mut lig_id,
        &mut edits, 32, &mut b_one,
    ).unwrap();
    assert_eq!(g_one_comp.len(), 2);
    // gid 2: 1 (subtable) + 1 (1-comp lig) + 1 (2-comp miss) = 3; gid 88: 1 -> total 4.
    assert_eq!(b_one, 6);

    // 3-component ligature via coverage format 2 and hoisted `first_next`.
    let out_tri = assert_lookup_budget_parity(
        &gsub, 3, &luts, Some(&gdef), &[slot(4), slot(9), slot(10)], 0, 0, false, 16, "tri",
    );
    assert_eq!(out_tri.len(), 1);
    assert_eq!(out_tri[0].gid.0, 23);

    // Lookup flags (note: build_synth_font capped at 16 KiB so build dedicated LUTs for 6..=8).
    let flag_entries: Vec<LookupEntry> = (6..=8u16).map(|i| make_entry(i, 1)).collect();
    let flag_luts =
        GsubLigLuts::build(Some(gsub), TableView::new(&font, Some(&data)), None, &flag_entries)
            .unwrap();
    let flag_seq = vec![slot(1), slot(3), slot(6), slot(4), slot(5), slot(6), slot(7)];
    for idx in 6..=8u16 {
        assert_lookup_budget_parity(
            &gsub, idx, &flag_luts, Some(&gdef), &flag_seq, 0, 0, false, 24, "flag",
        );
    }

    // Masked / skipped / syllable-mismatched / non-rtlm slots.
    let masked = vec![
        GlyphInfo { gid: GlyphId(1), mask: 1, feat_mask: 2, syllable: 1, allow_rtlm: true, ..GlyphInfo::default() },
        GlyphInfo { gid: GlyphId(5), mask: 1, feat_mask: 2, syllable: 2, allow_rtlm: true, ..GlyphInfo::default() },
        GlyphInfo { gid: GlyphId(2), mask: 0, feat_mask: 2, syllable: 1, allow_rtlm: true, ..GlyphInfo::default() },
        GlyphInfo { gid: GlyphId(1), mask: 1, feat_mask: 0, syllable: 1, allow_rtlm: false, ..GlyphInfo::default() },
    ];
    let out_m = assert_lookup_budget_parity(
        &gsub, 1, &luts, Some(&gdef), &masked, 1, 2, true, 24, "masked",
    );
    assert_eq!(out_m.len(), 4);
}

#[test]
fn gsub_lig_lut_mutation_refreshes_run_mask_and_gdef() {
    // 1. SingleSubst synthesizes `comp[1]` (Base 2 -> Mark 3) -> LigatureSubst (1, 3) -> 4;
    //    also SingleSubst (5 -> 3) lets IGNORE_MARKS LigatureSubst (6, 7) -> 8 match across it;
    //    also GPOS PairPos with IGNORE_MARKS pairs (1, 7) across newly synthesized Mark 3.
    let l0 = build_lookup(GSUB_SINGLE, &[&gsub_single2(&[2, 5], &[3, 3])]);
    let l1 = build_lookup(GSUB_LIGATURE, &[&lig_sub(&cov1(&[1]), &[vec![lig2(4, 3)]])]);
    let l2 = build_lookup_flag(
        GSUB_LIGATURE,
        lookup_flag::IGNORE_MARKS,
        &[&lig_sub(&cov1(&[6]), &[vec![lig2(8, 7)]])],
    );
    // MultipleSubst (9 -> [1, 3]) -> LigatureSubst (1, 3) -> 4 on a 1-glyph run.
    let l3 = build_lookup(GSUB_MULTIPLE, &[&gsub_multiple(9, &[1, 3])]);
    let l4 = build_lookup(GSUB_LIGATURE, &[&lig_sub(&cov1(&[1]), &[vec![lig2(4, 3)]])]);
    // ReverseChainSubst (10 -> 3) -> LigatureSubst (1, 3) -> 4.
    let l5 = build_lookup(GSUB_REVERSE_CHAIN, &[&gsub_reverse_chain_simple(10, 3)]);
    let l6 = build_lookup(GSUB_LIGATURE, &[&lig_sub(&cov1(&[1]), &[vec![lig2(4, 3)]])]);

    let gsub_raw = build_layout_langs(
        tags::DFLT, &[0], &[], &[(tags::LIGA, &[0, 1, 2, 3, 4, 5, 6])],
        &[l0, l1, l2, l3, l4, l5, l6],
    );
    let gpos_raw = build_layout_langs(
        tags::DFLT,
        &[0],
        &[],
        &[(tags::KERN, &[0])],
        &[build_lookup_flag(GPOS_PAIR, lookup_flag::IGNORE_MARKS, &[&pair_fmt1_xadv(1, 7, -40)])],
    );
    // 1..=10 are Base except 3=Mark, 4=Ligature, 8=Ligature.
    let gdef_raw = gdef_class_def1(1, &[1, 1, 3, 2, 1, 1, 1, 2, 1, 1]);
    let cmap = [
        ('a', 1), ('b', 2), ('m', 3), ('d', 5), ('e', 6), ('c', 7), ('x', 9), ('y', 10),
    ];
    let sfnt = build_synth_font(12, &cmap, Some(gsub_raw), Some(gpos_raw), Some(gdef_raw.clone()));
    let font = FontRef::from_data(&sfnt).unwrap();
    let data = ShaperData::new(&font);
    let shaper = data.shaper(&font).build();
    let plan = ShapePlan::for_shaper(&shaper, Direction::Ltr, Some(tags::DFLT), None, &[]).unwrap();
    let mut plan_plain = plan.clone();
    clear_all_ot_caches(&mut plan_plain);

    for (text, want_gids) in [
        ("ab", vec![4u16]),
        ("edc", vec![8, 3]),
        ("x", vec![4]),
        ("ay", vec![4]),
    ] {
        let chars: Vec<(char, u32)> = text.char_indices().map(|(i, c)| (c, i as u32)).collect();
        let (mut bf, mut bp) = (ShapeBuffer::new(), ShapeBuffer::new());
        plan.shape_unicode_into(
            &font, Some(&data), &[], &chars, BufferClusterLevel::MonotoneCharacters,
            &[], &[], &[], None, &mut bf,
        ).unwrap();
        plan_plain.shape_unicode_into(
            &font, None, &[], &chars, BufferClusterLevel::MonotoneCharacters,
            &[], &[], &[], None, &mut bp,
        ).unwrap();
        assert_eq!(snap_slots(bf.raw_slots()), snap_slots(bp.raw_slots()), "{text}");
        let got: Vec<u16> = bf.raw_slots().iter().map(|g| g.gid.0).collect();
        assert_eq!(got, want_gids, "{text}");
    }

    // Verify GPOS `IGNORE_MARKS` sees fresh `gdef_class` = Mark after `SingleSubst` (`5 -> 3`).
    let gsub_gpos_raw = build_layout_langs(
        tags::DFLT,
        &[0],
        &[],
        &[(tags::LIGA, &[0])],
        &[build_lookup(GSUB_SINGLE, &[&gsub_single2(&[5], &[3])])],
    );
    let gpos_raw2 = build_layout_langs(
        tags::DFLT,
        &[0],
        &[],
        &[(tags::KERN, &[0])],
        &[build_lookup_flag(GPOS_PAIR, lookup_flag::IGNORE_MARKS, &[&pair_fmt1_xadv(1, 7, -40)])],
    );
    let sfnt2 = build_synth_font(
        10, &[('a', 1), ('d', 5), ('c', 7)], Some(gsub_gpos_raw), Some(gpos_raw2), Some(gdef_raw.clone()),
    );
    let font2 = FontRef::from_data(&sfnt2).unwrap();
    let data2 = ShaperData::new(&font2);
    let shaper2 = data2.shaper(&font2).build();
    let mut ub = UnicodeBuffer::new();
    ub.push_str("adc");
    let gb = shaper2.shape(ub, ShapeOptions::new());
    assert_eq!(gb.glyph_positions()[0].x_advance, 460);

    // 2. AlternateSubst via `run_stage` refreshes state before subsequent LigatureSubst.
    let alt_gsub_raw = build_layout_langs(
        tags::DFLT,
        &[0],
        &[],
        &[(tags::LIGA, &[0, 1])],
        &[
            build_lookup(GSUB_ALTERNATE, &[&gsub_alternate(1, &[2])]),
            build_lookup(GSUB_LIGATURE, &[&lig_sub(&cov1(&[2]), &[vec![lig2(4, 3)]])]),
        ],
    );
    let alt_sfnt = build_synth_font(8, &[], Some(alt_gsub_raw), None, Some(gdef_raw.clone()));
    let alt_font = FontRef::from_data(&alt_sfnt).unwrap();
    let alt_data = ShaperData::new(&alt_font);
    let alt_gsub = alt_font.gsub().unwrap().unwrap();
    let alt_entries = [make_entry(0, 1), make_entry(1, 1)];
    let alt_luts = GsubLigLuts::build(
        Some(alt_gsub), TableView::new(&alt_font, Some(&alt_data)), None, &alt_entries,
    ).unwrap();
    let mut state = GsubRunState::new();
    let mut glyphs = vec![slot(1), slot(3)];
    let (mut lig_id, mut edits, mut budget) = (1u16, Vec::new(), 64usize);
    alt_gsub
        .run_stage(
            &alt_entries, 0..=0, false, &[], Some(&alt_luts), &mut state, None, None,
            OuterContext::EMPTY, &mut glyphs, &mut lig_id, &mut edits, 32, &mut budget,
        )
        .unwrap();
    assert_eq!(glyphs.iter().map(|g| g.gid.0).collect::<Vec<_>>(), vec![4]);
    assert!(state.cached_marks().is_none());

    // 3. Nested Context format-3 lookup mutating Base -> Mark invalidates `cached_marks` mid-lookup.
    let c0 = cov1(&[1]);
    let c1 = cov1(&[2]);
    let c2 = cov1(&[6]);
    let ctx_raw = build_layout_langs(
        tags::DFLT,
        &[0],
        &[],
        &[(tags::LIGA, &[0])],
        &[
            build_lookup(GSUB_CONTEXT, &[&ctx_fmt3(&[&c0, &c1, &c2], &[(1, 1), (0, 2)])]),
            build_lookup(GSUB_SINGLE, &[&gsub_single2(&[2], &[3])]),
            build_lookup_flag(
                GSUB_LIGATURE,
                lookup_flag::IGNORE_MARKS,
                &[&lig_sub(&cov1(&[1]), &[vec![lig2(8, 6)]])],
            ),
        ],
    );
    let ctx_sfnt = build_synth_font(10, &[], Some(ctx_raw), None, Some(gdef_raw));
    let ctx_font = FontRef::from_data(&ctx_sfnt).unwrap();
    let ctx_gsub = ctx_font.gsub().unwrap().unwrap();
    let ctx_gdef = ctx_font.gdef().unwrap().unwrap();
    let mut ctx_glyphs = vec![slot(1), slot(2), slot(6)];
    let mut ctx_state = GsubRunState::new();
    ctx_state.ensure_fresh(&mut ctx_glyphs, Some(&ctx_gdef), None, true);
    assert_eq!(ctx_state.cached_marks(), Some(false));
    let (mut lig_id, mut edits, mut budget) = (1u16, Vec::new(), 64usize);
    let mutated = ctx_gsub
        .apply_lookup_fast(
            0, 1, false, 0, 0, None, Some(&ctx_state), None, Some(&ctx_gdef), OuterContext::EMPTY,
            &mut ctx_glyphs, &mut lig_id, &mut edits, 32, &mut budget,
        )
        .unwrap();
    assert!(mutated);
    assert_eq!(ctx_glyphs.iter().map(|g| g.gid.0).collect::<Vec<_>>(), vec![8, 3]);
}

#[test]
fn gsub_lig_lut_sig_cap_and_fail_open_guards() {
    // 1. Mismatched `gsub_sig` on equal-length `GSUB` tables fails closed.
    let make_pair = |comp1: u16, lig_gid: u16| {
        let sub = lig_sub(&cov1(&[1]), &[vec![lig2(lig_gid, comp1)]]);
        let gsub = build_layout_langs(
            tags::DFLT, &[0], &[], &[(tags::LIGA, &[0])], &[build_lookup(GSUB_LIGATURE, &[&sub])],
        );
        build_synth_font(8, &[('a', 1), ('b', 2)], Some(gsub), None, None)
    };
    let bytes_a = make_pair(3, 4);
    let bytes_b = make_pair(2, 5);
    let font_a = FontRef::from_data(&bytes_a).unwrap();
    let font_b = FontRef::from_data(&bytes_b).unwrap();
    assert_eq!(
        font_a.table_record(tags::GSUB).unwrap().length,
        font_b.table_record(tags::GSUB).unwrap().length,
    );
    let data_a = ShaperData::new(&font_a);
    let data_b = ShaperData::new(&font_b);
    let plan_a = ShapePlan::for_shaper(
        &data_a.shaper(&font_a).build(), Direction::Ltr, Some(tags::DFLT), None, &[],
    ).unwrap();
    let plan_b = ShapePlan::for_shaper(
        &data_b.shaper(&font_b).build(), Direction::Ltr, Some(tags::DFLT), None, &[],
    ).unwrap();
    let luts_a = plan_a.force_gsub_lig_luts(&font_a, &data_a);
    assert_eq!(luts_a.len(), 1);
    assert!(luts_a.for_view(TableView::new(&font_a, Some(&data_a))).is_some());
    assert!(luts_a.for_view(TableView::new(&font_b, Some(&data_b))).is_none());
    let mut ub = UnicodeBuffer::new();
    ub.push_str("ab");
    let gb_m = data_b.shaper(&font_b).build().shape(ub.clone(), ShapeOptions::new().plan(Some(&plan_a)));
    let gb_e = data_b.shaper(&font_b).build().shape(ub, ShapeOptions::new().plan(Some(&plan_b)));
    assert_eq!(gb_m.glyph_infos(), gb_e.glyph_infos());
    assert_eq!(gb_m.glyph_infos()[0].glyph_id, 5);

    // 2. Oversized `GSUB` (> 2 MiB) returns `None` from `hash_table` and fails closed.
    let sub = lig_sub(&cov1(&[1]), &[vec![lig2(5, 2)]]);
    let mut big_gsub = build_layout_langs(
        tags::DFLT, &[0], &[], &[(tags::LIGA, &[0])], &[build_lookup(GSUB_LIGATURE, &[&sub])],
    );
    big_gsub.resize(2 * 1024 * 1024 + 1, 0);
    assert!(hash_table(&big_gsub).is_none());
    let big_sfnt = build_synth_font(8, &[('a', 1), ('b', 2)], Some(big_gsub), None, None);
    let big_font = FontRef::from_data(&big_sfnt).unwrap();
    let big_data = ShaperData::new(&big_font);
    assert!(big_data.gsub_sig.is_none());
    let big_plan = ShapePlan::for_shaper(
        &big_data.shaper(&big_font).build(), Direction::Ltr, Some(tags::DFLT), None, &[],
    ).unwrap();
    let big_luts = big_plan.force_gsub_lig_luts(&big_font, &big_data);
    assert_eq!(big_luts.len(), 0);
    assert!(big_luts.for_view(TableView::new(&big_font, Some(&big_data))).is_none());
    let mut ub = UnicodeBuffer::new();
    ub.push_str("ab");
    let gb_big = big_data.shaper(&big_font).build().shape(ub, ShapeOptions::new().plan(Some(&big_plan)));
    assert_eq!(gb_big.glyph_infos().len(), 1);
    assert_eq!(gb_big.glyph_infos()[0].glyph_id, 5);

    // 3. Malformed / mixed / out-of-bounds / oversized-entry tables fail open.
    let mut bad_fmt = sub.clone();
    bad_fmt[1] = 2;
    let mut null_cov = sub.clone();
    null_cov[2] = 0;
    null_cov[3] = 0;
    let unsorted_cov = lig_sub(&cov1(&[3, 1]), &[vec![lig2(4, 2)], vec![lig2(5, 2)]]);
    let mixed_ext = build_lookup(
        GSUB_EXTENSION,
        &[&ext_sub(GSUB_LIGATURE, &sub), &ext_sub(GSUB_SINGLE, &gsub_single2(&[1], &[2]))],
    );
    let nine_subs = build_lookup(GSUB_LIGATURE, &[sub.as_slice(); 9]);
    let oob_comp1 = lig_sub(&cov1(&[1]), &[vec![lig2(4, 100)]]);
    // 32 covered glyphs sharing one 129-ligature set -> 4128 > 4096 total ligature entries.
    let gids32: Vec<u16> = (1..=32).collect();
    let cov32 = cov1(&gids32);
    let mut set129 = Vec::new();
    pu16(&mut set129, 129);
    for i in 0..129usize {
        pu16(&mut set129, (2 + 129 * 2 + i * 6) as u16);
    }
    for _ in 0..129 {
        pu16(&mut set129, 6);
        pu16(&mut set129, 2);
        pu16(&mut set129, 5);
    }
    let mut huge_ligs = Vec::new();
    pu16(&mut huge_ligs, 1);
    let cov_off = (6 + 32 * 2) as u16;
    pu16(&mut huge_ligs, cov_off);
    pu16(&mut huge_ligs, 32);
    let set_off = cov_off + cov32.len() as u16;
    for _ in 0..32 {
        pu16(&mut huge_ligs, set_off);
    }
    huge_ligs.extend_from_slice(&cov32);
    huge_ligs.extend_from_slice(&set129);

    for bad_lookup in [
        build_lookup(GSUB_LIGATURE, &[&bad_fmt]),
        build_lookup(GSUB_LIGATURE, &[&null_cov]),
        build_lookup(GSUB_LIGATURE, &[&unsorted_cov]),
        mixed_ext,
        nine_subs,
        build_lookup(GSUB_LIGATURE, &[&oob_comp1]),
        build_lookup(GSUB_LIGATURE, &[&huge_ligs]),
    ] {
        let raw = build_layout_langs(tags::DFLT, &[0], &[], &[(tags::LIGA, &[0])], &[bad_lookup]);
        let sf = build_synth_font(16, &[], Some(raw), None, None);
        let f = FontRef::from_data(&sf).unwrap();
        let d = ShaperData::new(&f);
        let p = ShapePlan::for_shaper(
            &d.shaper(&f).build(), Direction::Ltr, Some(tags::DFLT), None, &[],
        ).unwrap();
        assert_eq!(p.force_gsub_lig_luts(&f, &d).len(), 0);
    }

    // 4. `MAX_LIG_LUT_BYTES` (16 KiB) caps retained `PerGlyph` lookups (6 * 2560 = 15,360 <= 16,384).
    let per_glyph = lig_sub(&cov1(&[1, 2]), &[vec![lig2(10, 5)], vec![lig2(11, 5), lig2(12, 6)]]);
    let ten_lookups: Vec<Vec<u8>> = (0..10).map(|_| build_lookup(GSUB_LIGATURE, &[&per_glyph])).collect();
    let ten_gsub = build_layout_langs(
        tags::DFLT, &[0], &[], &[(tags::LIGA, &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9])], &ten_lookups,
    );
    let ten_sf = build_synth_font(2048, &[], Some(ten_gsub), None, None);
    let ten_font = FontRef::from_data(&ten_sf).unwrap();
    let ten_data = ShaperData::new(&ten_font);
    let ten_plan = ShapePlan::for_shaper(
        &ten_data.shaper(&ten_font).build(), Direction::Ltr, Some(tags::DFLT), None, &[],
    ).unwrap();
    let ten_luts = ten_plan.force_gsub_lig_luts(&ten_font, &ten_data);
    assert_eq!(ten_luts.len(), 6);
    assert_eq!(ten_luts.heap_bytes(), 15_360);
    assert!(ten_luts.heap_bytes() <= MAX_LIG_LUT_BYTES);

    // 5. `DIGEST_MIN_SUBTABLES = 4` remains unchanged for format-3 contextual lookups.
    let c0 = cov1(&[1]);
    let ctx_gsub = build_layout_langs(
        tags::DFLT,
        &[0],
        &[],
        &[(tags::LIGA, &[0])],
        &[build_lookup(GSUB_CONTEXT, &[&ctx_fmt3(&[&c0], &[])])],
    );
    let ctx_sf = build_synth_font(8, &[], Some(ctx_gsub), None, None);
    let ctx_font = FontRef::from_data(&ctx_sf).unwrap();
    let ctx_data = ShaperData::new(&ctx_font);
    let ctx_plan = ShapePlan::for_shaper(
        &ctx_data.shaper(&ctx_font).build(), Direction::Ltr, Some(tags::DFLT), None, &[],
    ).unwrap();
    assert_eq!(ctx_plan.gsub_digests.len(), 0);
}

#[test]
fn lazy_luts_skip_single_glyph_and_mismatch_first_stays_0ulp() {
    let inter = FontRef::from_data(INTER_REGULAR).unwrap();
    let data = ShaperData::new(&inter);
    let shaper = data.shaper(&inter).build();
    let plan = ShapePlan::for_shaper(&shaper, Direction::Ltr, Some(tags::LATN), None, &[]).unwrap();
    assert!(plan.gsub_lig_luts.get().is_none());
    assert!(plan.gpos_pair_luts.get().is_none());
    for s in ["", "A", ":"] {
        let mut ub = UnicodeBuffer::new();
        ub.set_direction(Direction::Ltr);
        ub.set_script(tags::LATN);
        ub.push_str(s);
        let _ = shaper.shape(ub, ShapeOptions::new().plan(Some(&plan)));
        assert!(plan.gsub_lig_luts.get().is_none(), "single glyph {s:?} must not init gsub LUT");
        assert!(plan.gpos_pair_luts.get().is_none(), "single glyph {s:?} must not init gpos LUT");
    }
    let mut ub = UnicodeBuffer::new();
    ub.set_direction(Direction::Ltr);
    ub.set_script(tags::LATN);
    ub.push_str("AV");
    let _ = shaper.shape(ub, ShapeOptions::new().plan(Some(&plan)));
    assert!(plan.gsub_lig_luts.get().is_some());
    assert!(plan.gpos_pair_luts.get().is_none(), "gpos LUT waits for 128-glyph warmup");
    let mut warm = UnicodeBuffer::new();
    warm.set_direction(Direction::Ltr);
    warm.set_script(tags::LATN);
    for _ in 0..63 { warm.push_str("AV"); }
    drop(shaper.shape(warm, ShapeOptions::new().plan(Some(&plan))));
    assert!(plan.gpos_pair_luts.get().is_some());

    // Even when `gsub_digests.sig()` is `None` (no contextual lookups), shaping a mismatched font
    // first must tag the lazily built LUT with that font's own `gsub_sig` and stay 0-ULP on font_a.
    let make_pair = |comp1: u16, lig_gid: u16| {
        let sub = lig_sub(&cov1(&[1]), &[vec![lig2(lig_gid, comp1)]]);
        let gsub = build_layout_langs(
            tags::DFLT, &[0], &[], &[(tags::LIGA, &[0])], &[build_lookup(GSUB_LIGATURE, &[&sub])],
        );
        build_synth_font(8, &[('a', 1), ('b', 2)], Some(gsub), None, None)
    };
    let (ba, bb) = (make_pair(3, 4), make_pair(2, 5));
    let (fa, fb) = (FontRef::from_data(&ba).unwrap(), FontRef::from_data(&bb).unwrap());
    let (da, db) = (ShaperData::new(&fa), ShaperData::new(&fb));
    let pa = ShapePlan::for_shaper(&da.shaper(&fa).build(), Direction::Ltr, Some(tags::DFLT), None, &[]).unwrap();
    assert!(pa.gsub_digests.sig().is_some() && pa.gsub_lig_luts.get().is_none());
    let mut ub = UnicodeBuffer::new();
    ub.push_str("ab");
    let _ = db.shaper(&fb).build().shape(ub.clone(), ShapeOptions::new().plan(Some(&pa)));
    assert!(pa.gsub_lig_luts.get().is_none(), "mismatched font_b must not poison plan_a");
    let ga = da.shaper(&fa).build().shape(ub, ShapeOptions::new().plan(Some(&pa)));
    assert_eq!(ga.glyph_infos().iter().map(|g| g.glyph_id).collect::<Vec<_>>(), vec![1, 2]);
    assert!(pa.gsub_lig_luts.get().is_some());

    // Saturated 513-gid coverage (`> DIGEST_MAX_COVERAGE_ENTRIES`) leaves `gsub_digests.sig()` as
    // `None`; shaping mismatched font_b first must still leave `gsub_lig_luts` unpoisoned.
    let make_sat = |comp1: u16, lig_gid: u16| {
        let sub = lig_sub(&cov2(&[(1, 513, 0)]), &vec![vec![lig2(lig_gid, comp1)]; 513]);
        let gsub = build_layout_langs(
            tags::DFLT, &[0], &[], &[(tags::LIGA, &[0])], &[build_lookup(GSUB_LIGATURE, &[&sub])],
        );
        build_synth_font(600, &[('a', 1), ('b', 2)], Some(gsub), None, None)
    };
    let (sa, sb) = (make_sat(3, 4), make_sat(2, 5));
    let (fsa, fsb) = (FontRef::from_data(&sa).unwrap(), FontRef::from_data(&sb).unwrap());
    let (dsa, dsb) = (ShaperData::new(&fsa), ShaperData::new(&fsb));
    let psa = ShapePlan::for_shaper(&dsa.shaper(&fsa).build(), Direction::Ltr, Some(tags::DFLT), None, &[]).unwrap();
    assert!(psa.gsub_digests.sig().is_none() && psa.gsub_lig_luts.get().is_none());
    let mut ub = UnicodeBuffer::new();
    ub.push_str("ab");
    let gsb = dsb.shaper(&fsb).build().shape(ub.clone(), ShapeOptions::new().plan(Some(&psa)));
    assert_eq!(gsb.glyph_infos().iter().map(|g| g.glyph_id).collect::<Vec<_>>(), vec![5]);
    assert!(psa.gsub_lig_luts.get().is_none(), "mismatched font_b must not poison plan with None digest sig");
    let gsa = dsa.shaper(&fsa).build().shape(ub, ShapeOptions::new().plan(Some(&psa)));
    assert_eq!(gsa.glyph_infos().iter().map(|g| g.glyph_id).collect::<Vec<_>>(), vec![1, 2]);
    assert_eq!(psa.gsub_lig_luts.get().expect("plan_a LUT populated on font_a").len(), 1);
}
