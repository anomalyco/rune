mod common;

use common::{
    anchor1, approx, base_tables, build_ext, build_ivs, build_layout, build_lookup, build_sfnt,
    classdef1, cov1, cov2, gsub_multiple, gsub_single2, load_deflated, load_repo, pi16, pu16, pu32,
};
use rune_font::{
    AsciiCache, Direction, F2Dot14, FeatureSetting, FontError, FontRef, GlyphClass, GlyphId,
    SFNT_TRUETYPE, ShapeBuffer, ShapePlan, ShapedGlyph, Tag, lookup_flag, tags,
};

#[test]
fn real_inter_shaping_kern_tnum_mark_and_reuse() {
    let data = load_deflated("rune-text-fonts/assets/Inter-Regular.ttf.deflate");
    let font = FontRef::from_data(&data).expect("parse Inter");
    assert!(font.gdef().unwrap().is_some());
    assert!(font.gsub().unwrap().is_some());
    assert!(font.gpos().unwrap().is_some());

    let gdef = font.gdef().unwrap().unwrap();
    let cmap = font.cmap().unwrap();
    assert_eq!(gdef.glyph_class(cmap.map('e').unwrap()), GlyphClass::Base);
    assert_eq!(gdef.glyph_class(cmap.map('\u{0301}').unwrap()), GlyphClass::Mark);

    let mut buf = ShapeBuffer::new();
    let no_sub = [FeatureSetting::off(tags::CALT), FeatureSetting::off(tags::LIGA)];
    let plan = ShapePlan::new(&font, tags::LATN, None, Direction::Ltr, &no_sub, &[]).unwrap();
    let ascii = AsciiCache::from_font(&font).unwrap();
    let sample = "AVATAR To Wa Yo";
    plan.shape(&font, sample, &[], &mut buf).unwrap();
    let mut fast: Vec<ShapedGlyph> = Vec::new();
    assert!(ascii.shape_ascii_fast(sample.as_bytes(), 1.0, &mut fast));
    assert_eq!(buf.len(), fast.len());
    for (a, b) in buf.glyphs().iter().zip(fast.iter()) {
        assert_eq!(a.gid, b.gid);
        assert_eq!(a.cluster, b.cluster);
        assert!(approx(a.x_advance, b.x_advance), "{a:?} vs {b:?}");
    }

    let p_tnum = ShapePlan::new(&font, tags::LATN, None, Direction::Ltr, &[FeatureSetting::on(tags::TNUM)], &[]).unwrap();
    let p_pnum = ShapePlan::new(&font, tags::LATN, None, Direction::Ltr, &[FeatureSetting::on(tags::PNUM)], &[]).unwrap();
    p_tnum.shape(&font, "18", &[], &mut buf).unwrap();
    assert!(approx(buf.glyphs()[0].x_advance, buf.glyphs()[1].x_advance));
    p_pnum.shape(&font, "18", &[], &mut buf).unwrap();
    assert!(buf.glyphs()[0].x_advance < buf.glyphs()[1].x_advance);

    let p_calt = ShapePlan::new(&font, tags::LATN, None, Direction::Ltr, &[], &[]).unwrap();
    p_calt.shape(&font, "->", &[], &mut buf).unwrap();
    let with_calt: Vec<GlyphId> = buf.glyphs().iter().map(|g| g.gid).collect();
    plan.shape(&font, "->", &[], &mut buf).unwrap();
    let without_calt: Vec<GlyphId> = buf.glyphs().iter().map(|g| g.gid).collect();
    assert_ne!(with_calt, without_calt, "Inter calt should alter '->'");

    // Canonical normalization composes "e\u{0301}" in Inter even with ccmp disabled (matching
    // HarfRust ComposedDiacritics); an uncomposed pair ("q\u{0301}") stays 2 glyphs for GPOS mark.
    p_calt.shape(&font, "e\u{0301}", &[], &mut buf).unwrap();
    assert_eq!(buf.len(), 1);
    let p_mark = ShapePlan::new(&font, tags::LATN, None, Direction::Ltr, &[FeatureSetting::off(tags::CCMP)], &[]).unwrap();
    p_mark.shape(&font, "e\u{0301}", &[], &mut buf).unwrap();
    assert_eq!(buf.len(), 1);
    p_mark.shape(&font, "q\u{0301}", &[], &mut buf).unwrap();
    assert_eq!(buf.len(), 2);
    assert!(buf.glyphs()[1].x_offset != 0.0 || buf.glyphs()[1].y_offset != 0.0);

    p_calt.shape(&font, "A much longer line to warm up capacity!", &[], &mut buf).unwrap();
    let cap = buf.capacity();
    p_calt.shape(&font, "hi", &[], &mut buf).unwrap();
    assert_eq!(buf.len(), 2);
    assert_eq!(buf.capacity(), cap);
    p_calt.shape(&font, "", &[], &mut buf).unwrap();
    assert!(buf.is_empty());
}

