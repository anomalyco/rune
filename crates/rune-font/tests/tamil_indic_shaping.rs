mod common;

use common::{
    approx, base_tables, build_layout, build_lookup, build_sfnt, classdef1, cov1, gsub_multiple,
    gsub_single2, pi16, pu16,
};
#[cfg(feature = "aat")]
use common::pu32;
#[cfg(feature = "aat")]
use rune_font::GlyphId;
use rune_font::{Direction, FontRef, SFNT_TRUETYPE, ShapeBuffer, ShapePlan, Tag, tags};

fn gids(buf: &ShapeBuffer) -> Vec<u16> {
    buf.glyphs().iter().map(|g| g.gid.0).collect()
}

fn clusters(buf: &ShapeBuffer) -> Vec<u32> {
    buf.glyphs().iter().map(|g| g.cluster).collect()
}

fn build_script_layout(script: Tag, features: &[(Tag, &[u16])], lookups: &[Vec<u8>]) -> Vec<u8> {
    let mut layout = build_layout(features, lookups, None);
    layout[12..16].copy_from_slice(&script.to_bytes());
    layout
}

fn gsub_lig(first: u16, rest: &[u16], lig_gid: u16) -> Vec<u8> {
    let mut lig = Vec::new();
    pu16(&mut lig, lig_gid);
    pu16(&mut lig, (1 + rest.len()) as u16);
    for &g in rest {
        pu16(&mut lig, g);
    }
    let mut set = Vec::new();
    pu16(&mut set, 1);
    pu16(&mut set, 4);
    set.extend_from_slice(&lig);
    let cov = cov1(&[first]);
    let mut sub = Vec::new();
    pu16(&mut sub, 1);
    pu16(&mut sub, (8 + set.len()) as u16);
    pu16(&mut sub, 1);
    pu16(&mut sub, 8);
    sub.extend_from_slice(&set);
    sub.extend_from_slice(&cov);
    sub
}

fn gpos_single_xadv(gid: u16, dx: i16) -> Vec<u8> {
    let cov = cov1(&[gid]);
    let mut sub = Vec::new();
    pu16(&mut sub, 1);
    pu16(&mut sub, 8);
    pu16(&mut sub, 4);
    pi16(&mut sub, dx);
    sub.extend_from_slice(&cov);
    sub
}

fn build_gdef_classes(classes: &[u16]) -> Vec<u8> {
    let cd = classdef1(1, classes);
    let mut out = Vec::new();
    for v in [1u16, 0, 12, 0, 0, 0] {
        pu16(&mut out, v);
    }
    out.extend_from_slice(&cd);
    out
}

#[cfg(feature = "aat")]
fn morx_single(from: u16, to: u16) -> Vec<u8> {
    let mut nc = Vec::new();
    for v in [8u16, from, 1, to] {
        pu16(&mut nc, v);
    }
    let mut morx = Vec::new();
    pu16(&mut morx, 2);
    pu16(&mut morx, 0);
    pu32(&mut morx, 1);
    pu32(&mut morx, 1);
    pu32(&mut morx, (16 + 12 + nc.len()) as u32);
    pu32(&mut morx, 0);
    pu32(&mut morx, 1);
    pu32(&mut morx, (12 + nc.len()) as u32);
    pu32(&mut morx, 4);
    pu32(&mut morx, 1);
    morx.extend_from_slice(&nc);
    morx
}

#[cfg(feature = "aat")]
fn kerx_pair(left: u16, right: u16, delta: i16) -> Vec<u8> {
    let mut kerx = Vec::new();
    pu16(&mut kerx, 2);
    pu16(&mut kerx, 0);
    pu32(&mut kerx, 1);
    pu32(&mut kerx, 12 + 16 + 6);
    pu32(&mut kerx, 0);
    pu32(&mut kerx, 0);
    for v in [1u32, 0, 0, 0] {
        pu32(&mut kerx, v);
    }
    pu16(&mut kerx, left);
    pu16(&mut kerx, right);
    pi16(&mut kerx, delta);
    kerx
}

