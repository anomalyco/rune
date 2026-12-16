mod common;

use common::{
    Cmd, Sink, anchor1, approx, base_tables, build_ext, build_ivs, build_layout, build_lookup,
    build_sfnt, cff_index, classdef1, cov1, cs_int, emit_dict_i32, gsub_multiple, gsub_single2,
    pi16, pu16, pu32,
};
use rune_font::{
    AsciiCache, Cff, Cff2, Colr, Direction, F2Dot14, FeatureSetting, FontError, FontRef, GlyphId,
    GposKern, Kern, LatinKern, MAX_LOOKUP_OPS, Paint, SFNT_TRUETYPE, ShapeBuffer, ShapePlan, Tag,
    lookup_flag,
    tags,
};

#[test]
fn p1_1_rtl_and_ltr_cursive_chain() {
    // 1: adv 500, exit (100,10); 2: adv 400, entry (300,20) exit (80,5); 3: adv 450, entry (350,50).
    let cov = cov1(&[1, 2, 3]);
    let mut s3 = Vec::new();
    let a = 18 + cov.len() as u16;
    for v in [1u16, 18, 3, 0, a, a + 6, a + 12, a + 18, 0] {
        pu16(&mut s3, v);
    }
    s3.extend_from_slice(&cov);
    s3.extend_from_slice(&anchor1(100, 10));
    s3.extend_from_slice(&anchor1(300, 20));
    s3.extend_from_slice(&anchor1(80, 5));
    s3.extend_from_slice(&anchor1(350, 50));

    // SinglePos adding initial x_offsets (1 -> +15, 2 -> -5) to verify LTR preserves existing x_offset.
    let mut s1 = Vec::new();
    let c12 = cov1(&[1, 2]);
    for v in [2u16, 12, 0x0001, 2] {
        pu16(&mut s1, v);
    }
    pi16(&mut s1, 15);
    pi16(&mut s1, -5);
    s1.extend_from_slice(&c12);

    let l_pre = build_lookup(1, 0, None, &[&s1]);
    let l_rtl = build_lookup(3, lookup_flag::RIGHT_TO_LEFT, None, &[&s3]);
    let l_ltr = build_lookup(3, 0, None, &[&s3]);
    let gpos = build_layout(
        &[
            (Tag::new(*b"ccur"), &[1]),
            (Tag::new(*b"lcur"), &[0, 2]),
        ],
        &[l_pre, l_rtl, l_ltr],
        None,
    );
    let mut tables = base_tables(4, &[('a', 1), ('b', 2), ('c', 3)], &[0, 500, 400, 450]);
    tables.push((tags::GPOS, gpos));
    let sfnt = build_sfnt(SFNT_TRUETYPE, tables);
    let font = FontRef::from_data(&sfnt).unwrap();
    let mut buf = ShapeBuffer::new();

    // RTL 3-glyph chain: visual [c(3), b(2), a(1)].
    let p_rtl = ShapePlan::new(
        &font,
        tags::DFLT,
        None,
        Direction::Rtl,
        &[FeatureSetting::on(Tag::new(*b"ccur"))],
        &[],
    )
    .unwrap();
    p_rtl.shape(&font, "abc", &[], &mut buf).unwrap();
    let g = buf.glyphs();
    assert_eq!((g[0].gid.0, g[1].gid.0, g[2].gid.0), (3, 2, 1));
    assert!(approx(g[0].x_advance, 350.0) && approx(g[0].x_offset, 0.0) && approx(g[0].y_offset, 0.0));
    assert!(approx(g[1].x_advance, 220.0) && approx(g[1].x_offset, -80.0) && approx(g[1].y_offset, 45.0));
    assert!(approx(g[2].x_advance, 400.0) && approx(g[2].x_offset, -100.0) && approx(g[2].y_offset, 55.0));

    // LTR preserving pre-existing x_offsets (a=+15, b=-5).
    let p_ltr = ShapePlan::new(
        &font,
        tags::DFLT,
        None,
        Direction::Ltr,
        &[FeatureSetting::on(Tag::new(*b"lcur"))],
        &[],
    )
    .unwrap();
    p_ltr.shape(&font, "ab", &[], &mut buf).unwrap();
    let g = buf.glyphs();
    assert!(approx(g[0].x_advance, 115.0) && approx(g[0].x_offset, 15.0));
    assert!(approx(g[1].x_advance, 105.0) && approx(g[1].x_offset, -300.0));
}

#[test]
fn p1_2_pair_pos_fmt1_device_relative_to_pair_set() {
    let ivs = build_ivs(&[-30], &[]);
    let mut gdef = Vec::new();
    for v in [1u16, 3, 0, 0, 0, 0, 0] {
        pu16(&mut gdef, v);
    }
    pu32(&mut gdef, 18);
    gdef.extend_from_slice(&ivs);

    let c1 = cov1(&[1]);
    let mut s2 = Vec::new();
    for v in [1u16, 12, 0x0044, 0, 1, (12 + c1.len()) as u16] {
        pu16(&mut s2, v);
    }
    s2.extend_from_slice(&c1);
    // PairSet: count=1, (second=2, xAdv=-10, xAdvDevice=8 relative to PairSet), then VariationIndex(0,0,0x8000).
    pu16(&mut s2, 1);
    pu16(&mut s2, 2);
    pi16(&mut s2, -10);
    pu16(&mut s2, 8);
    for v in [0u16, 0, 0x8000] {
        pu16(&mut s2, v);
    }
    let gpos = build_layout(&[(tags::KERN, &[0])], &[build_lookup(2, 0, None, &[&s2])], None);
    let mut tables = base_tables(3, &[('a', 1), ('b', 2)], &[0, 500, 400]);
    tables.push((tags::GDEF, gdef));
    tables.push((tags::GPOS, gpos));
    let sfnt = build_sfnt(SFNT_TRUETYPE, tables);
    let font = FontRef::from_data(&sfnt).unwrap();
    let plan = ShapePlan::new(&font, tags::DFLT, None, Direction::Ltr, &[], &[]).unwrap();
    let mut buf = ShapeBuffer::new();

    plan.shape(&font, "ab", &[], &mut buf).unwrap();
    assert!(approx(buf.glyphs()[0].x_advance, 490.0));
    plan.shape(&font, "ab", &[F2Dot14::ONE], &mut buf).unwrap();
    assert!(approx(buf.glyphs()[0].x_advance, 460.0));
}

fn lig_sub(first: u16, second: u16, lig: u16) -> Vec<u8> {
    let c = cov1(&[first]);
    let mut o = Vec::new();
    for v in [1u16, 8, 1, (8 + c.len()) as u16] {
        pu16(&mut o, v);
    }
    o.extend_from_slice(&c);
    for v in [1u16, 4, lig, 2, second] {
        pu16(&mut o, v);
    }
    o
}