#[test]
fn real_geist_ibm_plex_and_inter_variable() {
    let mut buf = ShapeBuffer::new();
    let geist_data = load_repo("www/public/fonts/geist.ttf");
    let geist = FontRef::from_data(&geist_data).unwrap();
    let p_on = ShapePlan::new(&geist, tags::LATN, None, Direction::Ltr, &[], &[]).unwrap();
    let p_off = ShapePlan::new(&geist, tags::LATN, None, Direction::Ltr, &[FeatureSetting::off(tags::LIGA)], &[]).unwrap();
    p_on.shape(&geist, "fi", &[], &mut buf).unwrap();
    assert_eq!(buf.len(), 1);
    assert_eq!(buf.glyphs()[0].cluster, 0);
    p_off.shape(&geist, "fi", &[], &mut buf).unwrap();
    assert_eq!(buf.len(), 2);
    p_on.shape(&geist, "fl", &[], &mut buf).unwrap();
    assert_eq!(buf.len(), 1);

    let plex_data = load_repo("crates/rune-text-fonts/assets/IBMPlexMono-Regular.ttf");
    let plex = FontRef::from_data(&plex_data).unwrap();
    let p_def = ShapePlan::new(&plex, tags::LATN, None, Direction::Ltr, &[], &[]).unwrap();
    let p_zero = ShapePlan::new(&plex, tags::LATN, None, Direction::Ltr, &[FeatureSetting::on(tags::ZERO)], &[]).unwrap();
    p_def.shape(&plex, "0", &[], &mut buf).unwrap();
    let g_def = buf.glyphs()[0].gid;
    p_zero.shape(&plex, "0", &[], &mut buf).unwrap();
    assert_ne!(g_def, buf.glyphs()[0].gid);
    p_def.shape(&plex, "e\u{0301}", &[], &mut buf).unwrap();
    assert_eq!(buf.len(), 1);

    let iv_data = load_repo("themes/opencode/assets/fonts/InterVariable.ttf");
    let iv = FontRef::from_data(&iv_data).unwrap();
    let mut heavy = Vec::new();
    iv.normalize_coords(&[(tags::WGHT, 900.0)], &mut heavy).unwrap();
    let p_iv = ShapePlan::new(&iv, tags::LATN, None, Direction::Ltr, &[], &[]).unwrap();
    p_iv.shape(&iv, "Hello", &[], &mut buf).unwrap();
    let w_def: f32 = buf.glyphs().iter().map(|g| g.x_advance).sum();
    p_iv.shape(&iv, "Hello", &heavy, &mut buf).unwrap();
    let w_heavy: f32 = buf.glyphs().iter().map(|g| g.x_advance).sum();
    assert!(w_heavy > w_def);
}

#[test]
fn synthetic_gsub_all_types_and_feature_variations() {
    let mut l0_s = Vec::new();
    pu16(&mut l0_s, 1); pu16(&mut l0_s, 6); pi16(&mut l0_s, 1);
    l0_s.extend_from_slice(&cov1(&[1]));
    let l0 = build_lookup(1, 0, None, &[&l0_s]);
    let l1 = build_lookup(2, 0, None, &[&gsub_multiple(3, &[4, 5])]);

    let c6 = cov1(&[6]);
    let mut l2_s = Vec::new();
    for v in [1u16, 8, 1, (8 + c6.len()) as u16] { pu16(&mut l2_s, v); }
    l2_s.extend_from_slice(&c6);
    for v in [2u16, 7, 8] { pu16(&mut l2_s, v); }
    let l2 = build_lookup(3, 0, None, &[&l2_s]);

    let c9 = cov1(&[9]);
    let mut l3_s = Vec::new();
    for v in [1u16, 8, 1, (8 + c9.len()) as u16] { pu16(&mut l3_s, v); }
    l3_s.extend_from_slice(&c9);
    for v in [1u16, 4, 11, 2, 10] { pu16(&mut l3_s, v); }
    let l3 = build_lookup(4, lookup_flag::IGNORE_MARKS, None, &[&l3_s]);

    let l4 = build_lookup(7, 0, None, &[&build_ext(1, &gsub_single2(&[12], &[13]))]);

    let (c12, c14, c1) = (cov1(&[12]), cov1(&[14]), cov1(&[1]));
    let mut l5_s = Vec::new();
    for v in [3u16, 2, 1, 14, (14 + c12.len()) as u16, 0, 4] { pu16(&mut l5_s, v); }
    l5_s.extend_from_slice(&c12);
    l5_s.extend_from_slice(&c14);
    let l5 = build_lookup(5, 0, None, &[&l5_s]);

    let mut l6_s = Vec::new();
    let p = 20usize;
    for v in [3u16, 1, p as u16, 1, (p + c14.len()) as u16, 1, (p + c14.len() + c1.len()) as u16, 1, 0, 0] {
        pu16(&mut l6_s, v);
    }
    l6_s.extend_from_slice(&c14);
    l6_s.extend_from_slice(&c1);
    l6_s.extend_from_slice(&c14);
    let l6 = build_lookup(6, 0, None, &[&l6_s]);

    let c15 = cov2(&[(15, 15, 0)]);
    let mut l7_s = Vec::new();
    for v in [1u16, 14, 0, 1, 14, 1, 16] { pu16(&mut l7_s, v); }
    l7_s.extend_from_slice(&c15);
    let l7 = build_lookup(8, 0, None, &[&l7_s]);

    let mut fv = Vec::new();
    pu16(&mut fv, 1); pu16(&mut fv, 0); pu32(&mut fv, 1); pu32(&mut fv, 16); pu32(&mut fv, 30);
    pu16(&mut fv, 1); pu32(&mut fv, 6);
    pu16(&mut fv, 1); pu16(&mut fv, 0); pi16(&mut fv, 8192); pi16(&mut fv, 16384);
    pu16(&mut fv, 1); pu16(&mut fv, 0); pu16(&mut fv, 1); pu16(&mut fv, 0); pu32(&mut fv, 12);
    for v in [0u16, 1, 0] { pu16(&mut fv, v); }

    let gsub = build_layout(
        &[
            (Tag::new(*b"ss01"), &[]),
            (Tag::new(*b"salt"), &[2]),
            (tags::CCMP, &[1, 7]),
            (tags::LIGA, &[3]),
            (tags::CALT, &[5, 6]),
        ],
        &[l0, l1, l2, l3, l4, l5, l6, l7],
        Some(&fv),
    );
    let gdef_cd = classdef1(9, &[1, 1, 2, 1, 1, 1, 1, 1, 3]);
    let mut gdef = Vec::new();
    for v in [1u16, 0, 12, 0, 0, 0] { pu16(&mut gdef, v); }
    gdef.extend_from_slice(&gdef_cd);

    let cmap = [
        ('a', 1), ('c', 3), ('f', 6), ('i', 9), ('j', 10), ('l', 12), ('n', 14), ('o', 15),
        ('m', 17), ('(', 18), (')', 19),
    ];
    let mut tables = base_tables(20, &cmap, &[500; 20]);
    tables.push((tags::GDEF, gdef));
    tables.push((tags::GSUB, gsub));
    let sfnt = build_sfnt(SFNT_TRUETYPE, tables);
    let font = FontRef::from_data(&sfnt).unwrap();
    let mut buf = ShapeBuffer::new();

    let feats = [FeatureSetting::on(Tag::new(*b"ss01")), FeatureSetting::new(Tag::new(*b"salt"), 2)];
    let plan = ShapePlan::new(&font, tags::DFLT, None, Direction::Ltr, &feats, &[]).unwrap();
    plan.shape(&font, "cfimjlnnan ooo", &[], &mut buf).unwrap();
    let gids: Vec<u16> = buf.glyphs().iter().map(|g| g.gid.0).collect();
    assert_eq!(gids, vec![4, 5, 8, 11, 17, 13, 14, 14, 2, 14, 0, 15, 16, 15]);
    assert_eq!((buf.glyphs()[0].cluster, buf.glyphs()[1].cluster), (0, 0));

    plan.shape(&font, "a", &[], &mut buf).unwrap();
    assert_eq!(buf.glyphs()[0].gid, GlyphId(1));
    let plan_hi = ShapePlan::new(&font, tags::DFLT, None, Direction::Ltr, &feats, &[F2Dot14::ONE]).unwrap();
    plan_hi.shape(&font, "a", &[F2Dot14::ONE], &mut buf).unwrap();
    assert_eq!(buf.glyphs()[0].gid, GlyphId(2));

    let plan_rtl = ShapePlan::new(&font, tags::DFLT, None, Direction::Rtl, &[], &[]).unwrap();
    plan_rtl.shape(&font, "(c)", &[], &mut buf).unwrap();
    let rtl_gids: Vec<u16> = buf.glyphs().iter().map(|g| g.gid.0).collect();
    assert_eq!(rtl_gids, vec![18, 5, 4, 19]);
}

