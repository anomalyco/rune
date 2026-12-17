use alloc::vec;
use alloc::vec::Vec;

use super::parity_tests::{base_tables, build_sfnt, pi16, pi32, pu16, pu32, shape_buf};
use crate::be::{GlyphId, tags};
use crate::error::FontError;
use crate::ot::aat::{
    Ankr, Feat, Kerx, Morx, TAG_ANKR, TAG_FEAT, TAG_KERX, TAG_MORX, TAG_TRAK, Trak,
};
use crate::ot::buffer::{BufferClusterLevel, UnicodeBuffer};
use crate::ot::features::Feature;
use crate::ot::shape::Direction;
use crate::ot::shaper::{ShapeOptions, ShaperData};
use crate::sfnt::FontRef;

pub(super) fn aat_lookup8(first: u16, vals: &[u16]) -> Vec<u8> {
    let mut o = Vec::new();
    pu16(&mut o, 8);
    pu16(&mut o, first);
    pu16(&mut o, vals.len() as u16);
    for &v in vals {
        pu16(&mut o, v);
    }
    o
}

pub(super) fn aat_lookup10_u32(first: u16, vals: &[u32]) -> Vec<u8> {
    let mut o = Vec::new();
    pu16(&mut o, 10);
    pu16(&mut o, 4);
    pu16(&mut o, first);
    pu16(&mut o, vals.len() as u16);
    for &v in vals {
        pu32(&mut o, v);
    }
    o
}

pub(super) fn wrap_morx(
    version: u16,
    default_flags: u32,
    feat_entries: &[(u16, u16, u32, u32)],
    subs: &[(u32, u32, &[u8])],
) -> Vec<u8> {
    let mut chain = Vec::new();
    let mut sub_bytes = Vec::new();
    for &(cov, sflags, body) in subs {
        let len = (12 + body.len()) as u32;
        pu32(&mut sub_bytes, len);
        pu32(&mut sub_bytes, cov);
        pu32(&mut sub_bytes, sflags);
        sub_bytes.extend_from_slice(body);
    }
    let chain_len = (16 + feat_entries.len() * 12 + sub_bytes.len()) as u32;
    pu32(&mut chain, default_flags);
    pu32(&mut chain, chain_len);
    pu32(&mut chain, feat_entries.len() as u32);
    pu32(&mut chain, subs.len() as u32);
    for &(ft, sel, en, dis) in feat_entries {
        pu16(&mut chain, ft);
        pu16(&mut chain, sel);
        pu32(&mut chain, en);
        pu32(&mut chain, dis);
    }
    chain.extend_from_slice(&sub_bytes);
    let mut out = Vec::new();
    pu16(&mut out, version);
    pu16(&mut out, 0);
    pu32(&mut out, 1);
    out.extend_from_slice(&chain);
    out
}