fn mark_to_lig_sub(marks: &[u16], lig: u16, anchors: &[(i16, i16)]) -> Vec<u8> {
    let cm = cov1(marks);
    let cl = cov1(&[lig]);
    let mut ma = Vec::new();
    pu16(&mut ma, marks.len() as u16);
    let a_off = 2 + marks.len() as u16 * 4;
    for _ in marks {
        pu16(&mut ma, 0);
        pu16(&mut ma, a_off);
    }
    ma.extend_from_slice(&anchor1(0, 0));

    let mut la = Vec::new();
    pu16(&mut la, 1);
    pu16(&mut la, 4);
    pu16(&mut la, anchors.len() as u16);
    let mut ao = 2 + anchors.len() as u16 * 2;
    for _ in anchors {
        pu16(&mut la, ao);
        ao += 6;
    }
    for &(x, y) in anchors {
        la.extend_from_slice(&anchor1(x, y));
    }
    let mut o = Vec::new();
    let mut off = 12u16;
    pu16(&mut o, 1);
    pu16(&mut o, off); off += cm.len() as u16;
    pu16(&mut o, off); off += cl.len() as u16;
    pu16(&mut o, 1);
    pu16(&mut o, off); off += ma.len() as u16;
    pu16(&mut o, off);
    for s in [cm.as_slice(), &cl, &ma, &la] {
        o.extend_from_slice(s);
    }
    o
}

#[test]
fn p1_3_nested_ligature_mark_components() {
    // 1=a, 2=f, 3=i, 4=fi(Lig), 5=afi(Lig), 6=m1(Mark), 7=m2(Mark), 8=l, 9=fil(Lig)
    let cd = classdef1(1, &[1, 1, 1, 2, 2, 3, 3, 1, 2]);
    let mut gdef = Vec::new();
    for v in [1u16, 0, 12, 0, 0, 0] { pu16(&mut gdef, v); }
    gdef.extend_from_slice(&cd);

    let l0 = build_lookup(4, lookup_flag::IGNORE_MARKS, None, &[&lig_sub(2, 3, 4)]);
    let l1 = build_lookup(4, lookup_flag::IGNORE_MARKS, None, &[&lig_sub(1, 4, 5)]);
    let l2 = build_lookup(4, lookup_flag::IGNORE_MARKS, None, &[&lig_sub(4, 8, 9)]);
    let gsub = build_layout(&[(tags::LIGA, &[0, 1, 2])], &[l0, l1, l2], None);

    let m_afi = mark_to_lig_sub(&[6, 7], 5, &[(100, 0), (200, 0), (300, 0)]);
    let m_fil = mark_to_lig_sub(&[6, 7], 9, &[(100, 0), (200, 0), (300, 0)]);
    let gpos = build_layout(&[(tags::MARK, &[0])], &[build_lookup(5, 0, None, &[&m_afi, &m_fil])], None);

    let cmap = [('a', 1), ('f', 2), ('i', 3), ('l', 8), ('m', 6), ('n', 7)];
    let mut tables = base_tables(10, &cmap, &[0, 300, 300, 300, 500, 600, 0, 0, 300, 600]);
    tables.push((tags::GDEF, gdef));
    tables.push((tags::GSUB, gsub));
    tables.push((tags::GPOS, gpos));
    let sfnt = build_sfnt(SFNT_TRUETYPE, tables);
    let font = FontRef::from_data(&sfnt).unwrap();
    let plan = ShapePlan::new(&font, tags::DFLT, None, Direction::Ltr, &[], &[]).unwrap();
    let mut buf = ShapeBuffer::new();

    // Right-nested: a + (f + m + i) + n -> afi + m(comp 1 -> 200-600=-400) + n(comp 2 -> 300-600=-300).
    plan.shape(&font, "afmin", &[], &mut buf).unwrap();
    assert_eq!(buf.len(), 3);
    assert_eq!(buf.glyphs()[0].gid, GlyphId(5));
    assert!(approx(buf.glyphs()[1].x_offset, -400.0), "got {}", buf.glyphs()[1].x_offset);
    assert!(approx(buf.glyphs()[2].x_offset, -300.0), "got {}", buf.glyphs()[2].x_offset);

    // Left-nested: (f + i) + m + l -> fil + m(comp 1 -> 200-600=-400, NOT comp 0!).
    plan.shape(&font, "fiml", &[], &mut buf).unwrap();
    assert_eq!(buf.len(), 2);
    assert_eq!(buf.glyphs()[0].gid, GlyphId(9));
    assert!(approx(buf.glyphs()[1].x_offset, -400.0), "got {}", buf.glyphs()[1].x_offset);
}

#[test]
fn p1_4_mark_to_mark_ligature_components() {
    let cd = classdef1(1, &[1, 1, 2, 3, 3]);
    let mut gdef = Vec::new();
    for v in [1u16, 0, 12, 0, 0, 0] { pu16(&mut gdef, v); }
    gdef.extend_from_slice(&cd);

    let gsub = build_layout(
        &[(tags::LIGA, &[0])],
        &[build_lookup(4, lookup_flag::IGNORE_MARKS, None, &[&lig_sub(1, 2, 3)])],
        None,
    );
    let mtl = mark_to_lig_sub(&[4, 5], 3, &[(100, 100), (300, 100)]);
    let (cm1, cm2) = (cov1(&[5]), cov1(&[4]));
    let mut m1a = Vec::new();
    for v in [1u16, 0, 6] { pu16(&mut m1a, v); }
    m1a.extend_from_slice(&anchor1(0, 0));
    let mut m2a = Vec::new();
    for v in [1u16, 4] { pu16(&mut m2a, v); }
    m2a.extend_from_slice(&anchor1(0, 50));
    let mut s6 = Vec::new();
    let mut off = 12u16;
    pu16(&mut s6, 1);
    pu16(&mut s6, off); off += cm1.len() as u16;
    pu16(&mut s6, off); off += cm2.len() as u16;
    pu16(&mut s6, 1);
    pu16(&mut s6, off); off += m1a.len() as u16;
    pu16(&mut s6, off);
    for s in [cm1.as_slice(), &cm2, &m1a, &m2a] { s6.extend_from_slice(s); }

    let gpos = build_layout(
        &[(tags::MARK, &[0]), (tags::MKMK, &[1])],
        &[build_lookup(5, 0, None, &[&mtl]), build_lookup(6, 0, None, &[&s6])],
        None,
    );
    let mut tables = base_tables(6, &[('a', 1), ('b', 2), ('m', 4), ('n', 5)], &[0, 300, 300, 600, 0, 0]);
    tables.push((tags::GDEF, gdef));
    tables.push((tags::GSUB, gsub));
    tables.push((tags::GPOS, gpos));
    let sfnt = build_sfnt(SFNT_TRUETYPE, tables);
    let font = FontRef::from_data(&sfnt).unwrap();
    let plan = ShapePlan::new(&font, tags::DFLT, None, Direction::Ltr, &[], &[]).unwrap();
    let mut buf = ShapeBuffer::new();

    // Trailing untagged mark 'n' must NOT stack onto comp-1 mark 'm'.
    plan.shape(&font, "ambn", &[], &mut buf).unwrap();
    assert!(approx(buf.glyphs()[2].y_offset, 100.0), "got {}", buf.glyphs()[2].y_offset);

    // Same-component marks 'm' and 'n' MUST stack onto each other.
    plan.shape(&font, "amnb", &[], &mut buf).unwrap();
    assert!(approx(buf.glyphs()[2].y_offset, 150.0), "got {}", buf.glyphs()[2].y_offset);
}

