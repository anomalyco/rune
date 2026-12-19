use alloc::vec;
use alloc::vec::Vec;

#[cfg(feature = "aat")]
use super::aat_tests::{aat_lookup8, aat_lookup10_u32, wrap_kerx, wrap_morx};
use super::context::OuterContext;
#[cfg(feature = "aat")]
use super::parity_tests::pi32;
use super::parity_tests::{
    base_tables, build_layout_langs, build_lookup, build_sfnt, cov1, gsub_single2, pi16, pu16,
    pu32, shape_buf,
};
use crate::be::{F2Dot14, GlyphId, tags};
#[cfg(feature = "aat")]
use crate::ot::aat::state::{lookup_u16, lookup_u32};
#[cfg(feature = "aat")]
use crate::ot::aat::{TAG_KERX, TAG_MORX, TAG_TRAK};
use crate::ot::buffer::{BufferClusterLevel, UnicodeBuffer};
#[cfg(feature = "aat")]
use crate::ot::features::globals_match;
use crate::ot::features::{Feature, TAG_DNOM, TAG_FRAC, TAG_NUMR};
use crate::ot::gpos::Gpos;
use crate::ot::layout::GlyphInfo;
#[cfg(feature = "aat")]
use crate::ot::shape::FeatureSetting;
use crate::ot::shape::{Direction, ShapePlan};
use crate::ot::shaper::{ShapeOptions, ShaperData, ShaperInstance};
use crate::ot::value::read_anchor;
use crate::sfnt::FontRef;

