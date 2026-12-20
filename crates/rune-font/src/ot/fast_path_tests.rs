use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use super::buffer::{BufferClusterLevel, UnicodeBuffer, Variation, populate_glyphs};
use super::context::OuterContext;
use super::digest::{FirstGlyphDigest, NO_DIGEST};
use super::gdef::{Gdef, GlyphClass};
use super::gpos::Gpos;
use super::layout::{GlyphInfo, lookup_flag};
use super::parity_tests::{
    base_tables, build_layout_langs, build_lookup, build_sfnt, cov1, gsub_single2, pi16, pu16, pu32,
};
use super::shape::{Direction, ShapeBuffer, ShapePlan};
use super::shaper::{ShapeOptions, ShaperData, ShaperInstance, TableView};
use crate::be::{F2Dot14, GlyphId, round_f32_to_i32, tags};
use crate::sfnt::FontRef;

const INTER_REGULAR: &[u8] = include_bytes!("../../../rune-text-fonts/assets/Inter-Regular.ttf");
const IBM_PLEX_MONO: &[u8] =
    include_bytes!("../../../rune-text-fonts/assets/IBMPlexMono-Regular.ttf");
const INTER_VARIABLE: &[u8] =
    include_bytes!("../../../../themes/opencode/assets/fonts/InterVariable.ttf");

const VF_X_ADV: u16 = 0x0004;

type SlotSnap = (u16, u32, u32, u32, u32, u32);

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

fn pu24(o: &mut Vec<u8>, v: u32) {
    o.extend_from_slice(&[(v >> 16) as u8, (v >> 8) as u8, v as u8]);
}