#[test]
fn p1_6_rtl_no_double_mirroring() {
    let gsub = build_layout(
        &[(tags::RTLM, &[0])],
        &[build_lookup(1, 0, None, &[&gsub_single2(&[1, 2, 3], &[2, 1, 4])])],
        None,
    );
    // U+2208 has mirroring U+220B which is absent from cmap, so rtlm must mirror 3 -> 4;
    // '(' and ')' both exist in cmap, so rtlm must NOT re-mirror them back!
    let mut tables = base_tables(5, &[('(', 1), (')', 2), ('\u{2208}', 3)], &[500; 5]);
    tables.push((tags::GSUB, gsub));
    let sfnt = build_sfnt(SFNT_TRUETYPE, tables);
    let font = FontRef::from_data(&sfnt).unwrap();
    let plan = ShapePlan::new(&font, tags::DFLT, None, Direction::Rtl, &[], &[]).unwrap();
    let mut buf = ShapeBuffer::new();
    plan.shape(&font, "(\u{2208})", &[], &mut buf).unwrap();
    let gids: Vec<u16> = buf.glyphs().iter().map(|g| g.gid.0).collect();
    assert_eq!(gids, vec![1, 4, 2]);
}

#[test]
fn p1_7_cff1_seac_composite() {
    // GID 1='e'(SID 70, code 101), GID 2=acute(SID 125, code 194), GID 3=seac, GID 4=seac+width, GID 5=nested, GID 6=bad.
    let g0 = vec![14];
    let mut g_base = Vec::new();
    for v in [10, 20] { cs_int(&mut g_base, v); }
    g_base.push(21);
    cs_int(&mut g_base, 40);
    g_base.extend_from_slice(&[6, 14]);
    let mut g_acc = Vec::new();
    for v in [0, 5] { cs_int(&mut g_acc, v); }
    g_acc.push(21);
    cs_int(&mut g_acc, 15);
    g_acc.extend_from_slice(&[6, 14]);
    let make_seac = |vals: &[i32]| {
        let mut o = Vec::new();
        for &v in vals { cs_int(&mut o, v); }
        o.push(14);
        o
    };
    let g3 = make_seac(&[100, 200, 101, 194]);
    let g4 = make_seac(&[50, 100, 200, 101, 194]);
    let g5 = make_seac(&[0, 0, 65, 194]); // code 65 -> SID 34 -> GID 3 (nested seac)
    let g6 = make_seac(&[0, 0, 0, 194]); // invalid code 0

    let cs_idx = cff_index(&[&g0, &g_base, &g_acc, &g3, &g4, &g5, &g6], false);
    // Charset Format 0 for GIDs 1..=6.
    let mut charset = vec![0u8];
    for sid in [70u16, 125, 34, 35, 36, 37] { pu16(&mut charset, sid); }
    let name_idx = cff_index(&[b"Seac"], false);
    let empty = cff_index(&[], false);
    let top_idx_len = cff_index(&[&[0u8; 12]], false).len();
    let cs_off = 4 + name_idx.len() + top_idx_len + empty.len() + empty.len();
    let charset_off = cs_off + cs_idx.len();
    let mut top = Vec::new();
    emit_dict_i32(&mut top, cs_off as i32); top.push(17);
    emit_dict_i32(&mut top, charset_off as i32); top.push(15);
    let mut cff_b = vec![1, 0, 4, 4];
    for s in [name_idx.as_slice(), &cff_index(&[&top], false), &empty, &empty, &cs_idx, &charset] {
        cff_b.extend_from_slice(s);
    }
    let cff = Cff::parse(&cff_b).unwrap();
    let mut sink = Sink::default();
    cff.outline_glyph(GlyphId(3), &mut sink).unwrap();
    let expected = vec![
        Cmd::Move(10.0, 20.0), Cmd::Line(50.0, 20.0), Cmd::Close,
        Cmd::Move(100.0, 205.0), Cmd::Line(115.0, 205.0), Cmd::Close,
    ];
    assert_eq!(sink.cmds, expected);
    sink.cmds.clear();
    cff.outline_glyph(GlyphId(4), &mut sink).unwrap();
    assert_eq!(sink.cmds, expected);
    assert_eq!(cff.outline_glyph(GlyphId(5), &mut sink).unwrap_err(), FontError::InvalidCharString);
    assert_eq!(cff.outline_glyph(GlyphId(6), &mut sink).unwrap_err(), FontError::InvalidCharString);
}