#[test]
fn review_regressions_deletion_hvar_fractions_fallback_and_cache() {
    // Middle deletion merges backward ([0, 2]); leading deletion merges forward ([0, 2]).
    let c2 = cov1(&[2]);
    let mut del_sub = Vec::new();
    for v in [1u16, 8, 1, (8 + c2.len()) as u16] {
        pu16(&mut del_sub, v);
    }
    del_sub.extend_from_slice(&c2);
    pu16(&mut del_sub, 0);
    let gsub = build_layout_langs(
        tags::DFLT,
        &[0, 1, 2, 3, 4],
        &[],
        &[
            (tags::CCMP, &[0]),
            (tags::SMCP, &[1]),
            (TAG_NUMR, &[2]),
            (TAG_FRAC, &[3]),
            (TAG_DNOM, &[4]),
        ],
        &[
            build_lookup(2, &[&del_sub]),
            build_lookup(1, &[&gsub_single2(&[1], &[5])]),
            build_lookup(1, &[&gsub_single2(&[3], &[6])]),
            build_lookup(1, &[&gsub_single2(&[4], &[7])]),
            build_lookup(1, &[&gsub_single2(&[3], &[8])]),
        ],
    );
    // HVAR: 1-axis region [0, 1, 1], gid 1 delta = -1 -> at 0.5 delta is -0.5 -> rounds to -1 -> 499.
    let mut hvar = Vec::new();
    pu16(&mut hvar, 1);
    pu16(&mut hvar, 0);
    for v in [20u32, 0, 0, 0] {
        pu32(&mut hvar, v);
    }
    // IVS at 20: fmt=1, regionList=12, dataCount=1, dataOff[0]=22.
    pu16(&mut hvar, 1);
    pu32(&mut hvar, 12);
    pu16(&mut hvar, 1);
    pu32(&mut hvar, 22);
    pu16(&mut hvar, 1);
    pu16(&mut hvar, 1);
    for v in [0i16, 16384, 16384] {
        pi16(&mut hvar, v);
    }
    for v in [6u16, 1, 1, 0] {
        pu16(&mut hvar, v);
    }
    for d in [0i16, -1, 0, 0, 0, -1] {
        pi16(&mut hvar, d);
    }

    // Simple rect glyphs for base 'a' (gid 1: [0,0]..[400,500]) and marks (gid 9: [0,100]..[100,200]).
    let rect = |x0: i16, y0: i16, x1: i16, y1: i16| {
        let mut g = Vec::new();
        for v in [1i16, x0, y0, x1, y1] {
            pi16(&mut g, v);
        }
        pu16(&mut g, 3);
        pu16(&mut g, 0);
        g.extend_from_slice(&[1, 1, 1, 1]);
        for dx in [x0, x1 - x0, 0, x0 - x1] {
            pi16(&mut g, dx);
        }
        for dy in [y0, 0, y1 - y0, 0] {
            pi16(&mut g, dy);
        }
        g
    };
    let gb = rect(0, 0, 400, 500);
    let gm = rect(0, 100, 100, 200);
    let mut glyf = Vec::new();
    let mut loca = Vec::new();
    pu16(&mut loca, 0);
    pu16(&mut loca, 0);
    glyf.extend_from_slice(&gb);
    for _ in 2..=9 {
        pu16(&mut loca, (glyf.len() / 2) as u16);
    }
    glyf.extend_from_slice(&gm);
    pu16(&mut loca, (glyf.len() / 2) as u16);

    // Legacy kern: (1, 1) -> -30.
    let mut kern = Vec::new();
    for v in [0u16, 1, 0, 20, 1, 1, 0, 0, 0, 1, 1] {
        pu16(&mut kern, v);
    }
    pi16(&mut kern, -30);

    let mut t = base_tables(
        10,
        &[
            ('a', 1),
            ('b', 2),
            ('1', 3),
            ('\u{2044}', 4),
            ('\u{0650}', 9),
            ('\u{05B0}', 9),
        ],
        &[500; 10],
    );
    t.push((tags::GSUB, gsub));
    t.push((tags::HVAR, hvar));
    t.push((tags::GLYF, glyf));
    t.push((tags::LOCA, loca));
    t.push((tags::KERN, kern));
    let sfnt = build_sfnt(t);

    let g_del = shape_buf(
        &sfnt,
        tags::LATN,
        Direction::LeftToRight,
        None,
        &[],
        None,
        |b| {
            b.set_cluster_level(BufferClusterLevel::MonotoneCharacters);
            b.add('a', 0);
            b.add('b', 1);
            b.add('a', 2);
        },
    );
    assert_eq!(
        g_del
            .glyph_infos()
            .iter()
            .map(|i| i.cluster)
            .collect::<Vec<_>>(),
        [0, 2]
    );

    let g_del0 = shape_buf(
        &sfnt,
        tags::LATN,
        Direction::LeftToRight,
        None,
        &[],
        None,
        |b| {
            b.set_cluster_level(BufferClusterLevel::MonotoneCharacters);
            b.add('b', 0);
            b.add('a', 1);
            b.add('a', 2);
        },
    );
    assert_eq!(
        g_del0
            .glyph_infos()
            .iter()
            .map(|i| i.cluster)
            .collect::<Vec<_>>(),
        [0, 2]
    );

    // One-sided fraction slash stays unmasked; RTL complex Arabic swaps numr/dnom in logical order.
    let g_one = shape_buf(
        &sfnt,
        tags::LATN,
        Direction::LeftToRight,
        None,
        &[],
        None,
        |b| {
            b.push_str("1\u{2044}a");
        },
    );
    assert_eq!(
        g_one
            .glyph_infos()
            .iter()
            .map(|i| i.glyph_id)
            .collect::<Vec<_>>(),
        [3, 4, 1]
    );

    let g_rtl = shape_buf(
        &sfnt,
        tags::ARAB,
        Direction::RightToLeft,
        None,
        &[],
        None,
        |b| {
            b.add('1', 0);
            b.add('\u{2044}', 1);
            b.add('1', 2);
        },
    );
    assert_eq!(
        g_rtl
            .glyph_infos()
            .iter()
            .map(|i| (i.glyph_id, i.cluster))
            .collect::<Vec<_>>(),
        [(6, 2), (7, 1), (8, 0)]
    );

    // Arabic kasra (CCC 32) and Hebrew sheva (CCC 10) go below the base.
    for mk in ['\u{0650}', '\u{05B0}'] {
        let g = shape_buf(
            &sfnt,
            tags::LATN,
            Direction::LeftToRight,
            None,
            &[],
            None,
            |b| {
                b.add('a', 0);
                b.add(mk, 1);
            },
        );
        assert!(g.glyph_positions()[1].y_offset < 0);
    }

    // Ranged legacy kern disabled on 2..4 leaves pair (2, 3) unkerned.
    let kf = [Feature::with_range(tags::KERN, 0, 2, 4)];
    let g_k = shape_buf(
        &sfnt,
        tags::LATN,
        Direction::LeftToRight,
        None,
        &kf,
        None,
        |b| {
            for i in 0..4u32 {
                b.add('a', i);
            }
        },
    );
    assert_eq!(g_k.glyph_positions()[0].x_advance, 470);
    assert_eq!(g_k.glyph_positions()[2].x_advance, 500);

    // HVAR rounding + cached plan invalidation on per-call global feature override.
    let font = FontRef::from_data(&sfnt).unwrap();
    let data = ShaperData::new(&font);
    let inst = ShaperInstance::from_coords(&font, &[F2Dot14::from_f32(0.5)]);
    let shaper = data.shaper(&font).instance(Some(&inst)).build();
    let cached =
        ShapePlan::for_shaper(&shaper, Direction::LeftToRight, Some(tags::LATN), None, &[])
            .unwrap();
    let mut ubuf = UnicodeBuffer::new();
    ubuf.add('a', 0);
    let out = shaper.shape(
        ubuf,
        ShapeOptions::new()
            .plan(Some(&cached))
            .features(&[Feature::on(tags::SMCP)]),
    );
    assert_eq!(out.glyph_infos()[0].glyph_id, 5);
    assert_eq!(out.glyph_positions()[0].x_advance, 499);
}