#[test]
fn tamil_and_malayalam_pre_base_matra_stops_after_ligated_half() {
    // Tamil: sa=1, matra_e=2, na=3, pulli=4, matra_ai=5, n_half=20.
    // Malayalam: ka=6, virama=7, matra_e=8, k_half=21.
    // Devanagari: ka=9, ta=10, virama=11, matra_i=12, k_half=22.
    let cmap = [
        ('\u{0B9A}', 1),
        ('\u{0BC6}', 2),
        ('\u{0BA9}', 3),
        ('\u{0BCD}', 4),
        ('\u{0BC8}', 5),
        ('\u{0D15}', 6),
        ('\u{0D4D}', 7),
        ('\u{0D46}', 8),
        ('\u{0915}', 9),
        ('\u{0924}', 10),
        ('\u{094D}', 11),
        ('\u{093F}', 12),
    ];
    let lookups = vec![
        build_lookup(4, 0, None, &[&gsub_lig(3, &[4], 20)]),
        build_lookup(4, 0, None, &[&gsub_lig(6, &[7], 21)]),
        build_lookup(4, 0, None, &[&gsub_lig(9, &[11], 22)]),
    ];
    let mut tables = base_tables(32, &cmap, &[]);
    tables.push((tags::GSUB, build_layout(&[(tags::HALF, &[0, 1, 2])], &lookups, None)));
    let bytes = build_sfnt(SFNT_TRUETYPE, tables);
    let font = FontRef::from_data(&bytes).unwrap();
    let mut buf = ShapeBuffer::new();

    // சென்னை: `ை` (5) must land after ligated `ன்` (20) and keep `ன்` (6) distinct from `னை` (12).
    let taml = ShapePlan::new(&font, tags::TML2, None, Direction::Ltr, &[], &[]).unwrap();
    taml.shape(&font, "சென்னை", &[], &mut buf).unwrap();
    assert_eq!(gids(&buf), vec![2, 1, 20, 5, 3]);
    assert_eq!(clusters(&buf), vec![0, 0, 6, 12, 12]);

    // Malayalam matches Tamil: `െ` (8) lands after ligated `ക്` (21).
    let mlym = ShapePlan::new(&font, tags::MLM2, None, Direction::Ltr, &[], &[]).unwrap();
    mlym.shape(&font, "\u{0D15}\u{0D4D}\u{0D15}\u{0D46}", &[], &mut buf).unwrap();
    assert_eq!(gids(&buf), vec![21, 8, 6]);
    assert_eq!(clusters(&buf), vec![0, 6, 6]);

    // Devanagari क्ति keeps `ि` (12) before ligated `क्` (22) and merges the cluster.
    let deva = ShapePlan::new(&font, tags::DEV2, None, Direction::Ltr, &[], &[]).unwrap();
    deva.shape(&font, "\u{0915}\u{094D}\u{0924}\u{093F}", &[], &mut buf).unwrap();
    assert_eq!(gids(&buf), vec![12, 22, 10]);
    assert_eq!(clusters(&buf), vec![0, 0, 0]);
}

#[test]
fn tamil_unligated_clusters_and_multiple_pre_matras() {
    let cmap = [
        ('\u{0B9A}', 1),
        ('\u{0BC6}', 2),
        ('\u{0BA9}', 3),
        ('\u{0BCD}', 4),
        ('\u{0BC8}', 5),
    ];
    let bytes = build_sfnt(SFNT_TRUETYPE, base_tables(16, &cmap, &[]));
    let font = FontRef::from_data(&bytes).unwrap();
    let plan = ShapePlan::new(&font, tags::TML2, None, Direction::Ltr, &[], &[]).unwrap();
    let mut buf = ShapeBuffer::new();

    plan.shape(&font, "சென்னை", &[], &mut buf).unwrap();
    assert_eq!(gids(&buf), vec![2, 1, 3, 4, 5, 3]);
    assert_eq!(clusters(&buf), vec![0, 0, 6, 9, 12, 12]);

    // Consecutive pre-base matras in small branch must terminate in original relative order.
    plan.shape(&font, "\u{0BA9}\u{0BCD}\u{0BA9}\u{0BC8}\u{0BC6}", &[], &mut buf)
        .unwrap();
    assert_eq!(gids(&buf), vec![3, 4, 5, 2, 3]);
    assert_eq!(clusters(&buf), vec![0, 3, 6, 6, 6]);

    // Large Tamil syllable (`base > 32`) with multiple pre-base matras matches the small branch.
    let mut tables = base_tables(160, &cmap, &[]);
    let exp: Vec<u16> = (100..140).collect();
    tables.push((
        tags::GSUB,
        build_script_layout(
            tags::TML2,
            &[(tags::CCMP, &[0])],
            &[build_lookup(2, 0, None, &[&gsub_multiple(5, &exp)])],
        ),
    ));
    let lbytes = build_sfnt(SFNT_TRUETYPE, tables);
    let lfont = FontRef::from_data(&lbytes).unwrap();
    let lplan = ShapePlan::new(&lfont, tags::TML2, None, Direction::Ltr, &[], &[]).unwrap();
    lplan.shape(&lfont, "\u{0BA9}\u{0BCD}\u{0BA9}\u{0BC8}", &[], &mut buf)
        .unwrap();
    let mut want = vec![3u16, 4];
    want.extend(100..140u16);
    want.push(3);
    assert_eq!(gids(&buf), want);
    let mut want_cl = vec![0u32, 3];
    want_cl.extend(std::iter::repeat_n(6u32, 41));
    assert_eq!(clusters(&buf), want_cl);
}