#[test]
fn p2_1_to_3_cff_validation() {
    // P2 #1: non-1 first offset and non-monotonic intermediate offset rejected.
    let mut bad_first = vec![1, 0, 4, 1, 0, 1, 1, 2, 3, b'A'];
    assert!(Cff::parse(&bad_first).is_err());
    bad_first.clear();
    // Name INDEX with 2 items, offsets [1, 3, 2] (non-monotonic).
    let bad_mono = vec![1, 0, 4, 1, 0, 2, 1, 1, 3, 2, b'A', b'B'];
    assert!(Cff::parse(&bad_mono).is_err());

    // P2 #2: FDSelect format 4 rejected in CFF1; bad fmt 3 sentinel/first/fd rejected.
    let make_cid = |fds: &[u8]| {
        let cs = cff_index(&[&[14], &[14]], false);
        let fd = { let mut f = Vec::new(); emit_dict_i32(&mut f, 0); emit_dict_i32(&mut f, 0); f.push(18); f };
        let fda = cff_index(&[&fd], false);
        let name = cff_index(&[b"C"], false);
        let emp = cff_index(&[], false);
        let top_len = cff_index(&[&[0u8; 25]], false).len();
        let cs_off = 4 + name.len() + top_len + emp.len() + emp.len();
        let fda_off = cs_off + cs.len();
        let fds_off = fda_off + fda.len();
        let mut top = vec![139, 139, 139, 12, 30];
        emit_dict_i32(&mut top, cs_off as i32); top.push(17);
        emit_dict_i32(&mut top, fda_off as i32); top.extend_from_slice(&[12, 36]);
        emit_dict_i32(&mut top, fds_off as i32); top.extend_from_slice(&[12, 37]);
        let mut o = vec![1, 0, 4, 4];
        for s in [name.as_slice(), &cff_index(&[&top], false), &emp, &emp, &cs, &fda, fds] {
            o.extend_from_slice(s);
        }
        o
    };
    assert_eq!(Cff::parse(&make_cid(&[4, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2])).unwrap_err(), FontError::UnsupportedFormat);
    assert!(Cff::parse(&make_cid(&[3, 0, 0, 0, 2])).is_err()); // n_ranges == 0
    assert!(Cff::parse(&make_cid(&[3, 0, 1, 0, 1, 0, 0, 2])).is_err()); // first[0] != 0
    assert!(Cff::parse(&make_cid(&[3, 0, 1, 0, 0, 0, 0, 1])).is_err()); // sentinel != num_glyphs
    assert!(Cff::parse(&make_cid(&[3, 0, 1, 0, 0, 1, 0, 2])).is_err()); // fd >= fd_count
    assert!(Cff::parse(&make_cid(&[0, 0, 1])).is_err()); // fmt 0 fd >= fd_count

    // P2 #3: CFF2 VariationStore with length == 0xFFFF parses from remaining slice and blends.
    let ivs = build_ivs(&[0], &[]);
    let mut g0 = Vec::new();
    for v in [100, 40, 1] { cs_int(&mut g0, v); }
    g0.extend_from_slice(&[16, 22]);
    let gs = cff_index(&[], true);
    let cs = cff_index(&[&g0], true);
    let fd = { let mut f = Vec::new(); emit_dict_i32(&mut f, 0); emit_dict_i32(&mut f, 0); f.push(18); f };
    let fda = cff_index(&[&fd], true);
    let top_len = 19;
    let cs_off = 5 + top_len + gs.len();
    let fda_off = cs_off + cs.len();
    let vs_off = fda_off + fda.len();
    let mut top = Vec::new();
    emit_dict_i32(&mut top, cs_off as i32); top.push(17);
    emit_dict_i32(&mut top, fda_off as i32); top.extend_from_slice(&[12, 36]);
    emit_dict_i32(&mut top, vs_off as i32); top.push(24);
    let mut cff2_b = vec![2, 0, 5];
    pu16(&mut cff2_b, top_len as u16);
    for s in [top.as_slice(), &gs, &cs, &fda] { cff2_b.extend_from_slice(s); }
    pu16(&mut cff2_b, 0xFFFF);
    cff2_b.extend_from_slice(&ivs);
    let cff2 = Cff2::parse(&cff2_b).unwrap();
    let mut sink = Sink::default();
    cff2.outline_glyph(GlyphId(0), &[F2Dot14::ONE], &mut sink).unwrap();
    assert_eq!(sink.cmds[0], Cmd::Move(140.0, 0.0));
}

#[test]
fn p2_4_to_7_ot_edge_cases() {
    // GDEF 1.2: 1=Base, 2=Base, 3=Mark (mac=2, in MarkGlyphSet 0).
    let gcd = classdef1(1, &[1, 1, 3]);
    let mac = classdef1(3, &[2]);
    let mut mgs = Vec::new();
    pu16(&mut mgs, 1); pu16(&mut mgs, 1); pu32(&mut mgs, 8);
    mgs.extend_from_slice(&cov1(&[3]));
    let mut gdef = Vec::new();
    let mut off = 14u16;
    pu16(&mut gdef, 1); pu16(&mut gdef, 2);
    pu16(&mut gdef, off); off += gcd.len() as u16;
    pu16(&mut gdef, 0); pu16(&mut gdef, 0);
    pu16(&mut gdef, off); off += mac.len() as u16;
    pu16(&mut gdef, off);
    for s in [gcd.as_slice(), &mac, &mgs] { gdef.extend_from_slice(s); }

    // P2 #4: flag has USE_MARK_FILTERING_SET (set 0) | mac=1; mark 3 has mac=2 but IS in set 0 -> MUST NOT skip!
    let l_mfs = build_lookup(
        1,
        lookup_flag::USE_MARK_FILTERING_SET | (1 << 8),
        Some(0),
        &[&gsub_single2(&[3], &[4])],
    );
    // P2 #5: outer Context(flag=0) matches [3], calls inner Single(IGNORE_MARKS) -> MUST skip!
    let l_inner_skip = build_lookup(1, lookup_flag::IGNORE_MARKS, None, &[&gsub_single2(&[3], &[5])]);
    let c3 = cov1(&[3]);
    let mut s_ctx = Vec::new();
    for v in [3u16, 1, 1, 12, 0, 1] { pu16(&mut s_ctx, v); }
    s_ctx.extend_from_slice(&c3);
    let l_ctx_skip = build_lookup(5, 0, None, &[&s_ctx]);

    // P2 #6: outer Context(flag=0) matches [1], calls inner Multiple deleting 1 -> []; "aa" -> []!
    let l_del = build_lookup(2, 0, None, &[&gsub_multiple(1, &[])]);
    let c1 = cov1(&[1]);
    let mut s_ctx_del = Vec::new();
    for v in [3u16, 1, 1, 12, 0, 3] { pu16(&mut s_ctx_del, v); }
    s_ctx_del.extend_from_slice(&c1);
    let l_ctx_del = build_lookup(5, 0, None, &[&s_ctx_del]);

    let gsub = build_layout(
        &[
            (Tag::new(*b"tmfs"), &[0]),
            (Tag::new(*b"tskp"), &[2]),
            (Tag::new(*b"tdel"), &[4]),
        ],
        &[l_mfs, l_inner_skip, l_ctx_skip, l_del, l_ctx_del],
        None,
    );
    // GPOS counterpart for P2 #5: outer ContextPos(flag=0) matches [3], inner SinglePos(IGNORE_MARKS) must skip!
    let mut gp_s1 = Vec::new();
    for v in [1u16, 8, 0x0001] { pu16(&mut gp_s1, v); }
    pi16(&mut gp_s1, 99);
    gp_s1.extend_from_slice(&c3);
    let mut gp_ctx = Vec::new();
    for v in [3u16, 1, 1, 12, 0, 0] { pu16(&mut gp_ctx, v); }
    gp_ctx.extend_from_slice(&c3);
    let gpos = build_layout(
        &[(Tag::new(*b"tskp"), &[1])],
        &[
            build_lookup(1, lookup_flag::IGNORE_MARKS, None, &[&gp_s1]),
            build_lookup(7, 0, None, &[&gp_ctx]),
        ],
        None,
    );
    let mut tables = base_tables(6, &[('a', 1), ('b', 2), ('m', 3)], &[500; 6]);
    tables.push((tags::GDEF, gdef));
    tables.push((tags::GSUB, gsub));
    tables.push((tags::GPOS, gpos));
    let sfnt = build_sfnt(SFNT_TRUETYPE, tables);
    let font = FontRef::from_data(&sfnt).unwrap();
    let mut buf = ShapeBuffer::new();

    let p4 = ShapePlan::new(&font, tags::DFLT, None, Direction::Ltr, &[FeatureSetting::on(Tag::new(*b"tmfs"))], &[]).unwrap();
    p4.shape(&font, "m", &[], &mut buf).unwrap();
    assert_eq!(buf.glyphs()[0].gid, GlyphId(4));

    let p5 = ShapePlan::new(&font, tags::DFLT, None, Direction::Ltr, &[FeatureSetting::on(Tag::new(*b"tskp"))], &[]).unwrap();
    p5.shape(&font, "m", &[], &mut buf).unwrap();
    assert_eq!(buf.glyphs()[0].gid, GlyphId(3));
    assert!(approx(buf.glyphs()[0].x_offset, 0.0));

    let p6 = ShapePlan::new(&font, tags::DFLT, None, Direction::Ltr, &[FeatureSetting::on(Tag::new(*b"tdel"))], &[]).unwrap();
    p6.shape(&font, "aab", &[], &mut buf).unwrap();
    let gids: Vec<u16> = buf.glyphs().iter().map(|g| g.gid.0).collect();
    assert_eq!(gids, vec![2]);

    // P2 #7: unmapped and standalone variation selectors stripped without emitting `.notdef`.
    let p7 = ShapePlan::new(&font, tags::DFLT, None, Direction::Ltr, &[], &[]).unwrap();
    p7.shape(&font, "\u{FE0E}a\u{FE0F}\u{E0100}\u{180B}\u{180F}b", &[], &mut buf).unwrap();
    let gids: Vec<u16> = buf.glyphs().iter().map(|g| g.gid.0).collect();
    assert_eq!(gids, vec![1, 2]);
}