#[cfg(feature = "aat")]
#[test]
fn aat_review_regressions_lookups_morx_kerx_and_trak() {
    // Format 8 always stores u16; format 10 decodes declared unitSize (1, 2, 4).
    let f8 = aat_lookup8(5, &[0x1234]);
    assert_eq!(lookup_u32(&f8, 5), Some(0x1234));
    let f10_1 = [0, 10, 0, 1, 0, 5, 0, 1, 7];
    assert_eq!(lookup_u16(&f10_1, 5), Some(7));
    assert_eq!(lookup_u32(&f10_1, 5), Some(7));
    let f10_4 = aat_lookup10_u32(5, &[0x0000_002A]);
    assert_eq!(lookup_u16(&f10_4, 5), Some(42));

    // Type 2 ligature with truncated action list must not delete earlier components.
    let c = aat_lookup8(1, &[4, 5]);
    let mut s = vec![0u16; 2 * 6];
    s[4] = 1;
    s[6 + 5] = 2;
    let mut e = Vec::new();
    for (ns, fl, ai) in [(0u16, 0u16, 0u16), (1, 0x8000, 0), (0, 0xA000, 0)] {
        pu16(&mut e, ns);
        pu16(&mut e, fl);
        pu16(&mut e, ai);
    }
    let mut lb = Vec::new();
    let co = 28u32;
    let so = co + c.len() as u32;
    let eo = so + (s.len() * 2) as u32;
    let ao = eo + e.len() as u32;
    let cpo = ao + 4; // only 1 action, missing STORE|LAST!
    for v in [6, co, so, eo, ao, cpo, cpo + 4] {
        pu32(&mut lb, v);
    }
    lb.extend_from_slice(&c);
    for v in s {
        pu16(&mut lb, v);
    }
    lb.extend_from_slice(&e);
    pu32(&mut lb, (-2i32 as u32) & 0x3FFF_FFFF); // pop gid 2 -> comp[0], no STORE|LAST
    pu16(&mut lb, 0);
    pu16(&mut lb, 0);

    // Type 5 insertion after current (no DONT_ADVANCE) inserting gid 3 after gid 3 terminates as [3, 3].
    let ic = aat_lookup8(3, &[4]);
    let mut is = vec![0u16; 5];
    is[4] = 1;
    let mut ie = Vec::new();
    for v in [0u16, 0, 0xFFFF, 0xFFFF, 0, 1 << 5, 0, 0xFFFF] {
        pu16(&mut ie, v);
    }
    let mut ib = Vec::new();
    for v in [
        5u32,
        20,
        20 + ic.len() as u32,
        20 + ic.len() as u32 + 10,
        20 + ic.len() as u32 + 26,
    ] {
        pu32(&mut ib, v);
    }
    ib.extend_from_slice(&ic);
    for v in is {
        pu16(&mut ib, v);
    }
    ib.extend_from_slice(&ie);
    pu16(&mut ib, 3);

    // Ranged morx Type 4 (gid 4 -> 8) gated by liga on 0..1 only.
    let morx = wrap_morx(
        2,
        1,
        &[(1, 3, 0, !1u32)],
        &[(2, 1, &lb), (5, 1, &ib), (4, 1, &aat_lookup8(4, &[8]))],
    );
    let mut t = base_tables(10, &[('a', 1), ('b', 2), ('c', 3), ('d', 4)], &[500; 10]);
    t.push((TAG_MORX, morx));
    let sfnt = build_sfnt(t);
    let g = shape_buf(
        &sfnt,
        tags::LATN,
        Direction::LeftToRight,
        None,
        &[Feature::with_range(tags::LIGA, 0, 4, 5)],
        None,
        |b| {
            for (i, ch) in ['a', 'b', 'c', 'd', 'd'].into_iter().enumerate() {
                b.add(ch, i as u32);
            }
        },
    );
    assert_eq!(
        g.glyph_infos()
            .iter()
            .map(|i| i.glyph_id)
            .collect::<Vec<_>>(),
        [1, 2, 3, 3, 8, 4]
    );

    // kerx simple cross-stream adjusts second glyph; Format 1 RESET before PUSH + cross-stream chain.
    let mut f0 = Vec::new();
    for v in [1u32, 0, 0, 0] {
        pu32(&mut f0, v);
    }
    pu16(&mut f0, 1);
    pu16(&mut f0, 2);
    pi16(&mut f0, 40);
    let kc = aat_lookup8(1, &[4, 5]);
    let mut ks = vec![0u16; 2 * 6];
    ks[4] = 1; // push gid 1
    ks[6 + 5] = 2; // RESET | PUSH gid 2 | action 0 (+20) -> only gid 2 moves (+20 on top of +40 = 60)
    let mut ke = Vec::new();
    for (ns, fl, ai) in [(0u16, 0u16, 0xFFFFu16), (1, 0x8000, 0xFFFF), (0, 0xA000, 0)] {
        pu16(&mut ke, ns);
        pu16(&mut ke, fl);
        pu16(&mut ke, ai);
    }
    let mut kf1 = Vec::new();
    for v in [
        6u32,
        20,
        20 + kc.len() as u32,
        20 + kc.len() as u32 + (ks.len() * 2) as u32,
        20 + kc.len() as u32 + (ks.len() * 2 + ke.len()) as u32,
    ] {
        pu32(&mut kf1, v);
    }
    kf1.extend_from_slice(&kc);
    for v in ks {
        pu16(&mut kf1, v);
    }
    kf1.extend_from_slice(&ke);
    // First value is even (non-terminating) so a misordered F1_RESET would pop gid 1 and add +100.
    pi16(&mut kf1, 20);
    pi16(&mut kf1, 100 | 1);
    let mut kt = base_tables(4, &[('a', 1), ('b', 2)], &[500; 4]);
    kt.push((
        TAG_KERX,
        wrap_kerx(2, &[(0x4000_0000, 0, &f0), (0x4000_0001, 0, &kf1)]),
    ));
    let ksfnt = build_sfnt(kt);
    let kg = shape_buf(
        &ksfnt,
        tags::LATN,
        Direction::LeftToRight,
        None,
        &[],
        None,
        |b| b.push_str("ab"),
    );
    assert_eq!(kg.glyph_positions()[0].y_offset, 0);
    assert_eq!(kg.glyph_positions()[1].y_offset, 60);

    // Ranged kern=0 on cluster 1 disables cross-stream Format 1 adjustment on gid 2.
    let kg_off = shape_buf(
        &ksfnt,
        tags::LATN,
        Direction::LeftToRight,
        None,
        &[Feature::with_range(tags::KERN, 0, 1, 2)],
        None,
        |b| b.push_str("ab"),
    );
    assert_eq!(kg_off.glyph_positions()[1].y_offset, 0);

    // trak applies once per cluster and respects ranged trak=0.
    let mut trak = Vec::new();
    pu32(&mut trak, 0x0001_0000);
    for v in [0u16, 12, 0, 0, 1, 1] {
        pu16(&mut trak, v);
    }
    pu32(&mut trak, 28);
    pi32(&mut trak, 0);
    pu16(&mut trak, 0);
    pu16(&mut trak, 32);
    pi32(&mut trak, 12 << 16);
    pi16(&mut trak, 10);
    let mut tt = base_tables(4, &[('a', 1)], &[500; 4]);
    tt.push((TAG_TRAK, trak));
    let tsfnt = build_sfnt(tt);
    let tg = shape_buf(
        &tsfnt,
        tags::LATN,
        Direction::LeftToRight,
        None,
        &[Feature::with_range(TAG_TRAK, 0, 1, 2)],
        Some(12.0),
        |b| {
            b.add('a', 0);
            b.add('a', 0);
            b.add('a', 1);
            b.add('a', 2);
        },
    );
    assert_eq!(
        tg.glyph_positions()
            .iter()
            .map(|p| p.x_advance)
            .collect::<Vec<_>>(),
        [510, 500, 500, 510]
    );
}