#[test]
fn gsub_expansion_bomb_rejected() {
    let l0 = build_lookup(2, 0, None, &[&gsub_multiple(1, &[2; 16])]);
    let l1 = build_lookup(2, 0, None, &[&gsub_multiple(2, &[3; 16])]);
    let l2 = build_lookup(2, 0, None, &[&gsub_multiple(3, &[4; 16])]);
    let l3 = build_lookup(2, 0, None, &[&gsub_multiple(4, &[5; 16])]);
    let gsub = build_layout(&[(tags::CCMP, &[0, 1, 2, 3])], &[l0, l1, l2, l3], None);
    let mut tables = base_tables(6, &[('a', 1)], &[500; 6]);
    tables.push((tags::GSUB, gsub));
    let sfnt = build_sfnt(SFNT_TRUETYPE, tables);
    let font = FontRef::from_data(&sfnt).unwrap();
    let plan = ShapePlan::new(&font, tags::DFLT, None, Direction::Ltr, &[], &[]).unwrap();
    let mut buf = ShapeBuffer::new();
    assert_eq!(plan.shape(&font, "a", &[], &mut buf).unwrap_err(), FontError::ExpansionLimitExceeded);
}

fn mark_array_single(x: i16, y: i16) -> Vec<u8> {
    let mut ma = Vec::new();
    for v in [1u16, 0, 6] { pu16(&mut ma, v); }
    ma.extend_from_slice(&anchor1(x, y));
    ma
}