#[test]
fn p2_8_to_9_colr_edge_cases() {
    let ivs = build_ivs(&[8192], &[]); // +0.5 alpha
    // DeltaSetIndexMap format 0, 1 entry (0, 0). If 0xFFFF_FFFF weren't skipped, it would clamp to entry 0!
    let vim = vec![0u8, 0x00, 0, 1, 0];
    let mut c1 = Vec::new();
    pu16(&mut c1, 1); pu16(&mut c1, 0); pu32(&mut c1, 0); pu32(&mut c1, 0); pu16(&mut c1, 0);
    let bgl_off = 34u32;
    let ll_off = bgl_off + 10;
    let vim_off = ll_off + 8;
    let ivs_off = vim_off + vim.len() as u32;
    let p_off = ivs_off + ivs.len() as u32;
    for v in [bgl_off, ll_off, 0, vim_off, ivs_off] { pu32(&mut c1, v); }
    pu32(&mut c1, 1); pu16(&mut c1, 1); pu32(&mut c1, p_off - bgl_off);
    pu32(&mut c1, 1); pu32(&mut c1, p_off - ll_off);
    c1.extend_from_slice(&vim);
    c1.extend_from_slice(&ivs);
    // PaintVarSolid with NO_VARIATION_INDEX (0xFFFF_FFFF) and alpha = 0.5 (8192).
    c1.push(3); pu16(&mut c1, 0); pi16(&mut c1, 8192); pu32(&mut c1, 0xFFFF_FFFF);

    let colr = Colr::parse(&c1).unwrap();
    let root = colr.v1_paint_ref(GlyphId(1)).unwrap();
    let Paint::Solid { alpha, .. } = colr.v1_paint(root, &[F2Dot14::ONE]).unwrap() else {
        panic!("expected Solid");
    };
    assert!(approx(alpha, 0.5), "NO_VARIATION_INDEX must not clamp to map: {alpha}");
    assert!(colr.v1_layer(0).is_some());
    assert!(colr.v1_layer(u32::MAX).is_none());
}