#[cfg(feature = "aat")]
#[test]
fn rtl_cross_stream_aat_order_ranged_eot_and_decreasing_clusters() {
    // Cached global feature ordering: mutually exclusive AAT pairs must not collide.
    let stored = [
        FeatureSetting::on(tags::TNUM),
        FeatureSetting::on(tags::PNUM),
    ];
    assert!(!globals_match(
        &stored,
        &[Feature::on(tags::PNUM), Feature::on(tags::TNUM)]
    ));
    assert!(globals_match(
        &stored,
        &[
            Feature::off(tags::TNUM),
            Feature::on(tags::TNUM),
            Feature::on(tags::PNUM)
        ],
    ));

    // RTL cross-stream propagation flows visually left-to-right (matching HarfRust).
    // Logical [a(1), b(2), c(3)] -> visual [c(3), b(2), a(1)]; f0 (3, 2) -> +40 raises b & a.
    let mut f0 = Vec::new();
    for v in [1u32, 0, 0, 0] {
        pu32(&mut f0, v);
    }
    pu16(&mut f0, 3);
    pu16(&mut f0, 2);
    pi16(&mut f0, 40);
    let mut rt = base_tables(
        6,
        &[('a', 1), ('b', 2), ('c', 3), ('\u{0301}', 4)],
        &[500; 6],
    );
    rt.push((TAG_KERX, wrap_kerx(2, &[(0x4000_0000, 0, &f0)])));
    let rsfnt = build_sfnt(rt);
    let rg = shape_buf(
        &rsfnt,
        tags::LATN,
        Direction::RightToLeft,
        None,
        &[],
        None,
        |b| b.push_str("abc"),
    );
    assert_eq!(
        rg.glyph_positions()
            .iter()
            .map(|p| p.y_offset)
            .collect::<Vec<_>>(),
        [0, 40, 40]
    );

    // Decreasing alternating base/mark clusters [3, 2, 2, 1, 1, 0] merge cleanly to all 0 in O(n).
    let dg = shape_buf(
        &rsfnt,
        tags::LATN,
        Direction::LeftToRight,
        None,
        &[],
        None,
        |b| {
            b.set_cluster_level(BufferClusterLevel::MonotoneGraphemes);
            for (ch, cl) in [
                ('a', 3),
                ('\u{0301}', 2),
                ('a', 2),
                ('\u{0301}', 1),
                ('a', 1),
                ('\u{0301}', 0),
            ] {
                b.add(ch, cl);
            }
        },
    );
    assert_eq!(
        dg.glyph_infos()
            .iter()
            .map(|i| i.cluster)
            .collect::<Vec<_>>(),
        [0, 0, 0, 0, 0, 0]
    );

    // Ranged morx must NOT emit a synthetic EOT transition at an interior feature cut.
    let cc = aat_lookup8(1, &[4]);
    let mut cs = vec![0u16; 2 * 5];
    cs[4] = 1; // state 0 + gid1 -> SET_MARK, goto 1
    cs[5] = 2; // state 1 + EOT -> subst marked gid1 -> 9
    let mut ce = Vec::new();
    for (ns, fl, mi, ci) in [
        (0u16, 0u16, 0xFFFFu16, 0xFFFFu16),
        (1, 0x8000, 0xFFFF, 0xFFFF),
        (0, 0, 0, 0xFFFF),
    ] {
        pu16(&mut ce, ns);
        pu16(&mut ce, fl);
        pu16(&mut ce, mi);
        pu16(&mut ce, ci);
    }
    let mut stbl = Vec::new();
    pu32(&mut stbl, 4);
    stbl.extend_from_slice(&aat_lookup8(1, &[9]));
    let mut cb = Vec::new();
    let co = 20u32;
    let so = co + cc.len() as u32;
    let eo = so + (cs.len() * 2) as u32;
    for v in [5u32, co, so, eo, eo + ce.len() as u32] {
        pu32(&mut cb, v);
    }
    cb.extend_from_slice(&cc);
    for v in cs {
        pu16(&mut cb, v);
    }
    cb.extend_from_slice(&ce);
    cb.extend_from_slice(&stbl);
    let mut mt = base_tables(10, &[('a', 1), ('b', 2)], &[500; 10]);
    mt.push((
        TAG_MORX,
        wrap_morx(2, 1, &[(1, 3, 0, !1u32)], &[(1, 1, &cb)]),
    ));
    let msfnt = build_sfnt(mt);
    // Cut at index 1 (interior): no fake EOT on 'a'.
    let m_cut = shape_buf(
        &msfnt,
        tags::LATN,
        Direction::LeftToRight,
        None,
        &[Feature::with_range(tags::LIGA, 0, 1, 2)],
        None,
        |b| b.push_str("ab"),
    );
    assert_eq!(m_cut.glyph_infos()[0].glyph_id, 1);
    // True end of buffer on 'a': EOT fires -> 9.
    let m_end = shape_buf(
        &msfnt,
        tags::LATN,
        Direction::LeftToRight,
        None,
        &[],
        None,
        |b| b.push_str("a"),
    );
    assert_eq!(m_end.glyph_infos()[0].glyph_id, 9);
}