fn build_lookup_flag(ltype: u16, flag: u16, subs: &[&[u8]]) -> Vec<u8> {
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

fn build_lookup_mfs(ltype: u16, flag: u16, mfs: u16, subs: &[&[u8]]) -> Vec<u8> {
    let mut o = Vec::new();
    pu16(&mut o, ltype);
    pu16(&mut o, flag);
    pu16(&mut o, subs.len() as u16);
    let mut off = 8 + subs.len() * 2;
    for s in subs {
        pu16(&mut o, off as u16);
        off += s.len();
    }
    pu16(&mut o, mfs);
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

fn single_pos1(gids: &[u16], dx: i16) -> Vec<u8> {
    let mut o = Vec::new();
    pu16(&mut o, 1);
    pu16(&mut o, 8);
    pu16(&mut o, VF_X_ADV);
    pi16(&mut o, dx);
    o.extend_from_slice(&cov1(gids));
    o
}

fn single_pos2(gids: &[u16], dxs: &[i16]) -> Vec<u8> {
    let mut o = Vec::new();
    pu16(&mut o, 2);
    pu16(&mut o, (8 + dxs.len() * 2) as u16);
    pu16(&mut o, VF_X_ADV);
    pu16(&mut o, dxs.len() as u16);
    for &dx in dxs {
        pi16(&mut o, dx);
    }
    o.extend_from_slice(&cov1(gids));
    o
}

fn pair_fmt1_xadv(sets: &[(u16, &[(u16, i16)])]) -> Vec<u8> {
    let firsts: Vec<u16> = sets.iter().map(|&(g, _)| g).collect();
    let cov = cov1(&firsts);
    let cov_off = 10 + sets.len() * 2;
    let mut o = Vec::new();
    pu16(&mut o, 1);
    pu16(&mut o, cov_off as u16);
    pu16(&mut o, VF_X_ADV);
    pu16(&mut o, 0);
    pu16(&mut o, sets.len() as u16);
    let mut ps_off = cov_off + cov.len();
    for &(_, entries) in sets {
        pu16(&mut o, ps_off as u16);
        ps_off += 2 + entries.len() * 4;
    }
    o.extend_from_slice(&cov);
    for &(_, entries) in sets {
        pu16(&mut o, entries.len() as u16);
        for &(second, dx) in entries {
            pu16(&mut o, second);
            pi16(&mut o, dx);
        }
    }
    o
}

fn pair_fmt2_xadv(
    firsts: &[u16],
    cd1: &[u8],
    cd2: &[u8],
    c1_count: u16,
    c2_count: u16,
    records: &[i16],
) -> Vec<u8> {
    let cov = cov1(firsts);
    let cov_off = 16 + records.len() * 2;
    let cd1_off = cov_off + cov.len();
    let cd2_off = cd1_off + cd1.len();
    let mut o = Vec::new();
    pu16(&mut o, 2);
    pu16(&mut o, cov_off as u16);
    pu16(&mut o, VF_X_ADV);
    pu16(&mut o, 0);
    pu16(&mut o, cd1_off as u16);
    pu16(&mut o, cd2_off as u16);
    pu16(&mut o, c1_count);
    pu16(&mut o, c2_count);
    for &d in records {
        pi16(&mut o, d);
    }
    o.extend_from_slice(&cov);
    o.extend_from_slice(cd1);
    o.extend_from_slice(cd2);
    o
}

fn class_def_fmt2(ranges: &[(u16, u16, u16)]) -> Vec<u8> {
    let mut o = Vec::new();
    pu16(&mut o, 2);
    pu16(&mut o, ranges.len() as u16);
    for &(start, end, cls) in ranges {
        pu16(&mut o, start);
        pu16(&mut o, end);
        pu16(&mut o, cls);
    }
    o
}

fn gdef_v10(cd: &[u8]) -> Vec<u8> {
    let mut o = Vec::new();
    for v in [1u16, 0, 12, 0, 0, 0] {
        pu16(&mut o, v);
    }
    o.extend_from_slice(cd);
    o
}

fn gdef_v12_mfs(cd: &[u8], mfs_gids: &[u16]) -> Vec<u8> {
    let mut o = Vec::new();
    for v in [1u16, 2, 14, 0, 0, 0, (14 + cd.len()) as u16] {
        pu16(&mut o, v);
    }
    o.extend_from_slice(cd);
    pu16(&mut o, 1);
    pu16(&mut o, 1);
    pu32(&mut o, 8);
    o.extend_from_slice(&cov1(mfs_gids));
    o
}

fn mark_sub(mark_gids: &[u16]) -> Vec<u8> {
    let mut o = Vec::new();
    for v in [1u16, 12, 12, 1, 12, 12] {
        pu16(&mut o, v);
    }
    o.extend_from_slice(&cov1(mark_gids));
    o
}

fn cursive_sub(gids: &[u16]) -> Vec<u8> {
    let mut o = Vec::new();
    for v in [1u16, 6, 0] {
        pu16(&mut o, v);
    }
    o.extend_from_slice(&cov1(gids));
    o
}

fn ctx_fmt3(covs: &[&[u8]]) -> Vec<u8> {
    let mut o = Vec::new();
    pu16(&mut o, 3);
    pu16(&mut o, covs.len() as u16);
    pu16(&mut o, 0);
    let mut off = 6 + covs.len() * 2;
    for c in covs {
        pu16(&mut o, off as u16);
        off += c.len();
    }
    for c in covs {
        o.extend_from_slice(c);
    }
    o
}

fn chain_fmt3(input: &[&[u8]]) -> Vec<u8> {
    let mut o = Vec::new();
    pu16(&mut o, 3);
    pu16(&mut o, 0);
    pu16(&mut o, input.len() as u16);
    let mut off = 10 + input.len() * 2;
    for c in input {
        pu16(&mut o, off as u16);
        off += c.len();
    }
    pu16(&mut o, 0);
    pu16(&mut o, 0);
    for c in input {
        o.extend_from_slice(c);
    }
    o
}

fn parse_gpos_buf(lookup: Vec<u8>) -> Vec<u8> {
    build_layout_langs(tags::DFLT, &[0], &[], &[(tags::KERN, &[0])], &[lookup])
}

fn clear_gpos_caches(plan: &mut ShapePlan) {
    plan.gpos_digests.clear();
    if let Some(l) = plan.gpos_pair_luts.get_mut() { l.clear(); } else { drop(plan.gpos_pair_luts.set(Default::default())); }
    for entry in &mut plan.gpos_lookups {
        entry.digest = NO_DIGEST;
    }
}

fn assert_unicode_parity(
    font: &FontRef<'_>,
    data: &ShaperData,
    plan_fast: &ShapePlan,
    plan_plain: &ShapePlan,
    coords: &[F2Dot14],
    text: &str,
    cluster_level: BufferClusterLevel,
    pre: &[u32],
    post: &[u32],
    label: &str,
) -> Vec<GlyphInfo> {
    let chars: Vec<(char, u32)> = text.char_indices().map(|(i, c)| (c, i as u32)).collect();
    let mut fast = ShapeBuffer::new();
    let mut plain = ShapeBuffer::new();
    plan_fast
        .shape_unicode_into(font, Some(data), coords, &chars, cluster_level, pre, post, &[], None, &mut fast)
        .unwrap();
    plan_plain
        .shape_unicode_into(font, None, coords, &chars, cluster_level, pre, post, &[], None, &mut plain)
        .unwrap();
    assert_eq!(snap_slots(fast.raw_slots()), snap_slots(plain.raw_slots()), "{label}: {text:?}");
    fast.raw_slots().to_vec()
}

#[test]
fn glyph_info_size_and_shaper_data_copy() {
    fn assert_copy<T: Copy + Clone + Default + PartialEq + Eq + core::fmt::Debug>() {}
    assert_eq!(core::mem::size_of::<GlyphInfo>(), 56);
    assert_eq!(core::mem::size_of::<super::buffer::GlyphInfo>(), 8);
    assert_copy::<ShaperData>();
    let default_data = ShaperData::default();
    let copied = default_data;
    assert_eq!(default_data, copied);
}

#[test]
fn real_font_fast_path_parity_and_lut_sizes() {
    let mut long_ascii = String::new();
    for _ in 0..8 {
        long_ascii.push_str("AV To Wa subsystem_1 key invariants reference links. ");
    }
    let samples = [
        "",
        "A",
        "AV",
        "To",
        "Wa",
        "AV.",
        " for ",
        "subsystem_1",
        "key invariants",
        "reference links",
        "AV To Wa AV. To.",
        long_ascii.as_str(),
        "fi fl ffi -> => != <= >= :: 1x2",
        "cafe\u{0301} e\u{0301}\u{0323} a\u{0300}",
        "(hello) [world] {a<b}",
        "\u{0391}\u{03A9}\u{0414}\u{2192}\u{2500}\u{2014}",
    ];
    let pre = [u32::from('>'), u32::from('-')];
    let post = [u32::from('<'), u32::from(':')];

    let inter_font = FontRef::from_data(INTER_REGULAR).unwrap();
    let iv_font = FontRef::from_data(INTER_VARIABLE).unwrap();
    let plex_font = FontRef::from_data(IBM_PLEX_MONO).unwrap();
    let iv_bold = ShaperInstance::from_variations(
        &iv_font,
        [Variation { tag: tags::WGHT, value: 670.0 }],
    );

    let cases: [(&str, &FontRef<'_>, Option<&ShaperInstance>, usize, usize, usize); 4] = [
        ("inter", &inter_font, None, 7, 2, 16_896),
        ("inter-var-dflt", &iv_font, None, 7, 2, 25_088),
        ("inter-var-670", &iv_font, Some(&iv_bold), 7, 2, 25_088),
        ("plex-mono", &plex_font, None, 4, 0, 0),
    ];

    for (name, font, inst, min_digests, pair_luts, pair_bytes) in cases {
        let data = ShaperData::new(font);
        let cmap = font.cmap().unwrap();
        let gdef = font.gdef().unwrap().unwrap();
        let tv = TableView::new(font, Some(&data));
        let (cmap_lut, gdef_lut) = tv.ascii_luts().expect(name);
        for cp in 0u32..128 {
            let want_gid = cmap.map_codepoint(cp).unwrap_or(GlyphId::NOTDEF);
            assert_eq!(cmap_lut[cp as usize], want_gid.0, "{name}: cmap cp={cp}");
            assert_eq!(gdef_lut[cp as usize], gdef.glyph_class(want_gid) as u8, "{name}: gdef cp={cp}");
        }
        let dflt_data = ShaperData::default();
        assert!(TableView::new(font, None).ascii_cmap_lut().is_none());
        assert!(TableView::new(font, Some(&dflt_data)).ascii_cmap_lut().is_none());
        assert!(TableView::new(font, Some(&dflt_data)).ascii_luts().is_none());

        let shaper = data.shaper(font).instance(inst).build();
        let coords = inst.map_or(&[][..], ShaperInstance::coords);
        for dir in [Direction::Ltr, Direction::Rtl] {
            let plan_fast =
                ShapePlan::for_shaper(&shaper, dir, Some(tags::LATN), None, &[]).unwrap();
            assert!(plan_fast.gpos_digests.len() >= min_digests, "{name} {dir:?}");
            assert!(plan_fast.gpos_pair_luts.get().is_none(), "{name} {dir:?}: lazy before shape");
            let luts = plan_fast.force_gpos_pair_luts(font, &data);
            assert_eq!(luts.len(), pair_luts, "{name} {dir:?}");
            assert_eq!(luts.heap_bytes(), pair_bytes, "{name} {dir:?}");
            assert!(plan_fast.gpos_digests.for_view_gpos(TableView::new(font, None)).is_empty());
            assert!(luts.for_view(TableView::new(font, None)).is_none());
            assert!(luts.for_view(TableView::new(font, Some(&dflt_data))).is_none());

            let mut plan_plain = plan_fast.clone();
            clear_gpos_caches(&mut plan_plain);

            for text in samples {
                for cl in [
                    BufferClusterLevel::MonotoneGraphemes,
                    BufferClusterLevel::MonotoneCharacters,
                ] {
                    assert_unicode_parity(
                        font, &data, &plan_fast, &plan_plain, coords, text, cl, &[], &[], name,
                    );
                }
                assert_unicode_parity(
                    font,
                    &data,
                    &plan_fast,
                    &plan_plain,
                    coords,
                    text,
                    BufferClusterLevel::MonotoneGraphemes,
                    &pre,
                    &post,
                    name,
                );
            }

            // `ShaperData::default()` fails closed on `ascii_cmap` (falling back to `font.cmap()`
            // instead of `.notdef`), while intentionally omitting optional `GDEF`/`GSUB`/`GPOS`/
            // `HVAR`/`kern` ranges. Check `glyph_infos` parity against `dflt_data` and full
            // `glyph_positions` parity against uncached `tables = None`.
            let mut ub_a = UnicodeBuffer::new();
            ub_a.set_direction(dir);
            ub_a.set_script(tags::LATN);
            ub_a.push_str("AV To Wa");
            let ub_b = ub_a.clone();
            let gb_a = shaper.shape(ub_a, ShapeOptions::new().plan(Some(&plan_fast)));
            let gb_b = dflt_data
                .shaper(font)
                .instance(inst)
                .build()
                .shape(ub_b, ShapeOptions::new().plan(Some(&plan_fast)));
            assert!(
                gb_a.glyph_infos().iter().all(|g| g.glyph_id != 0),
                "{name} {dir:?}: expected non-notdef ASCII glyphs"
            );
            assert_eq!(gb_a.glyph_infos(), gb_b.glyph_infos(), "{name} default ShaperData infos");
            assert_eq!(
                gb_b.glyph_positions().len(),
                gb_a.glyph_positions().len(),
                "{name} default ShaperData positions len"
            );
            let chars: Vec<(char, u32)> =
                "AV To Wa".char_indices().map(|(i, c)| (c, i as u32)).collect();
            let mut uncached = ShapeBuffer::new();
            plan_fast
                .shape_unicode_into(
                    font, None, coords, &chars, BufferClusterLevel::MonotoneGraphemes, &[], &[],
                    &[], None, &mut uncached,
                )
                .unwrap();
            let want_pos: Vec<(i32, i32, i32, i32)> = uncached
                .raw_slots()
                .iter()
                .map(|g| {
                    (
                        round_f32_to_i32(g.x_advance),
                        round_f32_to_i32(g.y_advance),
                        round_f32_to_i32(g.x_offset),
                        round_f32_to_i32(g.y_offset),
                    )
                })
                .collect();
            let got_pos: Vec<(i32, i32, i32, i32)> = gb_a
                .glyph_positions()
                .iter()
                .map(|p| (p.x_advance, p.y_advance, p.x_offset, p.y_offset))
                .collect();
            assert_eq!(got_pos, want_pos, "{name} {dir:?}: uncached positions parity");
        }

        if name == "inter" {
            let plan = ShapePlan::for_shaper(&shaper, Direction::Ltr, Some(tags::LATN), None, &[])
                .unwrap();
            let mut buf_av = ShapeBuffer::new();
            let mut buf_a = ShapeBuffer::new();
            plan.shape_unicode_into(
                font, Some(&data), &[], &[('A', 0), ('V', 1)],
                BufferClusterLevel::MonotoneGraphemes, &[], &[], &[], None, &mut buf_av,
            ).unwrap();
            plan.shape_unicode_into(
                font, Some(&data), &[], &[('A', 0)],
                BufferClusterLevel::MonotoneGraphemes, &[], &[], &[], None, &mut buf_a,
            ).unwrap();
            assert_ne!(buf_av.raw_slots()[0].x_advance, buf_a.raw_slots()[0].x_advance);
        }
    }
}

#[test]
fn gpos_digest_types_fail_open_and_budget_parity() {
    let s1 = single_pos1(&[10], -5);
    let s2 = single_pos2(&[11], &[-6]);
    let p1 = pair_fmt1_xadv(&[(12, &[(13, -7)])]);
    let cd = class_def_fmt2(&[(14, 14, 1)]);
    let p2 = pair_fmt2_xadv(&[14], &cd, &cd, 2, 2, &[0, 0, 0, -8]);
    let cur = cursive_sub(&[15]);
    let mk = mark_sub(&[16]);
    let c17 = cov1(&[17]);
    let ctx3 = ctx_fmt3(&[&c17]);
    let chn3 = chain_fmt3(&[&c17]);

    for (label, raw, hit) in [
        ("single1", parse_gpos_buf(build_lookup(1, &[&s1])), 10u16),
        ("single2", parse_gpos_buf(build_lookup(1, &[&s2])), 11),
        ("pair1", parse_gpos_buf(build_lookup(2, &[&p1])), 12),
        ("pair2", parse_gpos_buf(build_lookup(2, &[&p2])), 14),
        ("cursive", parse_gpos_buf(build_lookup(3, &[&cur])), 15),
        ("markbase", parse_gpos_buf(build_lookup(4, &[&mk])), 16),
        ("marklig", parse_gpos_buf(build_lookup(5, &[&mk])), 16),
        ("markmark", parse_gpos_buf(build_lookup(6, &[&mk])), 16),
        ("ext-mark", parse_gpos_buf(build_lookup(9, &[&ext_sub(4, &mk)])), 16),
        ("ctx3-4", parse_gpos_buf(build_lookup(7, &[&ctx3, &ctx3, &ctx3, &ctx3])), 17),
        ("chain3-4", parse_gpos_buf(build_lookup(8, &[&chn3, &chn3, &chn3, &chn3])), 17),
    ] {
        let gpos = Gpos::parse(&raw).unwrap();
        let d = gpos.build_digest(0).expect(label);
        assert!(d.may_contain(GlyphId(hit)), "{label}");
        assert!(!d.may_contain(GlyphId(1)), "{label}");
    }

    // Fail-open cases: < 4 ctx subtables, fmt 1/2 ctx, mixed ext, nested ext, null cov, saturated.
    let ctx_fmt1 = [0u8, 1, 0, 6, 0, 0, 0, 1, 0, 0];
    let ctx_fmt2 = [0u8, 2, 0, 8, 0, 0, 0, 0, 0, 1, 0, 0];
    let null_cov = [0u8, 1, 0, 0, 0, 0];
    let sat_gids: Vec<u16> = (0..512).collect();
    let sat_sub = single_pos1(&sat_gids, -1);
    for (label, raw) in [
        ("ctx-few", parse_gpos_buf(build_lookup(7, &[&ctx3, &ctx3, &ctx3]))),
        ("ctx-fmt1", parse_gpos_buf(build_lookup(7, &[&ctx_fmt1, &ctx_fmt1, &ctx_fmt1, &ctx_fmt1]))),
        ("chain-fmt2", parse_gpos_buf(build_lookup(8, &[&ctx_fmt2, &ctx_fmt2, &ctx_fmt2, &ctx_fmt2]))),
        ("ext-mixed", parse_gpos_buf(build_lookup(9, &[&ext_sub(1, &s1), &ext_sub(2, &p1)]))),
        ("ext-nested", parse_gpos_buf(build_lookup(9, &[&ext_sub(9, &ext_sub(1, &s1))]))),
        ("null-cov", parse_gpos_buf(build_lookup(1, &[&null_cov]))),
        ("saturated", parse_gpos_buf(build_lookup(1, &[&sat_sub]))),
    ] {
        assert_eq!(Gpos::parse(&raw).unwrap().build_digest(0), None, "{label}");
    }

    // Empty coverage builds EMPTY digest (never intersects non-empty run).
    let empty_sub = single_pos1(&[], -1);
    let empty_gpos = parse_gpos_buf(build_lookup(1, &[&empty_sub]));
    assert_eq!(Gpos::parse(&empty_gpos).unwrap().build_digest(0), Some(FirstGlyphDigest::EMPTY));

    // Exact budget parity across disjoint run_digest, flag modes, and tight budgets.
    let gdef_cd = class_def_fmt2(&[(1, 2, 1), (3, 3, 3)]);
    let gdef_bytes = gdef_v12_mfs(&gdef_cd, &[]);
    let gdef = Gdef::parse(&gdef_bytes).unwrap();
    let lookups = [
        parse_gpos_buf(build_lookup_flag(1, lookup_flag::IGNORE_BASE_GLYPHS, &[&s1, &s2])),
        parse_gpos_buf(build_lookup_mfs(2, lookup_flag::USE_MARK_FILTERING_SET, 0, &[&p1, &p2])),
        parse_gpos_buf(build_lookup(4, &[&mk])),
        parse_gpos_buf(build_lookup(7, &[&ctx3, &ctx3, &ctx3, &ctx3])),
        parse_gpos_buf(build_lookup(8, &[&chn3, &chn3, &chn3, &chn3])),
    ];
    for gids in [&[1u16][..], &[1, 2][..], &[1, 3, 2, 1][..]] {
        let mut run_digest = FirstGlyphDigest::EMPTY;
        let mut has_marks = false;
        let mut base_glyphs = Vec::new();
        for &g in gids {
            run_digest.insert_gid(GlyphId(g));
            let cls = gdef.glyph_class(GlyphId(g));
            has_marks |= cls == GlyphClass::Mark;
            base_glyphs.push(GlyphInfo {
                gid: GlyphId(g),
                gdef_class: cls as u8,
                ..GlyphInfo::default()
            });
        }
        let prev = vec![u32::MAX; gids.len()];
        for (li, raw) in lookups.iter().enumerate() {
            let gpos = Gpos::parse(raw).unwrap();
            let d = gpos.build_digest(0).unwrap();
            assert!(!run_digest.intersects(&d));
            for init in (0..=20).chain([10_000]) {
                let mut got = base_glyphs.clone();
                let mut want = base_glyphs.clone();
                let (mut sb1, mut sb2) = (Vec::new(), Vec::new());
                let (mut b1, mut b2) = (init, init);
                gpos.apply_lookup_fast(
                    0, 0, 0, Direction::Ltr, Some(&gdef), OuterContext::EMPTY, None, &[], &prev,
                    &mut got, &mut sb1, &mut b1, Some(has_marks), Some(&d), Some(&run_digest), None,
                );
                gpos.apply_lookup_uncached(
                    0, 0, 0, Direction::Ltr, Some(&gdef), OuterContext::EMPTY, None, &[], &prev,
                    &mut want, &mut sb2, &mut b2,
                );
                assert_eq!(b1, b2, "li={li} len={} init={init}", gids.len());
                assert_eq!(snap_slots(&got), snap_slots(&want));
            }
        }
    }
}

#[test]
fn pair_lut_high_gid_gsub_refresh_and_uvs() {
    let mut f1_sets: Vec<(u16, &[(u16, i16)])> = Vec::new();
    f1_sets.push((2, &[(2060, -40)]));
    for g in 10u16..=23 {
        f1_sets.push((g, &[]));
    }
    f1_sets.push((2050, &[(3, -45)]));
    let p1 = pair_fmt1_xadv(&f1_sets);

    let cd1 = class_def_fmt2(&[(2, 2, 1), (2050, 2050, 1)]);
    let cd2 = class_def_fmt2(&[(3, 3, 1), (7, 7, 300), (2060, 2060, 1)]);
    let p2 = pair_fmt2_xadv(&[2, 2050], &cd1, &cd2, 2, 2, &[0, 0, 0, -25]);
    let s_post = single_pos1(&[2056], -77);
    let gpos = build_layout_langs(
        tags::DFLT,
        &[0],
        &[],
        &[(tags::KERN, &[0, 1])],
        &[
            build_lookup_flag(2, lookup_flag::IGNORE_MARKS, &[&p1, &p2]),
            build_lookup(1, &[&s_post]),
        ],
    );
    let gsub = build_layout_langs(
        tags::DFLT,
        &[0],
        &[],
        &[(tags::CALT, &[0])],
        &[build_lookup(1, &[&gsub_single2(&[5, 6], &[2055, 2056])])],
    );
    let gdef_cd = class_def_fmt2(&[
        (2, 3, 1),
        (5, 6, 1),
        (7, 7, 999),
        (2050, 2050, 1),
        (2055, 2055, 3),
        (2056, 2056, 1),
        (2060, 2060, 1),
    ]);
    let mut tables = base_tables(
        2100,
        &[('a', 2), ('b', 3), ('c', 2050), ('d', 2060), ('e', 5), ('f', 6), ('g', 7)],
        &[],
    );
    tables.push((tags::GDEF, gdef_v10(&gdef_cd)));
    tables.push((tags::GSUB, gsub));
    tables.push((tags::GPOS, gpos));
    let sfnt = build_sfnt(tables);
    let font = FontRef::from_data(&sfnt).unwrap();
    let data = ShaperData::new(&font);
    let (_, gdef_lut) = TableView::new(&font, Some(&data)).ascii_luts().unwrap();
    assert_eq!(gdef_lut[b'g' as usize], 0);

    let shaper = data.shaper(&font).build();
    let plan_fast = ShapePlan::for_shaper(&shaper, Direction::Ltr, Some(tags::DFLT), None, &[])
        .unwrap();
    assert_eq!(plan_fast.force_gpos_pair_luts(&font, &data).len(), 1);
    let mut plan_plain = plan_fast.clone();
    clear_gpos_caches(&mut plan_plain);

    for (text, want_adv0) in [
        ("ab", 475.0),
        ("ad", 460.0),
        ("cb", 455.0),
        ("cd", 475.0),
        ("ag", 500.0),
        ("aeb", 475.0),
        ("f", 423.0),
    ] {
        let slots = assert_unicode_parity(
            &font, &data, &plan_fast, &plan_plain, &[], text,
            BufferClusterLevel::MonotoneCharacters, &[], &[], "synth",
        );
        assert_eq!(slots[0].x_advance, want_adv0, "text={text:?}");
    }

    // Verify ASCII base + Format 14 variation selector still folds identically with the ASCII LUT.
    let mut f14 = Vec::new();
    pu16(&mut f14, 14);
    pu32(&mut f14, 0);
    pu32(&mut f14, 2);
    pu24(&mut f14, 0xFE0E);
    pu32(&mut f14, 32);
    pu32(&mut f14, 0);
    pu24(&mut f14, 0xFE0F);
    pu32(&mut f14, 0);
    pu32(&mut f14, 44);
    pu32(&mut f14, 2);
    pu24(&mut f14, u32::from('!'));
    f14.push(0);
    pu24(&mut f14, u32::from('#'));
    f14.push(0);
    pu32(&mut f14, 1);
    pu24(&mut f14, u32::from('#'));
    pu16(&mut f14, 9);
    let f14_len = (f14.len() as u32).to_be_bytes();
    f14[2..6].copy_from_slice(&f14_len);

    let mut f12 = Vec::new();
    pu16(&mut f12, 12);
    pu16(&mut f12, 0);
    pu32(&mut f12, 16 + 24);
    pu32(&mut f12, 0);
    pu32(&mut f12, 2);
    for (cp, gid) in [(u32::from(' '), 1u32), (u32::from('#'), 2u32)] {
        pu32(&mut f12, cp);
        pu32(&mut f12, cp);
        pu32(&mut f12, gid);
    }
    let mut uvs_cmap = Vec::new();
    pu16(&mut uvs_cmap, 0);
    pu16(&mut uvs_cmap, 2);
    pu16(&mut uvs_cmap, 0);
    pu16(&mut uvs_cmap, 5);
    pu32(&mut uvs_cmap, 20);
    pu16(&mut uvs_cmap, 3);
    pu16(&mut uvs_cmap, 10);
    pu32(&mut uvs_cmap, (20 + f14.len()) as u32);
    uvs_cmap.extend_from_slice(&f14);
    uvs_cmap.extend_from_slice(&f12);

    let mut uvs_tables = base_tables(12, &[], &[]);
    uvs_tables.retain(|(t, _)| *t != tags::CMAP);
    uvs_tables.push((tags::CMAP, uvs_cmap));
    let uvs_sfnt = build_sfnt(uvs_tables);
    let uvs_font = FontRef::from_data(&uvs_sfnt).unwrap();
    let uvs_data = ShaperData::new(&uvs_font);
    let cmap = uvs_font.cmap().unwrap();
    let lut = TableView::new(&uvs_font, Some(&uvs_data)).ascii_cmap_lut();
    let input = [(0, '#'), (1, '\u{FE0F}'), (2, '#'), (3, '\u{FE0E}'), (4, '!'), (5, '\u{FE0E}')];
    let (mut fast, mut plain) = (Vec::new(), Vec::new());
    populate_glyphs(input.iter().copied(), &cmap, lut, false, &mut fast).unwrap();
    populate_glyphs(input.iter().copied(), &cmap, None, false, &mut plain).unwrap();
    assert_eq!(snap_slots(&fast), snap_slots(&plain));
    let gids: Vec<u16> = fast.iter().map(|g| g.gid.0).collect();
    assert_eq!(gids, [9u16, 2, 0, 0]);
}

#[test]
fn mismatched_gpos_font_fails_closed() {
    let make_font = |c1_a: u16, c1_x: u16, kern: i16, single_gid: u16| -> Vec<u8> {
        let cd1 = class_def_fmt2(&[(1, 1, c1_a), (3, 3, c1_x)]);
        let cd2 = class_def_fmt2(&[(2, 2, 1)]);
        let pair = pair_fmt2_xadv(&[1], &cd1, &cd2, 2, 2, &[0, 0, 0, kern]);
        let single = single_pos1(&[single_gid], -33);
        let gpos = build_layout_langs(
            tags::DFLT,
            &[0],
            &[],
            &[(tags::KERN, &[0, 1])],
            &[build_lookup(2, &[&pair]), build_lookup(1, &[&single])],
        );
        let mut tables = base_tables(6, &[('a', 1), ('b', 2)], &[]);
        tables.push((tags::GPOS, gpos));
        build_sfnt(tables)
    };
    let bytes_a = make_font(0, 1, -50, 4);
    let bytes_b = make_font(1, 0, -120, 2);
    let font_a = FontRef::from_data(&bytes_a).unwrap();
    let font_b = FontRef::from_data(&bytes_b).unwrap();
    let rec_a = font_a.table_record(tags::GPOS).unwrap();
    let rec_b = font_b.table_record(tags::GPOS).unwrap();
    assert_eq!((rec_a.checksum, rec_a.offset, rec_a.length), (0, rec_b.offset, rec_b.length));

    let data_a = ShaperData::new(&font_a);
    let data_b = ShaperData::new(&font_b);
    let plan_a = ShapePlan::for_shaper(
        &data_a.shaper(&font_a).build(), Direction::Ltr, Some(tags::DFLT), None, &[],
    ).unwrap();
    let plan_b = ShapePlan::for_shaper(
        &data_b.shaper(&font_b).build(), Direction::Ltr, Some(tags::DFLT), None, &[],
    ).unwrap();
    // Mismatched font shaped before font_a must not poison lazy gpos_pair_luts with sig_a.
    let mut ub_first = UnicodeBuffer::new();
    ub_first.push_str("ab");
    let _ = data_b.shaper(&font_b).build().shape(ub_first.clone(), ShapeOptions::new().plan(Some(&plan_a)));
    assert!(plan_a.gpos_pair_luts.get().is_none());
    let gb_a = data_a.shaper(&font_a).build().shape(ub_first, ShapeOptions::new().plan(Some(&plan_a)));
    assert_eq!(gb_a.glyph_positions()[0].x_advance, 500);
    let luts_a = plan_a.force_gpos_pair_luts(&font_a, &data_a);
    assert_eq!(luts_a.len(), 1);
    assert_eq!(plan_a.gpos_digests.len(), 2);
    assert!(luts_a.for_view(TableView::new(&font_a, Some(&data_a))).is_some());
    assert!(luts_a.for_view(TableView::new(&font_b, Some(&data_b))).is_none());
    assert!(plan_a.gpos_digests.for_view_gpos(TableView::new(&font_b, Some(&data_b))).is_empty());

    let mut ub = UnicodeBuffer::new();
    ub.push_str("ab");
    let gb_mismatch = data_b
        .shaper(&font_b)
        .build()
        .shape(ub.clone(), ShapeOptions::new().plan(Some(&plan_a)));
    let gb_expected = data_b
        .shaper(&font_b)
        .build()
        .shape(ub, ShapeOptions::new().plan(Some(&plan_b)));
    assert_eq!(gb_mismatch.glyph_positions(), gb_expected.glyph_positions());
    assert_eq!(gb_mismatch.glyph_positions()[0].x_advance, 380);
    assert_eq!(gb_mismatch.glyph_positions()[1].x_advance, 467);
}