#[test]
fn synthetic_gpos_all_types_and_variation_index() {
    let gdef_cd = classdef1(1, &[1, 1, 2, 3, 3]);
    let ivs = build_ivs(&[50], &[]);
    let mut gdef = Vec::new();
    for v in [1u16, 3, 18, 0, 0, 0, 0] { pu16(&mut gdef, v); }
    pu32(&mut gdef, (18 + gdef_cd.len()) as u32);
    gdef.extend_from_slice(&gdef_cd);
    gdef.extend_from_slice(&ivs);

    // L0: Type 9 Extension -> Type 1 fmt 1 on gid 1 (xAdv +10 + VariationIndex (0,0) = +50).
    let c1 = cov1(&[1]);
    let mut s1 = Vec::new();
    for v in [1u16, 10, 0x0044] { pu16(&mut s1, v); }
    pi16(&mut s1, 10);
    pu16(&mut s1, (10 + c1.len()) as u16);
    s1.extend_from_slice(&c1);
    for v in [0u16, 0, 0x8000] { pu16(&mut s1, v); }
    let l0 = build_lookup(9, 0, None, &[&build_ext(1, &s1)]);

    // L1: Type 4 MarkToBase: mark 4 (20,10) -> base 1 (100,200).
    let (cm, cb) = (cov1(&[4]), cov1(&[1]));
    let ma = mark_array_single(20, 10);
    let mut ba = Vec::new();
    pu16(&mut ba, 1); pu16(&mut ba, 4); ba.extend_from_slice(&anchor1(100, 200));
    let mut s4 = Vec::new();
    let mut off = 12u16;
    pu16(&mut s4, 1);
    pu16(&mut s4, off); off += cm.len() as u16;
    pu16(&mut s4, off); off += cb.len() as u16;
    pu16(&mut s4, 1);
    pu16(&mut s4, off); off += ma.len() as u16;
    pu16(&mut s4, off);
    for s in [cm.as_slice(), &cb, &ma, &ba] { s4.extend_from_slice(s); }
    let l1 = build_lookup(4, 0, None, &[&s4]);

    // L2: Type 6 MarkToMark: mark 5 (0,0) -> mark 4 (0,50).
    let cm1 = cov1(&[5]);
    let m1a = mark_array_single(0, 0);
    let mut m2a = Vec::new();
    pu16(&mut m2a, 1); pu16(&mut m2a, 4); m2a.extend_from_slice(&anchor1(0, 50));
    let mut s6 = Vec::new();
    off = 12;
    pu16(&mut s6, 1);
    pu16(&mut s6, off); off += cm1.len() as u16;
    pu16(&mut s6, off); off += cm.len() as u16;
    pu16(&mut s6, 1);
    pu16(&mut s6, off); off += m1a.len() as u16;
    pu16(&mut s6, off);
    for s in [cm1.as_slice(), &cm, &m1a, &m2a] { s6.extend_from_slice(s); }
    let l2 = build_lookup(6, 0, None, &[&s6]);

    // L3: Type 5 MarkToLigature: mark 4 (20,10) -> lig 3 comp0=(50,100), comp1=(250,100).
    let clig = cov1(&[3]);
    let mut la = Vec::new();
    for v in [1u16, 4, 2, 6, 12] { pu16(&mut la, v); }
    la.extend_from_slice(&anchor1(50, 100));
    la.extend_from_slice(&anchor1(250, 100));
    let mut s5 = Vec::new();
    off = 12;
    pu16(&mut s5, 1);
    pu16(&mut s5, off); off += cm.len() as u16;
    pu16(&mut s5, off); off += clig.len() as u16;
    pu16(&mut s5, 1);
    pu16(&mut s5, off); off += ma.len() as u16;
    pu16(&mut s5, off);
    for s in [cm.as_slice(), &clig, &ma, &la] { s5.extend_from_slice(s); }
    let l3 = build_lookup(5, 0, None, &[&s5]);

    // L4: Type 3 Cursive: gid 1 exit (400,100), gid 2 entry (50,20).
    let c12 = cov1(&[1, 2]);
    let mut s3 = Vec::new();
    let a_exit = 14 + c12.len() as u16;
    for v in [1u16, 14, 2, 0, a_exit, a_exit + 6, 0] { pu16(&mut s3, v); }
    s3.extend_from_slice(&c12);
    s3.extend_from_slice(&anchor1(400, 100));
    s3.extend_from_slice(&anchor1(50, 20));
    let l4 = build_lookup(3, 0, None, &[&s3]);

    // L5: Type 1 helper on gid 2 (yPla +30); L6: Type 7 Context fmt 3; L7: Type 8 ChainContext fmt 3; L8: Type 2 PairPos fmt 1.
    let c2 = cov1(&[2]);
    let mut s_two = Vec::new();
    for v in [1u16, 8, 0x0002] { pu16(&mut s_two, v); }
    pi16(&mut s_two, 30);
    s_two.extend_from_slice(&c2);
    let l5 = build_lookup(1, 0, None, &[&s_two]);

    let mut s7 = Vec::new();
    for v in [3u16, 1, 1, 12, 0, 5] { pu16(&mut s7, v); }
    s7.extend_from_slice(&c2);
    let l6 = build_lookup(7, 0, None, &[&s7]);

    let mut s8 = Vec::new();
    for v in [3u16, 1, 18, 1, (18 + c1.len()) as u16, 0, 1, 0, 5] { pu16(&mut s8, v); }
    s8.extend_from_slice(&c1);
    s8.extend_from_slice(&c2);
    let l7 = build_lookup(8, 0, None, &[&s8]);

    let mut s2 = Vec::new();
    for v in [1u16, 12, 0x0004, 0, 1, (12 + c1.len()) as u16] { pu16(&mut s2, v); }
    s2.extend_from_slice(&c1);
    pu16(&mut s2, 1); pu16(&mut s2, 2); pi16(&mut s2, -25);
    let l8 = build_lookup(2, 0, None, &[&s2]);

    let mut lig_s = Vec::new();
    for v in [1u16, 8, 1, (8 + c1.len()) as u16] { pu16(&mut lig_s, v); }
    lig_s.extend_from_slice(&c1);
    for v in [1u16, 4, 3, 2, 2] { pu16(&mut lig_s, v); }
    let gsub = build_layout(&[(tags::LIGA, &[0])], &[build_lookup(4, lookup_flag::IGNORE_MARKS, None, &[&lig_s])], None);

    let gpos = build_layout(
        &[
            (tags::KERN, &[0, 8]),
            (tags::MARK, &[1, 3]),
            (tags::MKMK, &[2]),
            (Tag::new(*b"curs"), &[4]),
            (Tag::new(*b"dist"), &[6, 7]),
        ],
        &[l0, l1, l2, l3, l4, l5, l6, l7, l8],
        None,
    );
    let mut tables = base_tables(6, &[('a', 1), ('b', 2), ('m', 4), ('n', 5)], &[0, 400, 300, 600, 0, 0]);
    tables.push((tags::GDEF, gdef));
    tables.push((tags::GSUB, gsub));
    tables.push((tags::GPOS, gpos));
    let sfnt = build_sfnt(SFNT_TRUETYPE, tables);
    let font = FontRef::from_data(&sfnt).unwrap();
    let mut buf = ShapeBuffer::new();

    let plan = ShapePlan::new(&font, tags::DFLT, None, Direction::Ltr, &[], &[F2Dot14::ONE]).unwrap();
    plan.shape(&font, "amn", &[F2Dot14::ONE], &mut buf).unwrap();
    assert!(approx(buf.glyphs()[0].x_advance, 460.0));
    assert!(approx(buf.glyphs()[1].x_offset, -380.0));
    assert!(approx(buf.glyphs()[1].y_offset, 190.0));
    assert!(approx(buf.glyphs()[2].y_offset, 240.0));

    plan.shape(&font, "ambm", &[], &mut buf).unwrap();
    assert_eq!((buf.len(), buf.glyphs()[0].gid), (3, GlyphId(3)));
    assert!(approx(buf.glyphs()[1].x_offset, -570.0));
    assert!(approx(buf.glyphs()[2].x_offset, -370.0));

    let p_cur = ShapePlan::new(
        &font,
        tags::DFLT,
        None,
        Direction::Ltr,
        &[FeatureSetting::off(tags::LIGA), FeatureSetting::on(Tag::new(*b"curs")), FeatureSetting::on(Tag::new(*b"dist"))],
        &[],
    ).unwrap();
    p_cur.shape(&font, "ab", &[], &mut buf).unwrap();
    // L4 cursive sets y=80; L6 Context +30; L7 ChainContext +30 => 140. L8 PairPos adjusts x_adv -25 after L4 (400 -> 375).
    assert!(approx(buf.glyphs()[0].x_advance, 375.0));
    assert!(approx(buf.glyphs()[1].x_offset, -50.0));
    assert!(approx(buf.glyphs()[1].y_offset, 140.0));

    // Legacy kern fallback when GPOS is absent.
    let mut kern = Vec::new();
    for v in [0u16, 1, 0, 20, 0x0001, 1, 0, 0, 0, 1, 2] { pu16(&mut kern, v); }
    pi16(&mut kern, -40);
    let mut kt = base_tables(3, &[('a', 1), ('b', 2)], &[0, 400, 300]);
    kt.push((tags::KERN, kern));
    let ksfnt = build_sfnt(SFNT_TRUETYPE, kt);
    let kfont = FontRef::from_data(&ksfnt).unwrap();
    let kplan = ShapePlan::new(&kfont, tags::DFLT, None, Direction::Ltr, &[], &[]).unwrap();
    kplan.shape(&kfont, "ab", &[], &mut buf).unwrap();
    assert!(approx(buf.glyphs()[0].x_advance, 360.0));
}