#[test]
fn p2_10_aliased_gpos_and_legacy_kern_bombs_finish_instantly_with_exact_values() {
    fn pair_pos1(first: u16, second: u16, x_adv: i16) -> Vec<u8> {
        let cov = cov1(&[first]);
        let mut s = Vec::new();
        for v in [1u16, 12, 0x0004, 0, 1, (12 + cov.len()) as u16] {
            pu16(&mut s, v);
        }
        s.extend_from_slice(&cov);
        pu16(&mut s, 1);
        pu16(&mut s, second);
        pi16(&mut s, x_adv);
        s
    }

    // Aliased GPOS bomb: 512 lookup indices sharing offset 1026, whose single PairPos lookup
    // repeats `miss` 4,096 times before `hit` (-45) and a shadowed `hit2` (-99).
    let alias_lookups = 512u16;
    let alias_misses = 4096usize;
    let miss = pair_pos1(99, 99, -10);
    let hit = pair_pos1(1, 1, -45);
    let hit2 = pair_pos1(1, 1, -99);
    let sub_count = alias_misses + 2;
    let miss_rel = (6 + sub_count * 2) as u16;
    let hit_rel = miss_rel + miss.len() as u16;
    let hit2_rel = hit_rel + hit.len() as u16;

    let mut script_list = Vec::new();
    pu16(&mut script_list, 1);
    script_list.extend_from_slice(b"DFLT");
    for v in [8u16, 4, 0, 0, 0xFFFF, 1, 0] {
        pu16(&mut script_list, v);
    }

    let mut feature_list = Vec::new();
    pu16(&mut feature_list, 1);
    feature_list.extend_from_slice(b"kern");
    for v in [8u16, 0, alias_lookups] {
        pu16(&mut feature_list, v);
    }
    for i in 0..alias_lookups {
        pu16(&mut feature_list, i);
    }

    let mut lookup_list = Vec::new();
    let shared_lookup_off = 2 + alias_lookups * 2;
    pu16(&mut lookup_list, alias_lookups);
    for _ in 0..alias_lookups {
        pu16(&mut lookup_list, shared_lookup_off);
    }
    for v in [2u16, 0, sub_count as u16] {
        pu16(&mut lookup_list, v);
    }
    for _ in 0..alias_misses {
        pu16(&mut lookup_list, miss_rel);
    }
    pu16(&mut lookup_list, hit_rel);
    pu16(&mut lookup_list, hit2_rel);
    lookup_list.extend_from_slice(&miss);
    lookup_list.extend_from_slice(&hit);
    lookup_list.extend_from_slice(&hit2);

    let sl_off = 10u16;
    let fl_off = sl_off + script_list.len() as u16;
    let ll_off = fl_off + feature_list.len() as u16;
    let mut gpos = Vec::new();
    for v in [1u16, 0, sl_off, fl_off, ll_off] {
        pu16(&mut gpos, v);
    }
    gpos.extend_from_slice(&script_list);
    gpos.extend_from_slice(&feature_list);
    gpos.extend_from_slice(&lookup_list);

    let gk = GposKern::parse(&gpos).unwrap();
    assert!(gk.has_lookups());
    assert_eq!(gk.pair_value(GlyphId(1), GlyphId(1)), -45);
    assert_eq!(gk.pair_value(GlyphId(99), GlyphId(99)), -10);
    assert_eq!(gk.pair_value(GlyphId(2), GlyphId(2)), 0);

    // Aliased codepoints exercise row/column reuse and left-coverage skipping in both caches.
    let mut cmap_entries = Vec::new();
    for b in b'A'..=b'Z' {
        cmap_entries.push((b as char, 1u16));
    }
    for b in b'a'..=b'z' {
        cmap_entries.push((b as char, 2u16));
    }
    for cp in 0xC0u8..=0xFF {
        cmap_entries.push((cp as char, 1u16));
    }
    let mut tables = base_tables(3, &cmap_entries, &[0, 500, 400]);
    tables.push((tags::GPOS, gpos));
    let sfnt = build_sfnt(SFNT_TRUETYPE, tables);
    let font = FontRef::from_data(&sfnt).unwrap();
    let ascii = AsciiCache::from_font(&font).unwrap();
    assert!(ascii.has_kerning());
    assert_eq!(ascii.kern(b'A', b'A'), -45);
    assert_eq!(ascii.kern(b'A', b'Z'), -45);
    assert_eq!(ascii.kern(b'Z', b'A'), -45);
    assert_eq!(ascii.kern(b'a', b'A'), 0);
    assert_eq!(ascii.kern(b'A', b'a'), 0);
    let mut shaped = Vec::new();
    assert!(ascii.shape_ascii_fast(b"AZa", 1.0, &mut shaped));
    assert_eq!(shaped.len(), 3);
    assert!(approx(shaped[0].x_advance, 455.0));
    assert!(approx(shaped[1].x_advance, 500.0));
    assert!(approx(shaped[2].x_advance, 400.0));

    let latin = LatinKern::from_font(&font).unwrap();
    assert_eq!(latin.pair_count(), (26 + 64) * (26 + 64));
    assert_eq!(latin.kern(b'A', 0xC0), -45);
    assert_eq!(latin.kern(0xFF, b'Z'), -45);
    assert_eq!(latin.kern(b'a', 0xFF), 0);

    // Distinct `kern` lookups at distinct offsets still sum additively via `saturating_add`.
    let l0 = build_lookup(2, 0, None, &[&pair_pos1(1, 2, -45), &pair_pos1(3, 4, -20_000)]);
    let l1_ext = build_ext(2, &pair_pos1(1, 2, -15));
    let l1 = build_lookup(9, 0, None, &[&l1_ext]);
    let l2 = build_lookup(2, 0, None, &[&pair_pos1(3, 4, -20_000)]);
    let gpos_add = build_layout(&[(tags::KERN, &[0, 1, 2])], &[l0, l1, l2], None);
    let gk_add = GposKern::parse(&gpos_add).unwrap();
    assert_eq!(gk_add.pair_value(GlyphId(1), GlyphId(2)), -60);
    assert_eq!(gk_add.pair_value(GlyphId(3), GlyphId(4)), i16::MIN);

    // Non-PairPos `kern` lookup resolves empty so callers skip or fall back cleanly.
    let gpos_empty =
        build_layout(&[(tags::KERN, &[0])], &[build_lookup(1, 0, None, &[&[0; 8]])], None);
    assert!(!GposKern::parse(&gpos_empty).unwrap().has_lookups());

    // Legacy `kern` v0 bomb: subtable 0 matches (-30), subtables 1..64 are empty format-0, and
    // subtable 64 (-99) sits past the 64-subtable scan cap.
    let mut kern_v0 = Vec::new();
    pu16(&mut kern_v0, 0);
    pu16(&mut kern_v0, 65);
    for v in [0u16, 20, 0x0001, 1, 6, 0, 0, 1, 2] {
        pu16(&mut kern_v0, v);
    }
    pi16(&mut kern_v0, -30);
    for _ in 1..64 {
        for v in [0u16, 14, 0x0001, 0, 0, 0, 0] {
            pu16(&mut kern_v0, v);
        }
    }
    for v in [0u16, 20, 0x0001, 1, 6, 0, 0, 1, 2] {
        pu16(&mut kern_v0, v);
    }
    pi16(&mut kern_v0, -99);
    let kv0 = Kern::parse(&kern_v0).unwrap();
    assert_eq!(kv0.pair_value(GlyphId(1), GlyphId(2)), -30);

    // Apple AAT `kern` v1 bomb with `n_tables = u32::MAX` terminates within the 64-subtable cap.
    let mut kern_aat = Vec::new();
    pu32(&mut kern_aat, 0x0001_0000);
    pu32(&mut kern_aat, u32::MAX);
    pu32(&mut kern_aat, 22);
    for v in [0u16, 0, 1, 6, 0, 0, 1, 2] {
        pu16(&mut kern_aat, v);
    }
    pi16(&mut kern_aat, -25);
    for _ in 1..64 {
        pu32(&mut kern_aat, 16);
        for _ in 0..6 {
            pu16(&mut kern_aat, 0);
        }
    }
    pu32(&mut kern_aat, 22);
    for v in [0u16, 0, 1, 6, 0, 0, 1, 2] {
        pu16(&mut kern_aat, v);
    }
    pi16(&mut kern_aat, -99);
    let kaat = Kern::parse(&kern_aat).unwrap();
    assert_eq!(kaat.pair_value(GlyphId(1), GlyphId(2)), -25);
}