pub(super) fn wrap_kerx(version: u16, subs: &[(u32, u32, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    pu16(&mut out, version);
    pu16(&mut out, 0);
    pu32(&mut out, subs.len() as u32);
    for &(cov, tuples, body) in subs {
        pu32(&mut out, (12 + body.len()) as u32);
        pu32(&mut out, cov);
        pu32(&mut out, tuples);
        out.extend_from_slice(body);
    }
    out
}

#[test]
fn morx_ligature_non_contextual_contextual_rearrangement_and_insertion() {
    // Type 2 (ligature) in a morx v3 chain: [1, 2, 3] -> [9] using negative 30-bit signed offsets.
    // Classes: 0=EOT, 1=OOB, 2=DEL, 3=EOL, 4=gid1, 5=gid2, 6=gid3 (n_classes=7).
    let class_tbl = aat_lookup8(1, &[4, 5, 6]);
    let mut states = vec![0u16; 3 * 7];
    states[4] = 1; // state 0 + gid1 -> entry 1 (push, goto 1)
    states[7 + 5] = 2; // state 1 + gid2 -> entry 2 (push, goto 2)
    states[14 + 6] = 3; // state 2 + gid3 -> entry 3 (push + perform action 0, goto 0)
    let mut entries = Vec::new();
    for (ns, fl, ai) in [
        (0u16, 0u16, 0u16),
        (1, 0x8000, 0),
        (2, 0x8000, 0),
        (0, 0xA000, 0),
    ] {
        pu16(&mut entries, ns);
        pu16(&mut entries, fl);
        pu16(&mut entries, ai);
    }
    let mask30 = |v: i32| (v as u32) & 0x3FFF_FFFF;
    let mut actions = Vec::new();
    pu32(&mut actions, mask30(-3)); // pop gid 3 -> comp[0] = 0
    pu32(&mut actions, mask30(-1)); // pop gid 2 -> comp[1] = 1
    pu32(&mut actions, 0xC000_0000 | mask30(1)); // pop gid 1 -> comp[2] = 2, STORE|LAST -> lig[3] = 9
    let mut comps = Vec::new();
    for v in [0u16, 1, 2] {
        pu16(&mut comps, v);
    }
    let mut ligs = Vec::new();
    for v in [0u16, 0, 0, 9] {
        pu16(&mut ligs, v);
    }
    let mut lig_body = Vec::new();
    pu32(&mut lig_body, 7);
    let c_off = 28u32;
    let s_off = c_off + class_tbl.len() as u32;
    let e_off = s_off + (states.len() * 2) as u32;
    let a_off = e_off + entries.len() as u32;
    let comp_off = a_off + actions.len() as u32;
    let l_off = comp_off + comps.len() as u32;
    for v in [c_off, s_off, e_off, a_off, comp_off, l_off] {
        pu32(&mut lig_body, v);
    }
    lig_body.extend_from_slice(&class_tbl);
    for s in states {
        pu16(&mut lig_body, s);
    }
    lig_body.extend_from_slice(&entries);
    lig_body.extend_from_slice(&actions);
    lig_body.extend_from_slice(&comps);
    lig_body.extend_from_slice(&ligs);

    // Type 4 (non-contextual) guarded by feature bit 0x02 (vertical-only bit 0x8000_0000 skipped).
    let nc_body = aat_lookup8(4, &[7]);
    let morx = wrap_morx(
        3,
        0x03,
        &[(1, 3, 0, !0x01), (1, 2, 0x01, 0xFFFF_FFFF)], // liga off/on controls bit 0x01
        &[
            (0x0000_0002, 0x01, &lig_body),
            (0x0000_0004, 0x02, &nc_body),
            (0x8000_0004, 0x02, &aat_lookup8(7, &[8])), // vertical only -> skipped
        ],
    );
    assert_eq!(Morx::parse(&morx).unwrap().version(), 3);
    let mut feat = Vec::new();
    pu32(&mut feat, 0x0001_0000);
    pu16(&mut feat, 1);
    pu16(&mut feat, 0);
    pu32(&mut feat, 0);
    pu16(&mut feat, 1); // ligatures
    pu16(&mut feat, 1);
    pu32(&mut feat, 24);
    pu16(&mut feat, 0x4000);
    pi16(&mut feat, 256);
    pu16(&mut feat, 2);
    pi16(&mut feat, 257);
    assert_eq!(Feat::parse(&feat).unwrap().default_setting(1), Some(2));

    let mut tables = base_tables(12, &[('a', 1), ('b', 2), ('c', 3), ('d', 4)], &[500; 12]);
    tables.push((TAG_MORX, morx));
    tables.push((TAG_FEAT, feat));
    let sfnt = build_sfnt(tables);

    let gb = shape_buf(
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
            b.add('c', 2);
            b.add('d', 3);
        },
    );
    let gids: Vec<u32> = gb.glyph_infos().iter().map(|i| i.glyph_id).collect();
    let clusters: Vec<u32> = gb.glyph_infos().iter().map(|i| i.cluster).collect();
    assert_eq!(gids, [9, 7]);
    assert_eq!(clusters, [0, 3]);

    // Disabling `liga` via FeatureSelector suppresses the Type 2 ligature subtable.
    let gb_off = shape_buf(
        &sfnt,
        tags::LATN,
        Direction::LeftToRight,
        None,
        &[Feature::off(tags::LIGA)],
        None,
        |b| {
            b.add('a', 0);
            b.add('b', 1);
            b.add('c', 2);
        },
    );
    let gids_off: Vec<u32> = gb_off.glyph_infos().iter().map(|i| i.glyph_id).collect();
    assert_eq!(gids_off, [1, 2, 3]);

    // Type 0 rearrangement (verb 1: Ax -> xA) + Type 1 contextual + Type 5 insertion.
    let rc = aat_lookup8(1, &[4, 5]);
    let mut rs = vec![0u16; 2 * 6];
    rs[4] = 1; // state 0 + gid1 -> mark first, goto 1
    rs[6 + 5] = 2; // state 1 + gid2 -> mark last + verb 1, goto 0
    let mut re = Vec::new();
    for (ns, fl) in [(0u16, 0u16), (1, 0x8000), (0, 0x2001)] {
        pu16(&mut re, ns);
        pu16(&mut re, fl);
    }
    let mut rear = Vec::new();
    pu32(&mut rear, 6);
    pu32(&mut rear, 16);
    pu32(&mut rear, (16 + rc.len()) as u32);
    pu32(&mut rear, (16 + rc.len() + rs.len() * 2) as u32);
    rear.extend_from_slice(&rc);
    for s in rs {
        pu16(&mut rear, s);
    }
    rear.extend_from_slice(&re);

    // Type 1 contextual: when gid2 (now first) is followed by gid1, replace marked gid2 -> 6.
    let mut cs = vec![0u16; 2 * 6];
    cs[5] = 1; // gid2 -> set mark, goto 1
    cs[6 + 4] = 2; // gid1 -> subst mark with table 0, goto 0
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
    let subst0 = aat_lookup8(2, &[6]);
    let mut stbl = Vec::new();
    pu32(&mut stbl, 4);
    stbl.extend_from_slice(&subst0);
    let mut ctx = Vec::new();
    pu32(&mut ctx, 6);
    let cc_off = 20u32;
    let cs_off = cc_off + rc.len() as u32;
    let ce_off = cs_off + (cs.len() * 2) as u32;
    let cst_off = ce_off + ce.len() as u32;
    for v in [cc_off, cs_off, ce_off, cst_off] {
        pu32(&mut ctx, v);
    }
    ctx.extend_from_slice(&rc);
    for s in cs {
        pu16(&mut ctx, s);
    }
    ctx.extend_from_slice(&ce);
    ctx.extend_from_slice(&stbl);

    // Type 5 insertion: insert gid 8 before gid 6.
    let ic = aat_lookup8(6, &[4]);
    let mut is = vec![0u16; 5];
    is[4] = 1;
    let mut ie = Vec::new();
    pu16(&mut ie, 0);
    pu16(&mut ie, 0);
    pu16(&mut ie, 0xFFFF);
    pu16(&mut ie, 0xFFFF);
    pu16(&mut ie, 0);
    pu16(&mut ie, 0x0800 | (1 << 5)); // CURRENT_INSERT_BEFORE, count=1
    pu16(&mut ie, 0);
    pu16(&mut ie, 0xFFFF);
    let mut ins = Vec::new();
    pu32(&mut ins, 5);
    let ic_off = 20u32;
    let is_off = ic_off + ic.len() as u32;
    let ie_off = is_off + (is.len() * 2) as u32;
    let ia_off = ie_off + ie.len() as u32;
    for v in [ic_off, is_off, ie_off, ia_off] {
        pu32(&mut ins, v);
    }
    ins.extend_from_slice(&ic);
    for s in is {
        pu16(&mut ins, s);
    }
    ins.extend_from_slice(&ie);
    pu16(&mut ins, 8);

    let morx2 = wrap_morx(2, 1, &[], &[(0, 1, &rear), (1, 1, &ctx), (5, 1, &ins)]);
    let mut t2 = base_tables(10, &[('a', 1), ('b', 2)], &[500; 10]);
    t2.push((TAG_MORX, morx2));
    let sfnt2 = build_sfnt(t2);
    let gb2 = shape_buf(
        &sfnt2,
        tags::LATN,
        Direction::LeftToRight,
        None,
        &[],
        None,
        |b| {
            b.set_cluster_level(BufferClusterLevel::MonotoneCharacters);
            b.add('a', 0);
            b.add('b', 1);
        },
    );
    let gids2: Vec<u32> = gb2.glyph_infos().iter().map(|i| i.glyph_id).collect();
    let cl2: Vec<u32> = gb2.glyph_infos().iter().map(|i| i.cluster).collect();
    assert_eq!(gids2, [8, 6, 1]);
    assert_eq!(cl2, [0, 0, 0]);
}

#[test]
fn morx_insertion_bomb_and_dont_advance_loop_bounded() {
    let ic = aat_lookup8(1, &[4]);
    let mut is = vec![0u16; 5];
    is[4] = 1;
    let mut ie = Vec::new();
    for v in [0u16, 0, 0xFFFF, 0xFFFF, 0, 0x4000 | (31 << 5), 0, 0xFFFF] {
        pu16(&mut ie, v);
    }
    let mut ins = Vec::new();
    pu32(&mut ins, 5);
    pu32(&mut ins, 20);
    pu32(&mut ins, (20 + ic.len()) as u32);
    pu32(&mut ins, (20 + ic.len() + is.len() * 2) as u32);
    pu32(&mut ins, (20 + ic.len() + is.len() * 2 + ie.len()) as u32);
    ins.extend_from_slice(&ic);
    for s in is {
        pu16(&mut ins, s);
    }
    ins.extend_from_slice(&ie);
    for _ in 0..31 {
        pu16(&mut ins, 1);
    }
    let mut t = base_tables(4, &[('a', 1)], &[500; 4]);
    t.push((TAG_MORX, wrap_morx(2, 1, &[], &[(5, 1, &ins)])));
    let sfnt = build_sfnt(t);
    let font = FontRef::from_data(&sfnt).unwrap();
    let data = ShaperData::new(&font);
    let shaper = data.shaper(&font).build();
    let mut buf = UnicodeBuffer::new();
    buf.add('a', 0);
    assert_eq!(
        shaper.try_shape(buf, ShapeOptions::new()).unwrap_err(),
        FontError::ExpansionLimitExceeded
    );
}

#[test]
fn kerx_formats_0_1_2_4_6_and_ankr() {
    // Format 0: (1, 2) -> -30.
    let mut f0 = Vec::new();
    for v in [1u32, 0, 0, 0] {
        pu32(&mut f0, v);
    }
    pu16(&mut f0, 1);
    pu16(&mut f0, 2);
    pi16(&mut f0, -30);

    // Format 2: offsets are relative to the FULL subtable (including 12-byte header).
    // (1, 2) -> left row index 2 (gid 1), right col index 1 (gid 2) -> array[3] = -20.
    let left2 = aat_lookup8(1, &[2]);
    let right2 = aat_lookup8(2, &[1]);
    let l2_off = 12 + 16;
    let r2_off = l2_off + left2.len();
    let a2_off = r2_off + right2.len();
    let mut f2 = Vec::new();
    pu32(&mut f2, 4);
    pu32(&mut f2, l2_off as u32);
    pu32(&mut f2, r2_off as u32);
    pu32(&mut f2, a2_off as u32);
    f2.extend_from_slice(&left2);
    f2.extend_from_slice(&right2);
    for v in [0i16, 0, 0, -20] {
        pi16(&mut f2, v);
    }

    // Format 6 (long): (2, 3) -> -15.
    let left6 = aat_lookup10_u32(2, &[2]);
    let right6 = aat_lookup10_u32(3, &[1]);
    let l6_off = 12 + 24;
    let r6_off = l6_off + left6.len();
    let a6_off = r6_off + right6.len();
    let mut f6 = Vec::new();
    pu32(&mut f6, 1); // VALUES_ARE_LONG
    pu16(&mut f6, 2);
    pu16(&mut f6, 2);
    pu32(&mut f6, l6_off as u32);
    pu32(&mut f6, r6_off as u32);
    pu32(&mut f6, a6_off as u32);
    pu32(&mut f6, 0);
    f6.extend_from_slice(&left6);
    f6.extend_from_slice(&right6);
    for v in [0i32, 0, 0, -15] {
        pi32(&mut f6, v);
    }

    // Format 1: push gid 1, on gid 2 apply -10 (odd terminator bit: -10 | 1 = -9 -> masked -10).
    let c1 = aat_lookup8(1, &[4, 5]);
    let mut s1 = vec![0u16; 2 * 6];
    s1[4] = 1;
    s1[6 + 5] = 2;
    let mut e1 = Vec::new();
    for (ns, fl, ai) in [(0u16, 0u16, 0xFFFFu16), (1, 0x8000, 0xFFFF), (0, 0, 0)] {
        pu16(&mut e1, ns);
        pu16(&mut e1, fl);
        pu16(&mut e1, ai);
    }
    let mut f1 = Vec::new();
    pu32(&mut f1, 6);
    pu32(&mut f1, 20);
    pu32(&mut f1, (20 + c1.len()) as u32);
    pu32(&mut f1, (20 + c1.len() + s1.len() * 2) as u32);
    pu32(&mut f1, (20 + c1.len() + s1.len() * 2 + e1.len()) as u32);
    f1.extend_from_slice(&c1);
    for s in s1 {
        pu16(&mut f1, s);
    }
    f1.extend_from_slice(&e1);
    pi16(&mut f1, -10 | 1);

    // Format 4 (anchor points via `ankr`): mark gid 3 anchor (200, 600), curr gid 4 anchor (50, 450).
    let c4 = aat_lookup8(3, &[4, 5]);
    let mut s4 = vec![0u16; 2 * 6];
    s4[4] = 1;
    s4[6 + 5] = 2;
    let mut e4 = Vec::new();
    for (ns, fl, ai) in [(0u16, 0u16, 0xFFFFu16), (1, 0x8000, 0xFFFF), (0, 0, 0)] {
        pu16(&mut e4, ns);
        pu16(&mut e4, fl);
        pu16(&mut e4, ai);
    }
    let act4_off = 20 + c4.len() + s4.len() * 2 + e4.len();
    let mut f4 = Vec::new();
    pu32(&mut f4, 6);
    pu32(&mut f4, 20);
    pu32(&mut f4, (20 + c4.len()) as u32);
    pu32(&mut f4, (20 + c4.len() + s4.len() * 2) as u32);
    pu32(&mut f4, (1 << 30) | act4_off as u32);
    f4.extend_from_slice(&c4);
    for s in s4 {
        pu16(&mut f4, s);
    }
    f4.extend_from_slice(&e4);
    pu16(&mut f4, 0);
    pu16(&mut f4, 0);

    let ankr_lk = aat_lookup8(3, &[0, 8]);
    let mut ankr = Vec::new();
    pu16(&mut ankr, 0);
    pu16(&mut ankr, 0);
    pu32(&mut ankr, 12);
    pu32(&mut ankr, (12 + ankr_lk.len()) as u32);
    ankr.extend_from_slice(&ankr_lk);
    pu32(&mut ankr, 1);
    pi16(&mut ankr, 200);
    pi16(&mut ankr, 600);
    pu32(&mut ankr, 1);
    pi16(&mut ankr, 50);
    pi16(&mut ankr, 450);
    assert_eq!(
        Ankr::parse(&ankr).unwrap().anchor(GlyphId(3), 0),
        Some((200, 600))
    );

    let kerx = wrap_kerx(
        2,
        &[
            (0, 0, &f0),
            (2, 0, &f2),
            (6, 0, &f6),
            (1, 0, &f1),
            (4, 0, &f4),
        ],
    );
    let parsed = Kerx::parse(&kerx).unwrap();
    assert_eq!(parsed.pair_value(GlyphId(1), GlyphId(2)), -50);
    assert_eq!(parsed.pair_value(GlyphId(2), GlyphId(3)), -15);

    let mut t = base_tables(
        6,
        &[('a', 1), ('b', 2), ('c', 3), ('d', 4)],
        &[0, 500, 500, 400, 0],
    );
    t.push((TAG_KERX, kerx));
    t.push((TAG_ANKR, ankr));
    let sfnt = build_sfnt(t);
    let gb = shape_buf(
        &sfnt,
        tags::LATN,
        Direction::LeftToRight,
        None,
        &[],
        None,
        |b| b.push_str("abcd"),
    );
    let pos = gb.glyph_positions();
    assert_eq!(pos[0].x_advance, 440); // 500 - 30 - 20 - 10
    assert_eq!(pos[1].x_advance, 485); // 500 - 15
    assert_eq!(pos[3].x_offset, -250); // (200 - 50) - 400
    assert_eq!(pos[3].y_offset, 150); // 600 - 450
}

#[test]
fn trak_interpolation_and_toggle() {
    // Two tracks bracketing 0.0: track -1.0 -> [20, -20], track +1.0 -> [40, 0] => track 0 -> [30, -10].
    // Sizes: 10.0 pt and 30.0 pt.
    let mut trak = Vec::new();
    pu32(&mut trak, 0x0001_0000);
    pu16(&mut trak, 0);
    pu16(&mut trak, 12); // horiz offset
    pu16(&mut trak, 0);
    pu16(&mut trak, 0);
    // TrackData at 12: nTracks=2, nSizes=2, sizeTableOffset=36
    pu16(&mut trak, 2);
    pu16(&mut trak, 2);
    pu32(&mut trak, 36);
    // Entry 0 (track -1.0) at 20 -> values at 44
    pi32(&mut trak, -0x0001_0000);
    pu16(&mut trak, 0);
    pu16(&mut trak, 44);
    // Entry 1 (track +1.0) at 28 -> values at 48
    pi32(&mut trak, 0x0001_0000);
    pu16(&mut trak, 0);
    pu16(&mut trak, 48);
    // Size table at 36
    pi32(&mut trak, 10 << 16);
    pi32(&mut trak, 30 << 16);
    // Track 0 values at 44
    pi16(&mut trak, 20);
    pi16(&mut trak, -20);
    // Track 1 values at 48
    pi16(&mut trak, 40);
    pi16(&mut trak, 0);

    let parsed = Trak::parse(&trak).unwrap();
    assert_eq!(parsed.horizontal_tracking_i32(6.0), 30);
    assert_eq!(parsed.horizontal_tracking_i32(20.0), 10);
    assert_eq!(parsed.horizontal_tracking_i32(40.0), -10);

    let mut t = base_tables(4, &[('a', 1), ('\u{0301}', 2)], &[0, 500, 0]);
    t.push((TAG_TRAK, trak));
    let sfnt = build_sfnt(t);
    let g_on = shape_buf(
        &sfnt,
        tags::LATN,
        Direction::LeftToRight,
        None,
        &[],
        Some(20.0),
        |b| b.push_str("a\u{0301}"),
    );
    let g_off = shape_buf(
        &sfnt,
        tags::LATN,
        Direction::LeftToRight,
        None,
        &[Feature::off(TAG_TRAK)],
        Some(20.0),
        |b| b.push_str("a\u{0301}"),
    );
    assert_eq!(g_on.glyph_positions()[0].x_advance, 510);
    assert_eq!(g_on.glyph_positions()[1].x_advance, 0);
    assert_eq!(g_off.glyph_positions()[0].x_advance, 500);
}

#[test]
fn kerx_skipped_when_gpos_present() {
    let mut f0 = Vec::new();
    for v in [1u32, 0, 0, 0] {
        pu32(&mut f0, v);
    }
    pu16(&mut f0, 1);
    pu16(&mut f0, 2);
    pi16(&mut f0, -40);
    // Minimal empty GPOS v1.0 header with 0 scripts, 0 features, 0 lookups.
    let mut gpos = Vec::new();
    for v in [1u16, 0, 10, 12, 14, 0, 0, 0] {
        pu16(&mut gpos, v);
    }
    let mut t = base_tables(4, &[('a', 1), ('b', 2)], &[0, 500, 500]);
    t.push((TAG_KERX, wrap_kerx(2, &[(0, 0, &f0)])));
    t.push((tags::GPOS, gpos.clone()));
    let sfnt_no_gsub = build_sfnt(t.clone());
    // Without GSUB (and without morx), HarfBuzz prefers kerx over GPOS (HarfBuzz #3008).
    let gb_no_gsub = shape_buf(&sfnt_no_gsub, tags::LATN, Direction::LeftToRight, None, &[], None, |b| {
        b.push_str("ab")
    });
    assert_eq!(gb_no_gsub.glyph_positions()[0].x_advance, 460);

    // With GSUB present (and no morx), GPOS suppresses kerx.
    t.push((tags::GSUB, gpos));
    let sfnt_with_gsub = build_sfnt(t);
    let gb_with_gsub = shape_buf(&sfnt_with_gsub, tags::LATN, Direction::LeftToRight, None, &[], None, |b| {
        b.push_str("ab")
    });
    assert_eq!(gb_with_gsub.glyph_positions()[0].x_advance, 500);
}

#[test]
fn morx_insertion_marked_cursor_and_oob_action_guards() {
    const SET_MARK: u16 = 0x8000;
    const DONT_ADV: u16 = 0x4000;
    const CURR_BEFORE: u16 = 0x0800;
    const MARK_BEFORE: u16 = 0x0400;
    const NONE: u16 = 0xFFFF;
    const NOP: (u16, u16, u16, u16) = (0, 0, NONE, NONE);

    let run = |n_cls: usize,
               n_states: usize,
               cls_vals: &[u16],
               edges: &[(usize, usize, u16)],
               entries: &[(u16, u16, u16, u16)],
               actions: &[u16],
               text: &str| {
        let ic = aat_lookup8(1, cls_vals);
        let mut states = vec![0u16; n_states * n_cls];
        for &(st, cl, en) in edges {
            states[st * n_cls + cl] = en;
        }
        let mut ie = Vec::new();
        for &(ns, fl, ci, mi) in entries {
            for v in [ns, fl, ci, mi] {
                pu16(&mut ie, v);
            }
        }
        let is_off = 20 + ic.len() as u32;
        let ie_off = is_off + (states.len() * 2) as u32;
        let ia_off = ie_off + ie.len() as u32;
        let mut ins = Vec::new();
        for v in [n_cls as u32, 20, is_off, ie_off, ia_off] {
            pu32(&mut ins, v);
        }
        ins.extend_from_slice(&ic);
        for s in states {
            pu16(&mut ins, s);
        }
        ins.extend_from_slice(&ie);
        for &a in actions {
            pu16(&mut ins, a);
        }
        let mut t = base_tables(12, &[('a', 1), ('b', 2), ('c', 3)], &[500; 12]);
        t.push((TAG_MORX, wrap_morx(2, 1, &[], &[(5, 1, &ins)])));
        let sfnt = build_sfnt(t);
        shape_buf(&sfnt, tags::LATN, Direction::LeftToRight, None, &[], None, |b| b.push_str(text))
            .glyph_infos()
            .iter()
            .map(|g| g.glyph_id)
            .collect::<Vec<_>>()
    };

    // OOB mark insertion (idx=1, count=2 on 2-glyph table) leaves idx and mark untouched.
    assert_eq!(
        run(
            7, 3, &[4, 5, 6],
            &[(0, 4, 1), (1, 5, 2), (2, 6, 3)],
            &[NOP, (1, SET_MARK, NONE, NONE), (2, MARK_BEFORE | 2, NONE, 1), (0, MARK_BEFORE | 1, NONE, 0)],
            &[9, 8],
            "abc",
        ),
        [9, 1, 2, 3],
    );
    // OOB current insertion (advancing and DONT_ADV) leaves idx untouched.
    assert_eq!(
        run(
            6, 2, &[4, 5],
            &[(0, 4, 1), (1, 5, 2)],
            &[NOP, (1, 1 << 5, 5, NONE), (0, CURR_BEFORE | (1 << 5), 0, NONE)],
            &[9],
            "ab",
        ),
        [1, 9, 2],
    );
    assert_eq!(
        run(
            5, 2, &[4],
            &[(0, 4, 1), (1, 4, 2)],
            &[NOP, (1, (1 << 5) | DONT_ADV, 1, NONE), (0, 1 << 5, 0, NONE)],
            &[9],
            "a",
        ),
        [1, 9],
    );
    // m == idx, !before: keep idx on original glyph for SET_MARK, then skip post-inserted glyphs.
    assert_eq!(
        run(
            6, 3, &[4, 5],
            &[(0, 4, 1), (1, 4, 2), (2, 5, 3)],
            &[NOP, (1, SET_MARK | DONT_ADV, NONE, NONE), (2, SET_MARK | 2, NONE, 0), (0, MARK_BEFORE | 1, NONE, 2)],
            &[5, 6, 9],
            "ab",
        ),
        [9, 1, 5, 6, 2],
    );
    // m == idx, !before with current insertion before and after original current glyph.
    assert_eq!(
        run(
            6, 3, &[4, 5],
            &[(0, 4, 1), (1, 4, 2), (2, 5, 3)],
            &[NOP, (1, SET_MARK | DONT_ADV, NONE, NONE), (2, 2 | CURR_BEFORE | (1 << 5), 2, 0), (0, 1 << 5, 3, NONE)],
            &[5, 6, 7, 9],
            "ab",
        ),
        [7, 1, 5, 6, 2, 9],
    );
    assert_eq!(
        run(
            6, 3, &[4, 5],
            &[(0, 4, 1), (1, 4, 2), (2, 5, 3)],
            &[NOP, (1, SET_MARK | DONT_ADV, NONE, NONE), (2, 2 | (1 << 5), 2, 0), (0, 1 << 5, 3, NONE)],
            &[5, 6, 7, 9],
            "ab",
        ),
        [1, 7, 5, 6, 2, 9],
    );
    // m == idx, !before with DONT_ADV does not skip idx + 1 (no curr, curr after, curr before).
    assert_eq!(
        run(
            6, 4, &[4, 1, 1, 1, 5],
            &[(0, 4, 1), (1, 4, 2), (2, 4, 3), (3, 5, 4)],
            &[NOP, (1, SET_MARK | DONT_ADV, NONE, NONE), (2, 2 | DONT_ADV, NONE, 0), (3, 0, NONE, NONE), (0, 1 << 5, 2, NONE)],
            &[5, 6, 9],
            "ab",
        ),
        [1, 5, 9, 6, 2],
    );
    assert_eq!(
        run(
            6, 3, &[4, 1, 1, 1, 1, 1, 5],
            &[(0, 4, 1), (1, 4, 2), (2, 5, 3)],
            &[NOP, (1, SET_MARK | DONT_ADV, NONE, NONE), (2, 2 | (1 << 5) | DONT_ADV, 2, 0), (0, 1 << 5, 3, NONE)],
            &[5, 6, 7, 9],
            "ab",
        ),
        [1, 7, 9, 5, 6, 2],
    );
    assert_eq!(
        run(
            6, 4, &[4, 1, 1, 1, 1, 1, 5],
            &[(0, 4, 1), (1, 4, 2), (2, 5, 3), (3, 0, 4), (3, 1, 4), (3, 2, 4), (3, 3, 4), (3, 4, 4), (3, 5, 4)],
            &[NOP, (1, SET_MARK | DONT_ADV, NONE, NONE), (2, 2 | CURR_BEFORE | (1 << 5) | DONT_ADV, 2, 0), (3, 1 << 5, 3, NONE), (3, 0, NONE, NONE)],
            &[5, 6, 7, 9],
            "a",
        ),
        [7, 9, 1, 5, 6],
    );
    // m == idx, before shifts idx and mark immediately so curr_before lands right before 'a'.
    assert_eq!(
        run(
            6, 3, &[4, 5],
            &[(0, 4, 1), (1, 4, 2), (2, 5, 3)],
            &[NOP, (1, SET_MARK | DONT_ADV, NONE, NONE), (2, MARK_BEFORE | 2 | CURR_BEFORE | (1 << 5), 2, 0), (0, 1 << 5, 3, NONE)],
            &[5, 6, 7, 9],
            "ab",
        ),
        [5, 6, 7, 1, 2, 9],
    );
    // Current insertion at <= mark shifts mark so it stays on the original glyph 'a'.
    assert_eq!(
        run(
            6, 2, &[4, 5],
            &[(0, 4, 1), (1, 5, 2)],
            &[NOP, (1, SET_MARK | CURR_BEFORE | (1 << 5), 0, NONE), (0, MARK_BEFORE | 1, NONE, 1)],
            &[7, 9],
            "ab",
        ),
        [7, 9, 1, 2],
    );
    // Current insertion before mark with DONT_ADV keeps mark on 'a' without skipping 'a' later.
    assert_eq!(
        run(
            6, 4, &[4, 1, 1, 1, 1, 1, 5],
            &[
                (0, 4, 1), (1, 5, 2), (2, 4, 3),
                (3, 0, 4), (3, 1, 4), (3, 2, 4), (3, 3, 4), (3, 4, 4), (3, 5, 4),
            ],
            &[
                NOP,
                (1, SET_MARK | CURR_BEFORE | (1 << 5) | DONT_ADV, 0, NONE),
                (2, 1, NONE, 1),
                (3, 1 << 5, 2, NONE),
                (3, 0, NONE, NONE),
            ],
            &[7, 8, 9],
            "a",
        ),
        [7, 1, 9, 8],
    );
}