#[test]
fn tamil_akhn_absorbing_base_preserves_base_pos_for_pre_base_matra() {
    // ka=1, pulli=2, ssa=3, matra_ee=4, kssa=30.
    let cmap = [
        ('\u{0B95}', 1),
        ('\u{0BCD}', 2),
        ('\u{0BB7}', 3),
        ('\u{0BC7}', 4),
    ];
    let mut tables = base_tables(40, &cmap, &[]);
    tables.push((
        tags::GSUB,
        build_script_layout(
            tags::TML2,
            &[(tags::AKHN, &[0])],
            &[build_lookup(4, 0, None, &[&gsub_lig(1, &[2, 3], 30)])],
        ),
    ));
    let bytes = build_sfnt(SFNT_TRUETYPE, tables);
    let font = FontRef::from_data(&bytes).unwrap();
    let plan = ShapePlan::new(&font, tags::TML2, None, Direction::Ltr, &[], &[]).unwrap();
    let mut buf = ShapeBuffer::new();

    plan.shape(&font, "க்ஷே", &[], &mut buf).unwrap();
    assert_eq!(gids(&buf), vec![4, 30]);
    assert_eq!(clusters(&buf), vec![0, 0]);

    plan.shape(&font, "க்க்ஷே", &[], &mut buf).unwrap();
    assert_eq!(gids(&buf), vec![1, 2, 4, 30]);
    assert_eq!(clusters(&buf), vec![0, 3, 6, 6]);
}

#[test]
fn indic_ccmp_runs_before_initial_reorder_and_liga_crosses_cleared_syllables() {
    let cmap = [('\u{0B9A}', 1), ('\u{0BC6}', 2), ('\u{0B95}', 3)];
    let lookups = vec![
        build_lookup(4, 0, None, &[&gsub_lig(1, &[2], 20)]), // ccmp: logical [sa, e] -> 20
        build_lookup(4, 0, None, &[&gsub_lig(1, &[3], 30)]), // liga: cross-syllable [sa, ka] -> 30
    ];
    let mut tables = base_tables(40, &cmap, &[]);
    tables.push((
        tags::GSUB,
        build_script_layout(tags::TML2, &[(tags::CCMP, &[0]), (tags::LIGA, &[1])], &lookups),
    ));
    let bytes = build_sfnt(SFNT_TRUETYPE, tables);
    let font = FontRef::from_data(&bytes).unwrap();
    let plan = ShapePlan::new(&font, tags::TML2, None, Direction::Ltr, &[], &[]).unwrap();
    let mut buf = ShapeBuffer::new();

    plan.shape(&font, "\u{0B9A}\u{0BC6}", &[], &mut buf).unwrap();
    assert_eq!(gids(&buf), vec![20]);

    plan.shape(&font, "\u{0B9A}\u{0B95}", &[], &mut buf).unwrap();
    assert_eq!(gids(&buf), vec![30]);
}