#[test]
fn gpos_mark_to_base_and_lig_20k_mark_run_is_linear_and_exact() {
    // 1=a(Base, adv 600), 2=f(Ligature, adv 800), 3=m(Mark, adv 2), 4=c(Component, adv 100).
    let cd = classdef1(1, &[1, 2, 3, 4]);
    let mut gdef = Vec::new();
    for v in [1u16, 0, 12, 0, 0, 0] {
        pu16(&mut gdef, v);
    }
    gdef.extend_from_slice(&cd);

    // MarkToBase: mark 3 (20, 10) -> base 1 (150, 220).
    let (cm, cb) = (cov1(&[3]), cov1(&[1]));
    let mut ma = Vec::new();
    for v in [1u16, 0, 6] {
        pu16(&mut ma, v);
    }
    ma.extend_from_slice(&anchor1(20, 10));
    let mut ba = Vec::new();
    for v in [1u16, 4] {
        pu16(&mut ba, v);
    }
    ba.extend_from_slice(&anchor1(150, 220));
    let mut s4 = Vec::new();
    for v in [1u16, 12, 18, 1, 24, 36] {
        pu16(&mut s4, v);
    }
    for s in [cm.as_slice(), &cb, &ma, &ba] {
        s4.extend_from_slice(s);
    }

    // MarkToLig: mark 3 (0, 0) -> lig 2 comp1 (300, 180) for untagged marks.
    let s5 = mark_to_lig_sub(&[3], 2, &[(100, 120), (300, 180)]);
    let gpos = build_layout(
        &[(tags::MARK, &[0, 1])],
        &[build_lookup(4, 0, None, &[&s4]), build_lookup(5, 0, None, &[&s5])],
        None,
    );
    let mut tables = base_tables(
        5,
        &[('a', 1), ('f', 2), ('m', 3), ('c', 4)],
        &[0, 600, 800, 2, 100],
    );
    tables.push((tags::GDEF, gdef));
    tables.push((tags::GPOS, gpos));
    let sfnt = build_sfnt(SFNT_TRUETYPE, tables);
    let font = FontRef::from_data(&sfnt).unwrap();
    let mut buf = ShapeBuffer::new();

    let n = 20_000usize;
    let marks = "m".repeat(n);
    let ltr_text = format!("ma{marks}f{marks}cm");
    let p_ltr = ShapePlan::new(&font, tags::DFLT, None, Direction::Ltr, &[], &[]).unwrap();
    p_ltr.shape(&font, &ltr_text, &[], &mut buf).unwrap();
    let g = buf.glyphs();
    assert_eq!(g.len(), 2 * n + 5);
    assert!(approx(g[0].x_offset, 0.0) && approx(g[0].y_offset, 0.0));
    assert!(approx(g[1].x_offset, 0.0) && approx(g[1].y_offset, 0.0));
    for k in 1..=n {
        let bx = 130.0 - (600.0 + 2.0 * (k - 1) as f32);
        assert!(approx(g[1 + k].x_offset, bx) && approx(g[1 + k].y_offset, 210.0));
        let lx = 300.0 - (800.0 + 2.0 * (k - 1) as f32);
        assert!(approx(g[2 + n + k].x_offset, lx) && approx(g[2 + n + k].y_offset, 180.0));
    }
    assert!(approx(g[2 + n].x_offset, 0.0) && approx(g[3 + 2 * n].x_offset, 0.0));
    assert!(approx(g[4 + 2 * n].x_offset, 0.0) && approx(g[4 + 2 * n].y_offset, 0.0));

    // Reuse `buf` in RTL to exercise `parent > cur` prefix-sum accumulation on the same 20k run.
    let rtl_text = format!("a{marks}");
    let p_rtl = ShapePlan::new(&font, tags::DFLT, None, Direction::Rtl, &[], &[]).unwrap();
    p_rtl.shape(&font, &rtl_text, &[], &mut buf).unwrap();
    let g = buf.glyphs();
    assert_eq!(g.len(), n + 1);
    for v in 0..n {
        let want_x = 130.0 + 2.0 * (n - v) as f32;
        assert!(approx(g[v].x_offset, want_x) && approx(g[v].y_offset, 210.0));
    }
    assert!(approx(g[n].x_offset, 0.0) && approx(g[n].y_offset, 0.0));
}

#[test]
fn gpos_deep_cursive_chain_past_64_glyphs_propagates_full_offsets_and_reverses_cleanly() {
    let c1 = cov1(&[1]);
    let mut s3_same = Vec::new();
    for v in [1u16, 10, 1, 16, 22] {
        pu16(&mut s3_same, v);
    }
    s3_same.extend_from_slice(&c1);
    s3_same.extend_from_slice(&anchor1(0, 0));
    s3_same.extend_from_slice(&anchor1(500, 10));

    let c12 = cov1(&[1, 2]);
    let mut s3_rev = Vec::new();
    for v in [1u16, 14, 2, 0, 22, 28, 0] {
        pu16(&mut s3_rev, v);
    }
    s3_rev.extend_from_slice(&c12);
    s3_rev.extend_from_slice(&anchor1(500, 10));
    s3_rev.extend_from_slice(&anchor1(0, 3));

    let gpos = build_layout(
        &[
            (Tag::new(*b"cfwd"), &[0]),
            (Tag::new(*b"crev"), &[0, 1]),
            (Tag::new(*b"crtl"), &[2]),
        ],
        &[
            build_lookup(3, 0, None, &[&s3_same]),
            build_lookup(3, lookup_flag::RIGHT_TO_LEFT, None, &[&s3_rev]),
            build_lookup(3, lookup_flag::RIGHT_TO_LEFT, None, &[&s3_same]),
        ],
        None,
    );
    let mut tables = base_tables(3, &[('a', 1), ('b', 2)], &[0, 500, 500]);
    tables.push((tags::GPOS, gpos));
    let sfnt = build_sfnt(SFNT_TRUETYPE, tables);
    let font = FontRef::from_data(&sfnt).unwrap();
    let mut buf = ShapeBuffer::new();
    let n = 80usize;
    let run = "a".repeat(n);

    let p_fwd = ShapePlan::new(
        &font,
        tags::DFLT,
        None,
        Direction::Ltr,
        &[FeatureSetting::on(Tag::new(*b"cfwd"))],
        &[],
    )
    .unwrap();
    p_fwd.shape(&font, &run, &[], &mut buf).unwrap();
    for (k, g) in buf.glyphs().iter().enumerate() {
        assert!(approx(g.y_offset, 10.0 * k as f32));
    }

    // Lookup 0 chains 79 -> ... -> 0; lookup 1 attaches 79 -> 80 with RIGHT_TO_LEFT, reversing
    // all 79 edges and then resolving all 80 edges in a single iterative pass.
    let p_rev = ShapePlan::new(
        &font,
        tags::DFLT,
        None,
        Direction::Ltr,
        &[FeatureSetting::on(Tag::new(*b"crev"))],
        &[],
    )
    .unwrap();
    let rev_text = format!("{run}b");
    p_rev.shape(&font, &rev_text, &[], &mut buf).unwrap();
    let g = buf.glyphs();
    assert_eq!(g.len(), n + 1);
    for k in 0..n {
        assert!(approx(g[k].y_offset, -7.0 - 10.0 * (n - 1 - k) as f32));
    }
    assert!(approx(g[n].y_offset, 0.0));

    let p_rtl = ShapePlan::new(
        &font,
        tags::DFLT,
        None,
        Direction::Rtl,
        &[FeatureSetting::on(Tag::new(*b"crtl"))],
        &[],
    )
    .unwrap();
    p_rtl.shape(&font, &run, &[], &mut buf).unwrap();
    for (k, g) in buf.glyphs().iter().enumerate() {
        assert!(approx(g.y_offset, -10.0 * k as f32));
    }
}