fn wrap_layout(sl: &[u8], fl: &[u8], ll: &[u8], fv: Option<&[u8]>) -> Vec<u8> {
    let hdr = if fv.is_some() { 14 } else { 10 };
    let mut out = Vec::new();
    pu16(&mut out, 1);
    pu16(&mut out, u16::from(fv.is_some()));
    pu16(&mut out, hdr as u16);
    pu16(&mut out, (hdr + sl.len()) as u16);
    pu16(&mut out, (hdr + sl.len() + fl.len()) as u16);
    if fv.is_some() {
        pu32(&mut out, (hdr + sl.len() + fl.len() + ll.len()) as u32);
    }
    out.extend_from_slice(sl);
    out.extend_from_slice(fl);
    out.extend_from_slice(ll);
    if let Some(fv) = fv {
        out.extend_from_slice(fv);
    }
    out
}

fn font_with_gsub(num_glyphs: u16, cmap: &[(char, u16)], gsub: Vec<u8>) -> Vec<u8> {
    let advances = vec![500u16; num_glyphs as usize];
    let mut tables = base_tables(num_glyphs, cmap, &advances);
    tables.push((tags::GSUB, gsub));
    build_sfnt(SFNT_TRUETYPE, tables)
}

fn build_lookup_list(lookups: &[Vec<u8>]) -> Vec<u8> {
    let mut ll = Vec::new();
    pu16(&mut ll, lookups.len() as u16);
    let mut off = 2 + lookups.len() * 2;
    for l in lookups {
        pu16(&mut ll, off as u16);
        off += l.len();
    }
    for l in lookups {
        ll.extend_from_slice(l);
    }
    ll
}

fn build_dflt_script_list(req_idx: u16, feat_indices: &[u16]) -> Vec<u8> {
    let mut sl = Vec::new();
    pu16(&mut sl, 1);
    sl.extend_from_slice(b"DFLT");
    for v in [8u16, 4, 0, 0, req_idx, feat_indices.len() as u16] {
        pu16(&mut sl, v);
    }
    for &fi in feat_indices {
        pu16(&mut sl, fi);
    }
    sl
}