#[test]
fn gpos_context_and_chain_context_charge_shared_budget() {
    let mut single = Vec::new();
    for v in [1u16, 8, 1, 42] {
        pu16(&mut single, v);
    }
    single.extend_from_slice(&cov1(&[1]));

    let build_ctx = |rule_words: &[u16], miss_len: u16| {
        let mut sub = Vec::new();
        for v in [1u16, 8, 1, 14] {
            pu16(&mut sub, v);
        }
        sub.extend_from_slice(&cov1(&[1]));
        pu16(&mut sub, 9); // 8 non-matching rules + 1 matching rule
        for _ in 0..8 {
            pu16(&mut sub, 20);
        }
        pu16(&mut sub, 20 + miss_len);
        for &v in rule_words {
            pu16(&mut sub, v);
        }
        sub
    };
    let ctx_sub = build_ctx(&[2, 1, 99, 0, 0, 2, 1, 2, 0, 0], 10);
    let chain_sub = build_ctx(&[0, 2, 99, 0, 1, 0, 0, 0, 2, 2, 0, 1, 0, 0], 14);
    let raw = build_layout_langs(
        tags::DFLT,
        &[0],
        &[],
        &[(tags::KERN, &[1, 2])],
        &[
            build_lookup(1, &[&single]),
            build_lookup(7, &[&ctx_sub]),
            build_lookup(8, &[&chain_sub]),
        ],
    );
    let gpos = Gpos::parse(&raw).unwrap();
    let run = |lookup_idx: u16, initial: usize| {
        let mut glyphs = [
            GlyphInfo { gid: GlyphId(1), ..GlyphInfo::default() },
            GlyphInfo { gid: GlyphId(2), ..GlyphInfo::default() },
        ];
        let mut stack = Vec::new();
        let mut budget = initial;
        gpos.apply_lookup(
            lookup_idx,
            0,
            0,
            Direction::LeftToRight,
            None,
            OuterContext::EMPTY,
            None,
            &[],
            &[u32::MAX, 0],
            &mut glyphs,
            &mut stack,
            &mut budget,
        );
        (budget, glyphs[0].x_offset)
    };
    for lookup_idx in [1u16, 2] {
        // 1 subtable charge + 4 rule probes exhaust budget=5 before the 9th rule matches.
        assert_eq!(run(lookup_idx, 5), (0, 0.0));
        // 1 subtable + 9 rule probes + 1 sequence record + 1 inner single lookup = 12.
        assert_eq!(run(lookup_idx, 20), (8, 42.0));
    }
}