#[test]
fn gpos_aliased_nonmatching_subtables_bounded_in_shape_plan() {
    fn single_pos1(gid: u16, x_adv: i16) -> Vec<u8> {
        let cov = cov1(&[gid]);
        let mut s = Vec::new();
        for v in [1u16, 8, 0x0004] {
            pu16(&mut s, v);
        }
        pi16(&mut s, x_adv);
        s.extend_from_slice(&cov);
        s
    }

    let alias_misses = 30_000usize;
    let miss = single_pos1(99, 10);
    let hit = single_pos1(1, 10);
    let sub_count = alias_misses + 1;
    let miss_rel = (6 + sub_count * 2) as u16;
    let hit_rel = miss_rel + miss.len() as u16;
    let mut l0 = Vec::new();
    for v in [1u16, 0, sub_count as u16] {
        pu16(&mut l0, v);
    }
    for _ in 0..alias_misses {
        pu16(&mut l0, miss_rel);
    }
    pu16(&mut l0, hit_rel);
    l0.extend_from_slice(&miss);
    l0.extend_from_slice(&hit);

    let l1 = build_lookup(1, 0, None, &[&single_pos1(1, 100)]);
    let gpos = build_layout(&[(Tag::new(*b"bomb"), &[0, 1])], &[l0, l1], None);
    let mut tables = base_tables(2, &[('a', 1)], &[0, 500]);
    tables.push((tags::GPOS, gpos));
    let sfnt = build_sfnt(SFNT_TRUETYPE, tables);
    let font = FontRef::from_data(&sfnt).unwrap();
    let plan = ShapePlan::new(
        &font,
        tags::DFLT,
        None,
        Direction::Ltr,
        &[FeatureSetting::on(Tag::new(*b"bomb"))],
        &[],
    )
    .unwrap();
    let mut buf = ShapeBuffer::new();

    plan.shape(&font, "a", &[], &mut buf).unwrap();
    assert!(approx(buf.glyphs()[0].x_advance, 610.0));

    let text = "a".repeat(10);
    plan.shape(&font, &text, &[], &mut buf).unwrap();
    let expected_hits = (text.len() * 1024 + MAX_LOOKUP_OPS) / sub_count;
    assert_eq!(expected_hits, 2);
    for (i, g) in buf.glyphs().iter().enumerate() {
        let want = if i < expected_hits { 510.0 } else { 500.0 };
        assert!(approx(g.x_advance, want));
    }
}

#[test]
fn gpos_alternating_contextual_cursive_reversals_exhaust_budget_without_severing() {
    let (n, pairs) = (200usize, 1_000usize);
    let words = |vs: &[u16]| {
        let mut o = Vec::new();
        for &v in vs { pu16(&mut o, v); }
        o
    };
    let cursive = |gids: &[u16], recs: [u16; 4]| {
        let mut s = words(&[1, 14, 2, recs[0], recs[1], recs[2], recs[3]]);
        for b in [cov1(gids), anchor1(0, 0), anchor1(500, 10)] { s.extend_from_slice(&b); }
        s
    };
    let mut gdef = words(&[1, 0, 12, 0, 0, 0]);
    gdef.extend_from_slice(&classdef1(1, &[1, 1, 1, 3]));
    let s_chain = cursive(&[1, 4], [22, 28, 22, 28]);
    let s_right = cursive(&[1, 3], [0, 28, 22, 0]);
    let s_left = cursive(&[2, 4], [0, 28, 22, 0]);

    let rec_count = (pairs * 2) as u16;
    let cb = 12 + rec_count * 4;
    let mut s_ctx = words(&[3, 3, rec_count, cb, cb + 6, cb + 12]);
    for _ in 0..pairs {
        for v in [1, 1, 0, 2] { pu16(&mut s_ctx, v); }
    }
    for gid in [2, 1, 3] { s_ctx.extend_from_slice(&cov1(&[gid])); }

    let mut s_sent = words(&[1, 8, 0x0004]);
    pi16(&mut s_sent, 100);
    s_sent.extend_from_slice(&cov1(&[3]));

    let lookups = [
        build_lookup(3, 0, None, &[&s_chain]),
        build_lookup(3, lookup_flag::RIGHT_TO_LEFT, None, &[&s_right]),
        build_lookup(3, 0, None, &[&s_left]),
        build_lookup(7, lookup_flag::IGNORE_MARKS, None, &[&s_ctx]),
        build_lookup(1, 0, None, &[&s_sent]),
    ];
    let gpos = build_layout(&[(Tag::new(*b"crev"), &[0, 3, 4])], &lookups, None);
    let mut tables = base_tables(5, &[('a', 1), ('b', 2), ('c', 3), ('m', 4)], &[500; 5]);
    tables.extend([(tags::GDEF, gdef), (tags::GPOS, gpos)]);
    let sfnt = build_sfnt(SFNT_TRUETYPE, tables);
    let font = FontRef::from_data(&sfnt).unwrap();
    let feat = [FeatureSetting::on(Tag::new(*b"crev"))];
    let plan = ShapePlan::new(&font, tags::DFLT, None, Direction::Ltr, &feat, &[]).unwrap();
    let mut buf = ShapeBuffer::new();
    plan.shape(&font, &format!("b{}ac", "m".repeat(n)), &[], &mut buf).unwrap();
    let g = buf.glyphs();
    // 1,345 reversals complete before record 1,345 exhausts the budget at step 168/201,
    // leaving the sentinel skipped and all `n + 3` glyphs intact and rooted at `c`.
    assert_eq!(g.len(), n + 3);
    assert!(approx(g[n + 2].x_advance, 500.0));
    for (k, glyph) in g.iter().enumerate() {
        assert!(approx(glyph.y_offset, -10.0 * (n + 2 - k) as f32));
    }
}