fn build_rev_chain(cov_gid: u16, back_count: u16, look_count: u16, repl: u16) -> Vec<u8> {
    let cov_off = 12 + (back_count + look_count) * 2;
    let mut s = Vec::new();
    pu16(&mut s, 1);
    pu16(&mut s, cov_off);
    pu16(&mut s, back_count);
    for _ in 0..back_count {
        pu16(&mut s, cov_off);
    }
    pu16(&mut s, look_count);
    for _ in 0..look_count {
        pu16(&mut s, cov_off);
    }
    pu16(&mut s, 1);
    pu16(&mut s, repl);
    s.extend_from_slice(&cov1(&[cov_gid]));
    s
}

fn build_chain_ctx3(back_count: u16, look_count: u16, target_lookup: u16) -> Vec<u8> {
    let cov_off = 16 + (back_count + look_count) * 2;
    let mut s = Vec::new();
    pu16(&mut s, 3);
    pu16(&mut s, back_count);
    for _ in 0..back_count {
        pu16(&mut s, cov_off);
    }
    pu16(&mut s, 1);
    pu16(&mut s, cov_off);
    pu16(&mut s, look_count);
    for _ in 0..look_count {
        pu16(&mut s, cov_off);
    }
    for v in [1u16, 0, target_lookup] {
        pu16(&mut s, v);
    }
    s.extend_from_slice(&cov1(&[1]));
    s
}

fn build_aliased_lookup(ltype: u16, sub_count: u16, sub: &[u8]) -> Vec<u8> {
    let off = 6 + sub_count * 2;
    let mut l = Vec::new();
    for v in [ltype, 0, sub_count] {
        pu16(&mut l, v);
    }
    for _ in 0..sub_count {
        pu16(&mut l, off);
    }
    l.extend_from_slice(sub);
    l
}

#[test]
fn layout_repeated_and_aliased_features_do_not_explode_memory() {
    let l0 = build_lookup(1, 0, None, &[&gsub_single2(&[1], &[2])]);
    let l1 = build_lookup(1, 0, None, &[&gsub_single2(&[2], &[3])]);
    let l2 = build_lookup(1, 0, None, &[&gsub_single2(&[3], &[4])]);
    let ll = build_lookup_list(&[l0, l1, l2]);

    // Heap bitset path (1200 > 1024): duplicate feature indices are skipped before burning
    // `MAX_COLLECT_LINKS`, so feature 1 (`l1`) is still collected while feature 1199 (`l2`) is cut.
    let feat_count = 1200usize;
    let mut feat_indices = vec![0u16; 1000];
    feat_indices.push(5000);
    feat_indices.extend(1..feat_count as u16);
    let sl = build_dflt_script_list(0, &feat_indices);

    let shared_off = (2 + feat_count * 6) as u16;
    let mid_off = shared_off + 4 + 500 * 2;
    let tail_off = mid_off + 6;
    let mut fl = Vec::new();
    pu16(&mut fl, feat_count as u16);
    for i in 0..feat_count {
        fl.extend_from_slice(&tags::CCMP.to_bytes());
        let off = match i {
            1 => mid_off,
            1199 => tail_off,
            _ => shared_off,
        };
        pu16(&mut fl, off);
    }
    pu16(&mut fl, 0);
    pu16(&mut fl, 500);
    for _ in 0..499 {
        pu16(&mut fl, 0);
    }
    pu16(&mut fl, 999);
    for v in [0u16, 1, 1, 0, 1, 2] {
        pu16(&mut fl, v);
    }

    let sfnt = font_with_gsub(5, &[('a', 1)], wrap_layout(&sl, &fl, &ll, None));
    let font = FontRef::from_data(&sfnt).unwrap();
    let plan = ShapePlan::new(&font, tags::DFLT, None, Direction::Ltr, &[], &[]).unwrap();
    assert_eq!(plan.gsub_lookup_count(), 2);
    let mut buf = ShapeBuffer::new();
    plan.shape(&font, "a", &[], &mut buf).unwrap();
    assert_eq!(buf.glyphs()[0].gid, GlyphId(3));

    // Stack bitset path (1 <= 1024): `req_idx` runs first as required even when repeated later.
    let sl_small = build_dflt_script_list(0, &[0u16; 256]);
    let mut fl_small = Vec::new();
    pu16(&mut fl_small, 1);
    fl_small.extend_from_slice(b"ss01");
    for v in [8u16, 0, 2, 0, 999] {
        pu16(&mut fl_small, v);
    }
    let sfnt_small = font_with_gsub(5, &[('a', 1)], wrap_layout(&sl_small, &fl_small, &ll, None));
    let font_small = FontRef::from_data(&sfnt_small).unwrap();
    let plan_small =
        ShapePlan::new(&font_small, tags::DFLT, None, Direction::Ltr, &[], &[]).unwrap();
    assert_eq!(plan_small.gsub_lookup_count(), 1);
    plan_small.shape(&font_small, "a", &[], &mut buf).unwrap();
    assert_eq!(buf.glyphs()[0].gid, GlyphId(2));
}