#[cfg(feature = "aat")]
#[test]
fn hybrid_aat_morx_and_kerx_precedence_and_composed_matra() {
    let cmap = [
        ('a', 1),
        ('b', 3),
        ('\u{0BCB}', 6),
        ('\u{0BC7}', 7),
        ('\u{0BBE}', 8),
        ('\u{0BAA}', 9),
    ];
    let gsub = build_script_layout(
        tags::LATN,
        &[(tags::CCMP, &[0])],
        &[build_lookup(1, 0, None, &[&gsub_single2(&[1], &[2])])],
    );
    let gpos_morx = build_script_layout(
        tags::LATN,
        &[(tags::KERN, &[0])],
        &[build_lookup(1, 0, None, &[&gpos_single_xadv(5, -20)])],
    );
    let gpos_gsub = build_script_layout(
        tags::LATN,
        &[(tags::KERN, &[0])],
        &[build_lookup(1, 0, None, &[&gpos_single_xadv(2, -20)])],
    );
    let gpos_raw = build_script_layout(
        tags::LATN,
        &[(tags::KERN, &[0])],
        &[build_lookup(1, 0, None, &[&gpos_single_xadv(1, -20)])],
    );
    let mut buf = ShapeBuffer::new();

    // morx + GSUB + kerx + GPOS (e.g. Tamil MN): morx & kerx win; mapped U+0BCB stays composed.
    let mut t1 = base_tables(16, &cmap, &[500; 16]);
    t1.push((Tag::new(*b"morx"), morx_single(1, 5)));
    t1.push((Tag::new(*b"kerx"), kerx_pair(5, 3, -45)));
    t1.push((tags::GSUB, gsub.clone()));
    t1.push((tags::GPOS, gpos_morx.clone()));
    let b1 = build_sfnt(SFNT_TRUETYPE, t1);
    let f1 = FontRef::from_data(&b1).unwrap();
    let p1 = ShapePlan::new(&f1, tags::LATN, None, Direction::Ltr, &[], &[]).unwrap();
    assert!(p1.has_morx() && p1.has_kerx());
    assert_eq!(p1.gsub_lookup_count(), 0);
    assert_eq!(p1.gpos_lookup_count(), 0);
    p1.shape(&f1, "ab", &[], &mut buf).unwrap();
    assert_eq!(buf.glyphs()[0].gid, GlyphId(5));
    assert!(approx(buf.glyphs()[0].x_advance, 455.0));

    let p1_ta = ShapePlan::new(&f1, tags::TML2, None, Direction::Ltr, &[], &[]).unwrap();
    p1_ta.shape(&f1, "\u{0BAA}\u{0BCB}", &[], &mut buf).unwrap();
    assert_eq!(gids(&buf), vec![9, 6]);

    // morx + GSUB + GPOS (no kerx, e.g. InaiMathi-MN): morx & GPOS run.
    let mut t2 = base_tables(16, &cmap, &[500; 16]);
    t2.push((Tag::new(*b"morx"), morx_single(1, 5)));
    t2.push((tags::GSUB, gsub.clone()));
    t2.push((tags::GPOS, gpos_morx));
    let b2 = build_sfnt(SFNT_TRUETYPE, t2);
    let f2 = FontRef::from_data(&b2).unwrap();
    let p2 = ShapePlan::new(&f2, tags::LATN, None, Direction::Ltr, &[], &[]).unwrap();
    assert!(p2.has_morx() && !p2.has_kerx());
    p2.shape(&f2, "ab", &[], &mut buf).unwrap();
    assert_eq!(gids(&buf), vec![5, 3]);
    assert!(approx(buf.glyphs()[0].x_advance, 480.0));

    // GSUB + kerx + GPOS (no morx): GPOS beats kerx (HarfBuzz #3008).
    let mut t3 = base_tables(16, &cmap, &[500; 16]);
    t3.push((Tag::new(*b"kerx"), kerx_pair(2, 3, -45)));
    t3.push((tags::GSUB, gsub));
    t3.push((tags::GPOS, gpos_gsub));
    let b3 = build_sfnt(SFNT_TRUETYPE, t3);
    let f3 = FontRef::from_data(&b3).unwrap();
    let p3 = ShapePlan::new(&f3, tags::LATN, None, Direction::Ltr, &[], &[]).unwrap();
    assert!(!p3.has_morx() && !p3.has_kerx());
    p3.shape(&f3, "ab", &[], &mut buf).unwrap();
    assert_eq!(gids(&buf), vec![2, 3]);
    assert!(approx(buf.glyphs()[0].x_advance, 480.0));

    // kerx + GPOS (no morx, no GSUB): kerx beats GPOS.
    let mut t4 = base_tables(16, &cmap, &[500; 16]);
    t4.push((Tag::new(*b"kerx"), kerx_pair(1, 3, -45)));
    t4.push((tags::GPOS, gpos_raw));
    let b4 = build_sfnt(SFNT_TRUETYPE, t4);
    let f4 = FontRef::from_data(&b4).unwrap();
    let p4 = ShapePlan::new(&f4, tags::LATN, None, Direction::Ltr, &[], &[]).unwrap();
    assert!(!p4.has_morx() && p4.has_kerx());
    p4.shape(&f4, "ab", &[], &mut buf).unwrap();
    assert!(approx(buf.glyphs()[0].x_advance, 455.0));
}