#[test]
fn read_anchor_rejects_truncated_format2_and_format3() {
    let at_two = |words: &[u16], trim: usize| {
        let mut buf = vec![0u8, 0];
        for &w in words {
            pu16(&mut buf, w);
        }
        buf.truncate(buf.len() - trim);
        buf
    };
    assert_eq!(read_anchor(&at_two(&[1, 10, (-20i16) as u16], 0), 0, None, &[]), None);
    assert_eq!(read_anchor(&at_two(&[1, 10, (-20i16) as u16], 1), 2, None, &[]), None);
    assert_eq!(
        read_anchor(&at_two(&[1, 10, (-20i16) as u16], 0), 2, None, &[]),
        Some((10.0, -20.0))
    );
    let f2 = [2u16, 10, (-20i16) as u16, 3];
    for trim in [2usize, 1] {
        assert_eq!(read_anchor(&at_two(&f2, trim), 2, None, &[]), None);
    }
    assert_eq!(read_anchor(&at_two(&f2, 0), 2, None, &[]), Some((10.0, -20.0)));
    let f3 = [3u16, 10, (-20i16) as u16, 0, 0];
    for trim in [4usize, 3, 2, 1] {
        assert_eq!(read_anchor(&at_two(&f3, trim), 2, None, &[]), None);
    }
    assert_eq!(read_anchor(&at_two(&f3, 0), 2, None, &[]), Some((10.0, -20.0)));
    assert_eq!(read_anchor(&at_two(&[4, 10, 20, 0, 0], 0), 2, None, &[]), None);
}