#[test]
fn feature_variations_aliased_condition_sets_stay_bounded() {
    let mut cond_set = Vec::new();
    let cond_count = 500u16;
    pu16(&mut cond_set, cond_count);
    let pass_off = 2 + cond_count as u32 * 4;
    let fail_off = pass_off + 8;
    for _ in 0..cond_count - 1 {
        pu32(&mut cond_set, pass_off);
    }
    pu32(&mut cond_set, fail_off);
    pu16(&mut cond_set, 1); pu16(&mut cond_set, 0); pi16(&mut cond_set, -16384); pi16(&mut cond_set, 16384);
    pu16(&mut cond_set, 1); pu16(&mut cond_set, 0); pi16(&mut cond_set, 8192); pi16(&mut cond_set, 16384);

    let mut subst = Vec::new();
    for v in [1u16, 0, 1, 0] {
        pu16(&mut subst, v);
    }
    pu32(&mut subst, 12);
    for v in [0u16, 1, 0] {
        pu16(&mut subst, v);
    }

    let build_fv = |records: &[(u32, u32)], sets: &[&[u8]]| -> Vec<u8> {
        let mut fv = Vec::new();
        pu16(&mut fv, 1);
        pu16(&mut fv, 0);
        pu32(&mut fv, records.len() as u32);
        for &(c, s) in records {
            pu32(&mut fv, c);
            pu32(&mut fv, s);
        }
        for s in sets {
            fv.extend_from_slice(s);
        }
        fv.extend_from_slice(&subst);
        fv
    };

    // 1,000 consecutive aliased failing sets hit the cache, so the trailing fallback still matches.
    let cs_off = (8 + 1001 * 8) as u32;
    let subst_off = cs_off + cond_set.len() as u32;
    let mut recs = vec![(cs_off, 0u32); 1000];
    recs.push((0, subst_off));
    let fv_cached = build_fv(&recs, &[&cond_set]);
    let l0 = build_lookup(1, 0, None, &[&gsub_single2(&[1], &[2])]);
    let gsub_cached = build_layout(&[(tags::CCMP, &[])], &[l0.clone()], Some(&fv_cached));
    let sfnt_cached = font_with_gsub(3, &[('a', 1)], gsub_cached);
    let font_cached = FontRef::from_data(&sfnt_cached).unwrap();
    let plan_cached =
        ShapePlan::new(&font_cached, tags::DFLT, None, Direction::Ltr, &[], &[]).unwrap();
    assert_eq!(plan_cached.gsub_lookup_count(), 1);
    let mut buf = ShapeBuffer::new();
    plan_cached.shape(&font_cached, "a", &[], &mut buf).unwrap();
    assert_eq!(buf.glyphs()[0].gid, GlyphId(2));

    // Alternating distinct failing sets bypass the 1-slot cache and stop at `MAX_FEATURE_VAR_OPS`.
    let cs_a = (8 + 201 * 8) as u32;
    let cs_b = cs_a + cond_set.len() as u32;
    let subst_alt = cs_b + cond_set.len() as u32;
    let mut alt_recs = Vec::with_capacity(201);
    for i in 0..200 {
        alt_recs.push((if i % 2 == 0 { cs_a } else { cs_b }, 0));
    }
    alt_recs.push((0, subst_alt));
    let fv_capped = build_fv(&alt_recs, &[&cond_set, &cond_set]);
    let gsub_capped = build_layout(&[(tags::CCMP, &[])], &[l0], Some(&fv_capped));
    let sfnt_capped = font_with_gsub(3, &[('a', 1)], gsub_capped);
    let font_capped = FontRef::from_data(&sfnt_capped).unwrap();
    let plan_capped =
        ShapePlan::new(&font_capped, tags::DFLT, None, Direction::Ltr, &[], &[]).unwrap();
    assert_eq!(plan_capped.gsub_lookup_count(), 0);
}

#[test]
fn gsub_heterogeneous_extension_reverse_chain_cannot_trap_forward_loop() {
    // Heterogeneous Extension: SingleSubst (1->2) followed by mismatched ReverseChain (3->5).
    let ext_single = build_ext(1, &gsub_single2(&[1], &[2]));
    let ext_rev_trap = build_ext(8, &build_rev_chain(3, 0, 0, 5));
    let l0 = build_lookup(7, 0, None, &[&ext_single, &ext_rev_trap]);
    let l1 = build_lookup(1, 0, None, &[&gsub_single2(&[3], &[4])]);

    // Extension whose subtable 0 is unreadable (OOB offset) and subtable 1 is ReverseChain.
    let ext_rev_ok = build_ext(8, &build_rev_chain(6, 0, 1, 7));
    let mut l2 = Vec::new();
    for v in [7u16, 0, 2, 0xFFFF, 10] {
        pu16(&mut l2, v);
    }
    l2.extend_from_slice(&ext_rev_ok);

    // 1 -> 0 MultipleSubst deletion must still inspect consecutive shifted glyphs.
    let l3 = build_lookup(2, 0, None, &[&gsub_multiple(8, &[])]);

    let gsub = build_layout(&[(tags::CCMP, &[0, 1, 2, 3])], &[l0, l1, l2, l3], None);
    let cmap = [('a', 1), ('b', 3), ('c', 6), ('d', 8), ('e', 9)];
    let sfnt = font_with_gsub(10, &cmap, gsub);
    let font = FontRef::from_data(&sfnt).unwrap();
    let plan = ShapePlan::new(&font, tags::DFLT, None, Direction::Ltr, &[], &[]).unwrap();
    let mut buf = ShapeBuffer::new();

    plan.shape(&font, "ab", &[], &mut buf).unwrap();
    assert_eq!(buf.glyphs().iter().map(|g| g.gid.0).collect::<Vec<_>>(), vec![2, 4]);

    plan.shape(&font, "ccc", &[], &mut buf).unwrap();
    assert_eq!(buf.glyphs().iter().map(|g| g.gid.0).collect::<Vec<_>>(), vec![6, 7, 6]);

    plan.shape(&font, "dde", &[], &mut buf).unwrap();
    assert_eq!(buf.glyphs().iter().map(|g| g.gid.0).collect::<Vec<_>>(), vec![9]);
}