#[cfg(feature = "aat")]
#[test]
fn use_early_mark_zeroing_skipped_when_kerx_replaces_gpos() {
    let cmap = [('\u{A98F}', 1), ('\u{A9B6}', 2)];
    let gpos = build_script_layout(
        tags::JAVA,
        &[(tags::DIST, &[0])],
        &[build_lookup(1, 0, None, &[&gpos_single_xadv(2, 40)])],
    );
    let mut tables = base_tables(16, &cmap, &[0, 500, 300]);
    tables.push((tags::GDEF, build_gdef_classes(&[1, 3])));
    tables.push((tags::GPOS, gpos));
    tables.push((Tag::new(*b"kerx"), kerx_pair(9, 10, -20)));
    let bytes = build_sfnt(SFNT_TRUETYPE, tables);
    let font = FontRef::from_data(&bytes).unwrap();
    let plan = ShapePlan::new(&font, tags::JAVA, None, Direction::Ltr, &[], &[]).unwrap();
    assert!(plan.has_kerx());
    let mut buf = ShapeBuffer::new();
    plan.shape(&font, "\u{A98F}\u{A9B6}", &[], &mut buf).unwrap();
    assert!(approx(buf.glyphs()[1].x_advance, 300.0));
    assert!(approx(buf.glyphs()[1].x_offset, 0.0));
}

#[test]
fn indic_tml2_keeps_gdef_mark_vowel_advances_nonzero() {
    let cmap = [('\u{0B9A}', 1), ('\u{0BC6}', 2), ('\u{0BBE}', 3)];
    let mut tables = base_tables(8, &cmap, &[0, 600, 700, 500]);
    tables.push((tags::GDEF, build_gdef_classes(&[1, 3, 3])));
    tables.push((tags::GSUB, build_script_layout(tags::TML2, &[], &[])));
    let bytes = build_sfnt(SFNT_TRUETYPE, tables);
    let font = FontRef::from_data(&bytes).unwrap();
    let plan = ShapePlan::new(&font, tags::TML2, None, Direction::Ltr, &[], &[]).unwrap();
    let mut buf = ShapeBuffer::new();
    plan.shape(&font, "\u{0B9A}\u{0BC6}\u{0B9A}\u{0BBE}", &[], &mut buf)
        .unwrap();
    assert_eq!(gids(&buf), vec![2, 1, 1, 3]);
    assert!(approx(buf.glyphs()[0].x_advance, 700.0));
    assert!(approx(buf.glyphs()[0].x_offset, 0.0));
    assert!(approx(buf.glyphs()[3].x_advance, 500.0));
    assert!(approx(buf.glyphs()[3].x_offset, 0.0));
}

#[test]
fn malformed_aat_morx_and_kerx_do_not_suppress_valid_opentype() {
    let cmap = [('a', 1), ('b', 3)];
    let gsub = build_script_layout(
        tags::LATN,
        &[(tags::CCMP, &[0])],
        &[build_lookup(1, 0, None, &[&gsub_single2(&[1], &[2])])],
    );
    let gpos = build_script_layout(
        tags::LATN,
        &[(tags::KERN, &[0])],
        &[build_lookup(1, 0, None, &[&gpos_single_xadv(2, -20)])],
    );
    // Truncated 4-byte morx and kerx tables (below 8-byte AAT header) must fail parsing and fall
    // back to valid GSUB/GPOS rather than suppressing them.
    let mut tables = base_tables(8, &cmap, &[500; 8]);
    tables.push((Tag::new(*b"morx"), vec![0, 2, 0, 0]));
    tables.push((Tag::new(*b"kerx"), vec![0, 2, 0, 0]));
    tables.push((tags::GSUB, gsub));
    tables.push((tags::GPOS, gpos));
    let bytes = build_sfnt(SFNT_TRUETYPE, tables);
    let font = FontRef::from_data(&bytes).unwrap();
    let plan = ShapePlan::new(&font, tags::LATN, None, Direction::Ltr, &[], &[]).unwrap();
    assert!(!plan.has_morx() && !plan.has_kerx());
    let mut buf = ShapeBuffer::new();
    plan.shape(&font, "ab", &[], &mut buf).unwrap();
    assert_eq!(gids(&buf), vec![2, 3]);
    assert!(approx(buf.glyphs()[0].x_advance, 480.0));
}