#[test]
fn gsub_aliased_subtables_rules_ligatures_and_overlong_lookahead_bounded() {
    let l_after = build_lookup(1, 0, None, &[&gsub_single2(&[1], &[2])]);
    let l_alt = build_lookup(1, 0, None, &[&gsub_single2(&[1], &[3])]);
    let run_shape = |lookups: Vec<Vec<u8>>, active: &[u16], text: &str| -> Vec<u16> {
        let gsub = build_layout(&[(tags::CCMP, active)], &lookups, None);
        let sfnt = font_with_gsub(4, &[('a', 1)], gsub);
        let font = FontRef::from_data(&sfnt).unwrap();
        let plan = ShapePlan::new(&font, tags::DFLT, None, Direction::Ltr, &[], &[]).unwrap();
        let mut buf = ShapeBuffer::new();
        plan.shape(&font, text, &[], &mut buf).unwrap();
        buf.glyphs().iter().map(|g| g.gid.0).collect()
    };

    // Aliased non-matching subtables exhaust budget on 8 glyphs (80,000 > 73,728) but not on 1.
    let miss_single = gsub_single2(&[99], &[2]);
    let aliased_subs = build_aliased_lookup(1, 10_000, &miss_single);
    assert_eq!(run_shape(vec![aliased_subs.clone(), l_after.clone()], &[0, 1], "a"), vec![2]);
    assert_eq!(run_shape(vec![aliased_subs, l_after.clone()], &[0, 1], "aaaaaaaa"), vec![1; 8]);

    // Aliased non-matching SequenceContext Format 1 rules exhaust budget on 8 glyphs.
    let mut ctx_sub = Vec::new();
    for v in [1u16, 8, 1, 14] {
        pu16(&mut ctx_sub, v);
    }
    ctx_sub.extend_from_slice(&cov1(&[1]));
    pu16(&mut ctx_sub, 10_000);
    for _ in 0..10_000 {
        pu16(&mut ctx_sub, 20_002);
    }
    for v in [2u16, 0, 99] {
        pu16(&mut ctx_sub, v);
    }
    let aliased_ctx = build_lookup(5, 0, None, &[&ctx_sub]);
    assert_eq!(run_shape(vec![aliased_ctx, l_after.clone()], &[0, 1], "aaaaaaaa"), vec![1; 8]);

    // Aliased non-matching LigatureSubst candidates exhaust budget on 8 glyphs.
    let mut lig_sub = Vec::new();
    for v in [1u16, 8, 1, 14] {
        pu16(&mut lig_sub, v);
    }
    lig_sub.extend_from_slice(&cov1(&[1]));
    pu16(&mut lig_sub, 10_000);
    for _ in 0..10_000 {
        pu16(&mut lig_sub, 20_002);
    }
    for v in [2u16, 2, 99] {
        pu16(&mut lig_sub, v);
    }
    let aliased_lig = build_lookup(4, 0, None, &[&lig_sub]);
    assert_eq!(run_shape(vec![aliased_lig, l_after.clone()], &[0, 1], "aaaaaaaa"), vec![1; 8]);

    // ChainedSequenceContext Format 3: 64-glyph lookahead matches; 65-glyph lookahead/backtrack do not.
    let long = "a".repeat(66);
    let ok64 = build_lookup(6, 0, None, &[&build_chain_ctx3(0, 64, 1)]);
    assert_eq!(run_shape(vec![ok64, l_after.clone()], &[0], &long)[0], 2);
    let bad_look = build_lookup(6, 0, None, &[&build_chain_ctx3(0, 65, 1)]);
    assert_eq!(run_shape(vec![bad_look, l_after.clone()], &[0], &long)[0], 1);
    let bad_back = build_lookup(6, 0, None, &[&build_chain_ctx3(65, 0, 1)]);
    assert_eq!(run_shape(vec![bad_back, l_after.clone()], &[0], &long)[65], 1);

    // ChainedSequenceContext Format 1: over-long rule (look_count = 65) is skipped; next rule runs.
    let mut cc1 = Vec::new();
    for v in [1u16, 8, 1, 14] {
        pu16(&mut cc1, v);
    }
    cc1.extend_from_slice(&cov1(&[1]));
    for v in [2u16, 6, 148, 0, 1, 65] {
        pu16(&mut cc1, v);
    }
    for _ in 0..65 {
        pu16(&mut cc1, 1);
    }
    for v in [1u16, 0, 2, 0, 1, 1, 1, 1, 0, 1] {
        pu16(&mut cc1, v);
    }
    let cc1_lookup = build_lookup(6, 0, None, &[&cc1]);
    assert_eq!(run_shape(vec![cc1_lookup, l_after, l_alt], &[0], &long)[0], 2);

    // ReverseChainSingleSubst: 65-glyph lookahead and backtrack are rejected.
    let rc_look = build_lookup(8, 0, None, &[&build_rev_chain(1, 0, 65, 2)]);
    assert!(run_shape(vec![rc_look], &[0], &long).iter().all(|&g| g == 1));
    let rc_back = build_lookup(8, 0, None, &[&build_rev_chain(1, 65, 0, 2)]);
    assert!(run_shape(vec![rc_back], &[0], &long).iter().all(|&g| g == 1));
}