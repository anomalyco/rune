mod common;

use common::{
    approx, base_tables, build_layout, build_lookup, build_sfnt, cov1, gsub_multiple, gsub_single2,
    pi16, pi32, pu16, pu32,
};
use rune_font::{
    BufferClusterLevel, Cmap, ComplexShaper, Direction, EmbeddedBitmaps, FontError, FontRef,
    GlyphId, IndicScript, SFNT_TRUETYPE, ShapeBuffer, ShapeOptions, ShapePlan, ShaperData, Stat,
    Tag, UnicodeBuffer, glyph_mask, guess_script_direction, tags,
};

fn gsub_lig(first: u16, rest: &[u16], lig_gid: u16) -> Vec<u8> {
    let cov = cov1(&[first]);
    let mut lig = Vec::new();
    pu16(&mut lig, lig_gid);
    pu16(&mut lig, (rest.len() + 1) as u16);
    for &g in rest {
        pu16(&mut lig, g);
    }
    let mut set = Vec::new();
    pu16(&mut set, 1);
    pu16(&mut set, 4);
    set.extend_from_slice(&lig);
    let mut out = Vec::new();
    pu16(&mut out, 1);
    pu16(&mut out, 8);
    pu16(&mut out, 1);
    pu16(&mut out, (8 + cov.len()) as u16);
    out.extend_from_slice(&cov);
    out.extend_from_slice(&set);
    out
}

fn ctx_fmt3(inputs: &[u16], seq_idx: u16, lookup_idx: u16) -> Vec<u8> {
    let covs: Vec<Vec<u8>> = inputs.iter().map(|&g| cov1(&[g])).collect();
    let mut off = 6 + inputs.len() * 2 + 4;
    let mut out = Vec::new();
    pu16(&mut out, 3);
    pu16(&mut out, inputs.len() as u16);
    pu16(&mut out, 1);
    for c in &covs {
        pu16(&mut out, off as u16);
        off += c.len();
    }
    pu16(&mut out, seq_idx);
    pu16(&mut out, lookup_idx);
    for c in covs {
        out.extend_from_slice(&c);
    }
    out
}

fn chain_ctx_fmt3(back: &[u16], inputs: &[u16], look: &[u16], seq_idx: u16, lookup_idx: u16) -> Vec<u8> {
    let bc: Vec<Vec<u8>> = back.iter().map(|&g| cov1(&[g])).collect();
    let ic: Vec<Vec<u8>> = inputs.iter().map(|&g| cov1(&[g])).collect();
    let lc: Vec<Vec<u8>> = look.iter().map(|&g| cov1(&[g])).collect();
    let mut off = 2 + (2 + bc.len() * 2) + (2 + ic.len() * 2) + (2 + lc.len() * 2) + 2 + 4;
    let mut out = Vec::new();
    pu16(&mut out, 3);
    for group in [&bc, &ic, &lc] {
        pu16(&mut out, group.len() as u16);
        for c in group {
            pu16(&mut out, off as u16);
            off += c.len();
        }
    }
    pu16(&mut out, 1);
    pu16(&mut out, seq_idx);
    pu16(&mut out, lookup_idx);
    for group in [bc, ic, lc] {
        for c in group {
            out.extend_from_slice(&c);
        }
    }
    out
}

fn shape_gids(buf: &ShapeBuffer) -> Vec<u16> {
    buf.glyphs().iter().map(|g| g.gid.0).collect()
}

fn shape_clusters(buf: &ShapeBuffer) -> Vec<u32> {
    buf.glyphs().iter().map(|g| g.cluster).collect()
}

fn build_eblc(major: u16, bit_depth: u8, start: u16, end: u16, sub: Vec<u8>) -> Vec<u8> {
    let mut list = Vec::new();
    pu16(&mut list, start);
    pu16(&mut list, end);
    pu32(&mut list, 8);
    list.extend_from_slice(&sub);
    let mut out = Vec::new();
    pu16(&mut out, major);
    pu16(&mut out, 0);
    pu32(&mut out, 1);
    pu32(&mut out, 56);
    pu32(&mut out, list.len() as u32);
    pu32(&mut out, 1);
    pu32(&mut out, 0);
    out.extend_from_slice(&[0u8; 24]);
    pu16(&mut out, start);
    pu16(&mut out, end);
    out.extend_from_slice(&[12, 12, bit_depth, 1]);
    out.extend_from_slice(&list);
    out
}

#[test]
fn p1_1_contextual_mask_and_syllable_isolation() {
    let cmap = [('\u{0915}', 1), ('\u{0924}', 2), ('\u{094D}', 4)];
    let lookups = vec![
        build_lookup(1, 0, None, &[&gsub_single2(&[4], &[40])]),                // 0: virama -> 40
        build_lookup(1, 0, None, &[&gsub_single2(&[1], &[50])]),                // 1: ka -> 50
        build_lookup(1, 0, None, &[&gsub_single2(&[1], &[60])]),                // 2: ka -> 60
        build_lookup(4, 0, None, &[&gsub_lig(50, &[4], 71)]),                   // 3: 50 + 4 -> 71
        build_lookup(5, 0, None, &[&ctx_fmt3(&[4, 2], 0, 0)]),                  // 4: half ctx [4,2] (2 lacks HALF)
        build_lookup(6, 0, None, &[&chain_ctx_fmt3(&[], &[4, 2], &[], 0, 0)]),  // 5: half chain [4,2]
        build_lookup(5, 0, None, &[&ctx_fmt3(&[1, 4], 0, 1)]),                  // 6: half ctx [1,4] -> 50
        build_lookup(5, 0, None, &[&ctx_fmt3(&[50, 4], 0, 3)]),                 // 7: nested lig [50,4] -> 71
        build_lookup(5, 0, None, &[&ctx_fmt3(&[1, 1], 0, 2)]),                  // 8: pres ctx [1,1] across syllables
        build_lookup(6, 0, None, &[&chain_ctx_fmt3(&[], &[1, 1], &[], 0, 2)]),  // 9: pres chain [1,1]
    ];
    let features: &[(Tag, &[u16])] = &[
        (tags::HALF, &[4, 5, 6, 7]),
        (tags::PRES, &[8, 9]),
    ];
    let mut tables = base_tables(80, &cmap, &[]);
    tables.push((tags::GSUB, build_layout(features, &lookups, None)));
    let bytes = build_sfnt(SFNT_TRUETYPE, tables);
    let font = FontRef::from_data(&bytes).unwrap();
    let plan = ShapePlan::new(&font, tags::DEV2, None, Direction::Ltr, &[], &[]).unwrap();
    let mut buf = ShapeBuffer::new();

    // In क्त, ta(2) lacks HALF so lookups 4/5 must NOT match; [1,4] matches -> 50, then nested lig -> 71.
    plan.shape(&font, "\u{0915}\u{094D}\u{0924}", &[], &mut buf).unwrap();
    assert_eq!(shape_gids(&buf), vec![71, 2]);

    // In कक, the two consonants are distinct syllables so pres lookups 8/9 must NOT cross the boundary.
    plan.shape(&font, "\u{0915}\u{0915}", &[], &mut buf).unwrap();
    assert_eq!(shape_gids(&buf), vec![1, 1]);
}

#[test]
fn p1_2_sinhala_split_matra_0dda_and_0ddd_stay_in_syllable() {
    // ka=1, ma=2, 0DD9=3, 0DCA=4, 0DDA=5, 0DCF=6, 0DDC=7, 0DDD=8, psts(ka+0DCA)=40
    let cmap = [
        ('\u{0D9A}', 1), ('\u{0DB8}', 2), ('\u{0DD9}', 3), ('\u{0DCA}', 4),
        ('\u{0DDA}', 5), ('\u{0DCF}', 6), ('\u{0DDC}', 7), ('\u{0DDD}', 8),
    ];
    let bytes = build_sfnt(SFNT_TRUETYPE, base_tables(50, &cmap, &[]));
    let font = FontRef::from_data(&bytes).unwrap();
    let plan = ShapePlan::new(&font, tags::SINH, None, Direction::Ltr, &[], &[]).unwrap();
    let mut buf = ShapeBuffer::new();

    // කේම (ka + 0DDA + ma): 0DDA -> 0DD9 + 0DCA in syllable 1; reorders to [0DD9, ka, 0DCA, ma].
    plan.shape(&font, "\u{0D9A}\u{0DDA}\u{0DB8}", &[], &mut buf).unwrap();
    assert_eq!(shape_gids(&buf), vec![3, 1, 4, 2]);
    assert_eq!(shape_clusters(&buf), vec![0, 0, 0, 6]);
    assert_eq!(buf.mask(2).unwrap() & glyph_mask::HALN, 0);

    // Three-part decomposition U+0DDD -> U+0DD9 + U+0DCF + U+0DCA stays in one syllable.
    plan.shape(&font, "\u{0D9A}\u{0DDD}", &[], &mut buf).unwrap();
    assert_eq!(shape_gids(&buf), vec![3, 1, 6, 4]);
    assert_eq!(shape_clusters(&buf), vec![0, 0, 0, 0]);

    // A psts ligature on ka + 0DCA succeeds because both share syllable 1.
    let lookups = vec![build_lookup(4, 0, None, &[&gsub_lig(1, &[4], 40)])];
    let mut tables = base_tables(50, &cmap, &[]);
    tables.push((tags::GSUB, build_layout(&[(tags::PSTS, &[0])], &lookups, None)));
    let bytes_lig = build_sfnt(SFNT_TRUETYPE, tables);
    let font_lig = FontRef::from_data(&bytes_lig).unwrap();
    let plan_lig = ShapePlan::new(&font_lig, tags::SINH, None, Direction::Ltr, &[], &[]).unwrap();
    plan_lig.shape(&font_lig, "\u{0D9A}\u{0DDA}", &[], &mut buf).unwrap();
    assert_eq!(shape_gids(&buf), vec![3, 40]);
    assert_eq!(shape_clusters(&buf), vec![0, 0]);
}

#[test]
fn p1_3_indic_base_selection_kannada_telugu_vs_devanagari() {
    // Kannada: ka=1, virama=2, blwf_v2(2+1->20), blwf_v1(1+2->21)
    // Telugu: ka=3, virama=4, blwf_v2(4+3->22)
    // Devanagari: ka=5, ta=6, virama=7
    let cmap = [
        ('\u{0C95}', 1), ('\u{0CCD}', 2),
        ('\u{0C15}', 3), ('\u{0C4D}', 4),
        ('\u{0915}', 5), ('\u{0924}', 6), ('\u{094D}', 7),
    ];
    let lookups_v2 = vec![
        build_lookup(4, 0, None, &[&gsub_lig(2, &[1], 20)]),
        build_lookup(4, 0, None, &[&gsub_lig(4, &[3], 22)]),
    ];
    let mut t2 = base_tables(32, &cmap, &[]);
    t2.push((tags::GSUB, build_layout(&[(tags::BLWF, &[0, 1])], &lookups_v2, None)));
    let b2 = build_sfnt(SFNT_TRUETYPE, t2);
    let f2 = FontRef::from_data(&b2).unwrap();
    let mut buf = ShapeBuffer::new();

    let knd2 = ShapePlan::new(&f2, tags::KND2, None, Direction::Ltr, &[], &[]).unwrap();
    knd2.shape(&f2, "\u{0C95}\u{0CCD}\u{0C95}", &[], &mut buf).unwrap();
    assert_eq!(shape_gids(&buf), vec![1, 20]);
    assert_eq!(buf.mask(0).unwrap() & (glyph_mask::HALF | glyph_mask::BLWF), 0);
    assert_ne!(buf.mask(1).unwrap() & glyph_mask::BLWF, 0);

    let tel2 = ShapePlan::new(&f2, tags::TEL2, None, Direction::Ltr, &[], &[]).unwrap();
    tel2.shape(&f2, "\u{0C15}\u{0C4D}\u{0C15}", &[], &mut buf).unwrap();
    assert_eq!(shape_gids(&buf), vec![3, 22]);
    assert_ne!(buf.mask(1).unwrap() & glyph_mask::BLWF, 0);

    // Kannada v1 (knda) swaps post-base virama+ka -> ka+virama before blwf.
    let lookups_v1 = vec![build_lookup(4, 0, None, &[&gsub_lig(1, &[2], 21)])];
    let mut t1 = base_tables(32, &cmap, &[]);
    t1.push((tags::GSUB, build_layout(&[(tags::BLWF, &[0])], &lookups_v1, None)));
    let b1 = build_sfnt(SFNT_TRUETYPE, t1);
    let f1 = FontRef::from_data(&b1).unwrap();
    let knda = ShapePlan::new(&f1, tags::KNDA, None, Direction::Ltr, &[], &[]).unwrap();
    knda.shape(&f1, "\u{0C95}\u{0CCD}\u{0C95}", &[], &mut buf).unwrap();
    assert_eq!(shape_gids(&buf), vec![1, 21]);

    // Devanagari क्त keeps last consonant ta as base; ka+virama get HALF.
    let dev2 = ShapePlan::new(&f2, tags::DEV2, None, Direction::Ltr, &[], &[]).unwrap();
    dev2.shape(&f2, "\u{0915}\u{094D}\u{0924}", &[], &mut buf).unwrap();
    assert_ne!(buf.mask(0).unwrap() & glyph_mask::HALF, 0);
    assert_eq!(buf.mask(2).unwrap() & glyph_mask::HALF, 0);

    // Trailing virama + ZWJ retains ka as base and strips unmapped ZWJ.
    dev2.shape(&f2, "\u{0915}\u{094D}\u{200D}", &[], &mut buf).unwrap();
    assert_eq!(shape_gids(&buf), vec![5, 7]);
}

#[test]
fn p1_4_zwj_zwnj_hidden_and_zero_advance() {
    let cmap_unmapped = [('\u{0628}', 1), ('f', 2), ('i', 3)];
    let lookups = vec![
        build_lookup(1, 0, None, &[&gsub_single2(&[1], &[10])]), // 0: isol
        build_lookup(1, 0, None, &[&gsub_single2(&[1], &[11])]), // 1: init
        build_lookup(1, 0, None, &[&gsub_single2(&[1], &[12])]), // 2: fina
        build_lookup(4, 0, None, &[&gsub_lig(2, &[3], 30)]),     // 3: fi liga
    ];
    let feats: &[(Tag, &[u16])] = &[
        (tags::ISOL, &[0]), (tags::INIT, &[1]), (tags::FINA, &[2]), (tags::LIGA, &[3]),
    ];
    let mut t = base_tables(32, &cmap_unmapped, &[]);
    t.push((tags::GSUB, build_layout(feats, &lookups, None)));
    let bytes = build_sfnt(SFNT_TRUETYPE, t);
    let font = FontRef::from_data(&bytes).unwrap();
    let arab = ShapePlan::new(&font, tags::ARAB, None, Direction::Ltr, &[], &[]).unwrap();
    let mut buf = ShapeBuffer::new();

    arab.shape(&font, "\u{0628}\u{200D}\u{0628}", &[], &mut buf).unwrap();
    assert_eq!(shape_gids(&buf), vec![11, 12]);
    assert_eq!(buf.masks(), &[glyph_mask::INIT, glyph_mask::FINA]);

    arab.shape(&font, "\u{0628}\u{200C}\u{0628}", &[], &mut buf).unwrap();
    assert_eq!(shape_gids(&buf), vec![10, 10]);

    let latn = ShapePlan::new(&font, tags::LATN, None, Direction::Ltr, &[], &[]).unwrap();
    latn.shape(&font, "f\u{200C}i", &[], &mut buf).unwrap();
    assert_eq!(shape_gids(&buf), vec![2, 3]);

    // When ZWNJ is explicitly mapped with a bogus 500-unit advance, its advance is zeroed.
    let cmap_mapped = [('\u{0628}', 1), ('\u{200C}', 8)];
    let mut tm = base_tables(16, &cmap_mapped, &[]);
    tm.push((tags::GSUB, build_layout(&[(tags::ISOL, &[0])], &lookups[..1], None)));
    let bm = build_sfnt(SFNT_TRUETYPE, tm);
    let fm = FontRef::from_data(&bm).unwrap();
    let arab_m = ShapePlan::new(&fm, tags::ARAB, None, Direction::Ltr, &[], &[]).unwrap();
    arab_m.shape(&fm, "\u{0628}\u{200C}\u{0628}", &[], &mut buf).unwrap();
    assert_eq!(shape_gids(&buf), vec![10, 8, 10]);
    assert_eq!(buf.glyphs()[1].x_advance, 0.0);
    assert_eq!(buf.glyphs()[1].y_advance, 0.0);
}

#[test]
fn p2_1_hebrew_long_mark_run_stable_counting_sort() {
    // MCC: shin_dot(05C1)=10, dagesh(05BC)=12, patah(05B7)=20, sheva(05B0)=22, meteg(05BD)=25,
    //      tipeha(0596)=220, munah(05A3)=220 (same MCC to test stability).
    let cmap = [
        ('\u{05D1}', 1), ('\u{05C1}', 2), ('\u{05BC}', 3), ('\u{05B7}', 4),
        ('\u{05B0}', 5), ('\u{05BD}', 6), ('\u{0596}', 7), ('\u{05A3}', 8),
    ];
    let bytes = build_sfnt(SFNT_TRUETYPE, base_tables(16, &cmap, &[]));
    let font = FontRef::from_data(&bytes).unwrap();
    let plan = ShapePlan::new(&font, tags::HEBR, None, Direction::Ltr, &[], &[]).unwrap();
    let mut buf = ShapeBuffer::new();

    let mut text = String::from('\u{05D1}');
    for _ in 0..8 {
        for ch in ['\u{0596}', '\u{05A3}', '\u{05BD}', '\u{05B0}', '\u{05B7}', '\u{05BC}', '\u{05C1}'] {
            text.push(ch);
        }
    }
    plan.shape(&font, &text, &[], &mut buf).unwrap();
    let mut expected = vec![1u16];
    for gid in [2u16, 3, 4, 5, 6] {
        expected.extend(std::iter::repeat_n(gid, 8));
    }
    // Equal-MCC marks (tipeha=7, munah=8, both 220) preserve input alternating order.
    for _ in 0..8 {
        expected.push(7);
        expected.push(8);
    }
    assert_eq!(shape_gids(&buf), expected);
}

#[test]
fn p2_2_and_p2_3_cbdt_pixel_length_and_inverted_strike_range() {
    let mk_sub1 = |img_fmt: u16, off: u32, len: u32| {
        let mut s = Vec::new();
        pu16(&mut s, 1); pu16(&mut s, img_fmt); pu32(&mut s, off);
        pu32(&mut s, 0); pu32(&mut s, len);
        s
    };
    let mut ebdt = Vec::new();
    pu16(&mut ebdt, 2); pu16(&mut ebdt, 0);
    // Format 6 (ByteAligned): 2x2 @ 1bpp needs 2 bytes; only 1 supplied -> Err.
    let o_short6 = ebdt.len() as u32;
    ebdt.extend_from_slice(&[2, 2, 0, 2, 3, 0, 0, 4, 0xEE]);
    let l_short6 = ebdt.len() as u32 - o_short6;
    // Format 2 (BitAligned): 5x2 @ 1bpp needs ceil(10/8) = 2 bytes; only 1 supplied -> Err.
    let o_short2 = ebdt.len() as u32;
    ebdt.extend_from_slice(&[2, 5, 0, 2, 6, 0xFF]);
    let l_short2 = ebdt.len() as u32 - o_short2;
    // Format 2 (BitAligned): 5x2 @ 1bpp with 2 bytes -> Ok.
    let o_ok2 = ebdt.len() as u32;
    ebdt.extend_from_slice(&[2, 5, 0, 2, 6, 0xFF, 0x03]);
    let l_ok2 = ebdt.len() as u32 - o_ok2;

    let e6 = build_eblc(2, 1, 1, 1, mk_sub1(6, o_short6, l_short6));
    let s6 = EmbeddedBitmaps::parse_embedded(&e6, &ebdt).unwrap().strike(0).unwrap().unwrap();
    assert_eq!(s6.glyph(GlyphId(1)), Err(FontError::InvalidTable(tags::EBDT)));

    let e2 = build_eblc(2, 1, 1, 1, mk_sub1(2, o_short2, l_short2));
    let s2 = EmbeddedBitmaps::parse_embedded(&e2, &ebdt).unwrap().strike(0).unwrap().unwrap();
    assert_eq!(s2.glyph(GlyphId(1)), Err(FontError::InvalidTable(tags::EBDT)));

    let e2_ok = build_eblc(2, 1, 1, 1, mk_sub1(2, o_ok2, l_ok2));
    let s2_ok = EmbeddedBitmaps::parse_embedded(&e2_ok, &ebdt).unwrap().strike(0).unwrap().unwrap();
    assert_eq!(s2_ok.glyph(GlyphId(1)).unwrap().unwrap().data, &[0xFF, 0x03]);

    // bit_depth == 0 rejected for non-PNG bitmap format.
    let e_zero = build_eblc(2, 0, 1, 1, mk_sub1(2, o_ok2, l_ok2));
    let s_zero = EmbeddedBitmaps::parse_embedded(&e_zero, &ebdt).unwrap().strike(0).unwrap().unwrap();
    assert_eq!(s_zero.glyph(GlyphId(1)), Err(FontError::InvalidTable(tags::EBDT)));

    // P2-3: inverted start_glyph_id > end_glyph_id rejected in strike().
    let inv = build_eblc(3, 32, 10, 5, mk_sub1(17, 4, 0));
    let cbdt = [0, 3, 0, 0];
    let color = EmbeddedBitmaps::parse_color(&inv, &cbdt).unwrap();
    assert_eq!(color.strike(0).unwrap_err(), FontError::InvalidTable(tags::CBLC));
    assert!(color.best_strike(12).is_none());
}

#[test]
fn p2_4_stat_exact_fixed_match_beats_adjacent_tolerance() {
    let mut axes = Vec::new();
    axes.extend_from_slice(&tags::WGHT.to_bytes()); pu16(&mut axes, 256); pu16(&mut axes, 0);
    axes.extend_from_slice(&tags::ITAL.to_bytes()); pu16(&mut axes, 257); pu16(&mut axes, 1);

    let av1 = |axis: u16, name: u16, raw: i32| {
        let mut o = Vec::new();
        pu16(&mut o, 1); pu16(&mut o, axis); pu16(&mut o, 0); pu16(&mut o, name); pi32(&mut o, raw);
        o
    };
    let mut av2_ital = Vec::new();
    pu16(&mut av2_ital, 2); pu16(&mut av2_ital, 1); pu16(&mut av2_ital, 0); pu16(&mut av2_ital, 320);
    pi32(&mut av2_ital, 65536); pi32(&mut av2_ital, 0); pi32(&mut av2_ital, 65536);

    let subs = [
        av1(0, 310, 700 * 65536 - 1), // adjacent -1 unit listed BEFORE exact
        av1(0, 300, 700 * 65536),     // exact 700.0
        av1(0, 311, 400 * 65536 + 1), // +1 unit only (fallback)
        av1(0, 312, 500 * 65536 - 2), // -2 units (out of tolerance)
        av1(1, 319, 65535),           // adjacent -1 unit on ital listed BEFORE exact Format2 nominal
        av2_ital,                     // exact 1.0 nominal
    ];
    let mut av_arr = Vec::new();
    let mut off = subs.len() * 2;
    for s in &subs {
        pu16(&mut av_arr, off as u16);
        off += s.len();
    }
    for s in &subs {
        av_arr.extend_from_slice(s);
    }
    let mut data = Vec::new();
    pu16(&mut data, 1); pu16(&mut data, 2);
    pu16(&mut data, 8); pu16(&mut data, 2); pu32(&mut data, 20);
    pu16(&mut data, subs.len() as u16); pu32(&mut data, (20 + axes.len()) as u32);
    pu16(&mut data, 2);
    data.extend_from_slice(&axes);
    data.extend_from_slice(&av_arr);

    let stat = Stat::parse(&data).unwrap();
    assert_eq!(stat.match_axis_value(tags::WGHT, 700.0).unwrap().value_name_id(), 300);
    assert_eq!(stat.match_axis_value(tags::WGHT, 400.0).unwrap().value_name_id(), 311);
    assert_eq!(stat.match_axis_value(tags::WGHT, 500.0), None);
    assert_eq!(stat.match_axis_value(tags::ITAL, 1.0).unwrap().value_name_id(), 320);
}

#[test]
fn p4_canonical_compose_and_default_ignorables() {
    let mut buf = ShapeBuffer::new();

    // Missing combining mark U+0301 composes with 'e' -> 'é' (both adjacent and past ccc 220).
    let missing_mark = build_sfnt(
        SFNT_TRUETYPE,
        base_tables(8, &[('e', 1), ('é', 2), ('\u{0323}', 3)], &[]),
    );
    let f_miss = FontRef::from_data(&missing_mark).unwrap();
    let plan = ShapePlan::new(&f_miss, tags::LATN, None, Direction::Ltr, &[], &[]).unwrap();
    plan.shape(&f_miss, "e\u{0301}", &[], &mut buf).unwrap();
    assert_eq!(shape_gids(&buf), vec![2]);
    assert_eq!(buf.glyphs()[0].cluster, 0);
    // Composing 'e' (0) + U+0301 (3) across U+0323 (1) merges 0..=3 to 0 under MonotoneCharacters
    // (matching HarfRust `normalize.rs` `merge_out_clusters`), while `Characters` keeps [0, 1].
    plan.shape(&f_miss, "e\u{0323}\u{0301}", &[], &mut buf).unwrap();
    assert_eq!(shape_gids(&buf), vec![2, 3]);
    assert_eq!(buf.glyphs().iter().map(|g| g.cluster).collect::<Vec<_>>(), vec![0, 0]);
    let sdata = ShaperData::new(&f_miss);
    let mut ub = UnicodeBuffer::new();
    ub.set_script(tags::LATN);
    ub.set_cluster_level(BufferClusterLevel::Characters);
    ub.push_str("e\u{0323}\u{0301}");
    let gb = sdata.shaper(&f_miss).build().shape(ub, ShapeOptions::new());
    assert_eq!(gb.glyph_infos().iter().map(|i| i.glyph_id).collect::<Vec<_>>(), vec![2, 3]);
    assert_eq!(gb.glyph_infos().iter().map(|i| i.cluster).collect::<Vec<_>>(), vec![0, 1]);

    // Mark sorting merges only the moved [j..=i] interval (leaving untouched U+0327 at cluster 1),
    // and leading ZWJ + extended pictograph stays grouped under MonotoneGraphemes forced RTL.
    let sm = build_sfnt(
        SFNT_TRUETYPE,
        base_tables(8, &[('q', 1), ('\u{0327}', 2), ('\u{0301}', 3), ('\u{0323}', 4), (' ', 5), ('A', 6)], &[]),
    );
    let f_sm = FontRef::from_data(&sm).unwrap();
    let p_sm = ShapePlan::new(&f_sm, tags::LATN, None, Direction::Ltr, &[], &[]).unwrap();
    p_sm.shape(&f_sm, "q\u{0327}\u{0301}\u{0323}", &[], &mut buf).unwrap();
    assert_eq!(shape_gids(&buf), vec![1, 2, 4, 3]);
    assert_eq!(shape_clusters(&buf), vec![0, 1, 3, 3]);
    let mut ub_z = UnicodeBuffer::new();
    ub_z.set_script(tags::LATN);
    ub_z.set_direction(Direction::RightToLeft);
    ub_z.push_str("\u{200D}\u{1F44D}A");
    let gb_z = ShaperData::new(&f_sm).shaper(&f_sm).build().shape(ub_z, ShapeOptions::new());
    assert_eq!(gb_z.glyph_infos().iter().map(|i| i.cluster).collect::<Vec<_>>(), vec![7, 0, 0]);

    // When U+0301 and 'é' are both mapped in cmap, canonical normalization composes 'e' + U+0301
    // -> 'é' (matching HarfRust ComposedDiacritics); without 'é' in cmap, both stay separate.
    let present_mark = build_sfnt(
        SFNT_TRUETYPE,
        base_tables(8, &[('e', 1), ('é', 2), ('\u{0301}', 4)], &[]),
    );
    let f_pres = FontRef::from_data(&present_mark).unwrap();
    let plan_p = ShapePlan::new(&f_pres, tags::LATN, None, Direction::Ltr, &[], &[]).unwrap();
    plan_p.shape(&f_pres, "e\u{0301}", &[], &mut buf).unwrap();
    assert_eq!(shape_gids(&buf), vec![2]);
    let no_comp = build_sfnt(SFNT_TRUETYPE, base_tables(8, &[('e', 1), ('\u{0301}', 4)], &[]));
    let f_nc = FontRef::from_data(&no_comp).unwrap();
    let plan_nc = ShapePlan::new(&f_nc, tags::LATN, None, Direction::Ltr, &[], &[]).unwrap();
    plan_nc.shape(&f_nc, "e\u{0301}", &[], &mut buf).unwrap();
    assert_eq!(shape_gids(&buf), vec![1, 4]);

    // Default-ignorables: unmapped dropped (no .notdef box/advance); mapped kept with zero advance.
    let ign = build_sfnt(
        SFNT_TRUETYPE,
        base_tables(12, &[('a', 1), ('b', 2), ('\u{00AD}', 9)], &[]),
    );
    let f_ign = FontRef::from_data(&ign).unwrap();
    let plan_i = ShapePlan::new(&f_ign, tags::LATN, None, Direction::Ltr, &[], &[]).unwrap();
    plan_i.shape(&f_ign, "a\u{200E}\u{2060}b", &[], &mut buf).unwrap();
    assert_eq!(shape_gids(&buf), vec![1, 2]);
    plan_i.shape(&f_ign, "a\u{00AD}b", &[], &mut buf).unwrap();
    assert_eq!(shape_gids(&buf), vec![1, 9, 2]);
    assert_eq!(buf.glyphs()[1].x_advance, 0.0);
    assert_eq!(buf.glyphs()[1].y_advance, 0.0);
}

#[test]
fn p4_script_v2_to_v1_fallback_and_bidi_isolates() {
    let build_gsub = |scripts: &[(Tag, u16)], outputs: &[u16]| {
        let mut sl = Vec::new();
        pu16(&mut sl, scripts.len() as u16);
        let mut s_off = 2 + scripts.len() * 6;
        for &(tag, _) in scripts {
            sl.extend_from_slice(&tag.to_bytes());
            pu16(&mut sl, s_off as u16);
            s_off += 12;
        }
        for &(_, fi) in scripts {
            for v in [4u16, 0, 0, 0xFFFF, 1, fi] {
                pu16(&mut sl, v);
            }
        }
        let mut fl = Vec::new();
        pu16(&mut fl, outputs.len() as u16);
        let mut f_off = 2 + outputs.len() * 6;
        for _ in outputs {
            fl.extend_from_slice(&tags::CCMP.to_bytes());
            pu16(&mut fl, f_off as u16);
            f_off += 6;
        }
        for i in 0..outputs.len() {
            for v in [0u16, 1, i as u16] {
                pu16(&mut fl, v);
            }
        }
        let lookups: Vec<Vec<u8>> = outputs
            .iter()
            .map(|&to| build_lookup(1, 0, None, &[&gsub_single2(&[1], &[to])]))
            .collect();
        let mut ll = Vec::new();
        pu16(&mut ll, lookups.len() as u16);
        let mut l_off = 2 + lookups.len() * 2;
        for l in &lookups {
            pu16(&mut ll, l_off as u16);
            l_off += l.len();
        }
        for l in &lookups {
            ll.extend_from_slice(l);
        }
        let mut out = Vec::new();
        for v in [
            1u16,
            0,
            10,
            (10 + sl.len()) as u16,
            (10 + sl.len() + fl.len()) as u16,
        ] {
            pu16(&mut out, v);
        }
        out.extend_from_slice(&sl);
        out.extend_from_slice(&fl);
        out.extend_from_slice(&ll);
        out
    };
    let make_font = |scripts: &[(Tag, u16)]| {
        let mut t = base_tables(40, &[('\u{0915}', 1)], &[]);
        t.push((tags::GSUB, build_gsub(scripts, &[10, 20, 30])));
        build_sfnt(SFNT_TRUETYPE, t)
    };
    let mut buf = ShapeBuffer::new();

    // Prefers dev2 over deva and DFLT.
    let b_v2 = make_font(&[(tags::DFLT, 2), (tags::DEV2, 0), (tags::DEVA, 1)]);
    let f_v2 = FontRef::from_data(&b_v2).unwrap();
    let p_v2 = ShapePlan::new(&f_v2, tags::DEV2, None, Direction::Ltr, &[], &[]).unwrap();
    assert_eq!(p_v2.script(), tags::DEV2);
    assert_eq!(p_v2.complex_shaper(), ComplexShaper::Indic { script: IndicScript::Devanagari, is_v2: true });
    p_v2.shape(&f_v2, "\u{0915}", &[], &mut buf).unwrap();
    assert_eq!(shape_gids(&buf), vec![10]);

    // Falls back dev2 -> deva before DFLT and switches complex shaper to is_v2 = false.
    let b_v1 = make_font(&[(tags::DFLT, 2), (tags::DEVA, 1)]);
    let f_v1 = FontRef::from_data(&b_v1).unwrap();
    let p_v1 = ShapePlan::new(&f_v1, tags::DEV2, None, Direction::Ltr, &[], &[]).unwrap();
    assert_eq!(p_v1.script(), tags::DEVA);
    assert_eq!(p_v1.complex_shaper(), ComplexShaper::Indic { script: IndicScript::Devanagari, is_v2: false });
    p_v1.shape(&f_v1, "\u{0915}", &[], &mut buf).unwrap();
    assert_eq!(shape_gids(&buf), vec![20]);

    // Falls back to DFLT when neither dev2 nor deva exists.
    let b_df = make_font(&[(tags::DFLT, 2)]);
    let f_df = FontRef::from_data(&b_df).unwrap();
    let p_df = ShapePlan::new(&f_df, tags::DEV2, None, Direction::Ltr, &[], &[]).unwrap();
    assert_eq!(p_df.script(), tags::DEV2);
    p_df.shape(&f_df, "\u{0915}", &[], &mut buf).unwrap();
    assert_eq!(shape_gids(&buf), vec![30]);

    // UAX #9 P2 isolate skipping and paragraph-boundary termination.
    assert_eq!(guess_script_direction("\u{2066}\u{0627}\u{2069}hello").1, Direction::Ltr);
    assert_eq!(guess_script_direction("\u{2066}hello\u{2069}\u{0627}").1, Direction::Rtl);
    assert_eq!(guess_script_direction("\u{2068}\u{2067}\u{0627}\u{2069}x\u{2069}").1, Direction::Ltr);
    for sep in ["\n", "\r", "\u{0085}", "\u{2029}"] {
        let s = format!("123{sep}\u{0627}");
        assert_eq!(guess_script_direction(&s).1, Direction::Ltr, "sep={sep:?}");
    }
}

#[test]
fn p4_cmap_formats_10_13_symbol_and_macroman() {
    let wrap = |plat: u16, enc: u16, sub: &[u8]| {
        let mut out = Vec::with_capacity(12 + sub.len());
        for v in [0u16, 1, plat, enc] {
            pu16(&mut out, v);
        }
        pu32(&mut out, 12);
        out.extend_from_slice(sub);
        out
    };

    // Format 10 trimmed array.
    let mut f10 = Vec::new();
    pu16(&mut f10, 10);
    pu16(&mut f10, 0);
    pu32(&mut f10, 24);
    pu32(&mut f10, 0);
    pu32(&mut f10, 0x1F600);
    pu32(&mut f10, 2);
    pu16(&mut f10, 77);
    pu16(&mut f10, 88);
    let w10 = wrap(3, 10, &f10);
    let c10 = Cmap::parse(&w10).unwrap();
    assert_eq!(c10.map_codepoint(0x1F5FF), None);
    assert_eq!(c10.map_codepoint(0x1F600), Some(GlyphId(77)));
    assert_eq!(c10.map_codepoint(0x1F601), Some(GlyphId(88)));
    assert_eq!(c10.map_codepoint(0x1F602), None);

    // Format 13 many-to-one range.
    let mut f13 = Vec::new();
    pu16(&mut f13, 13);
    pu16(&mut f13, 0);
    pu32(&mut f13, 28);
    pu32(&mut f13, 0);
    pu32(&mut f13, 1);
    pu32(&mut f13, 0x20000);
    pu32(&mut f13, 0x20005);
    pu32(&mut f13, 55);
    let w13 = wrap(0, 4, &f13);
    let c13 = Cmap::parse(&w13).unwrap();
    assert_eq!(c13.map_codepoint(0x1FFFF), None);
    assert_eq!(c13.map_codepoint(0x20000), Some(GlyphId(55)));
    assert_eq!(c13.map_codepoint(0x20003), Some(GlyphId(55)));
    assert_eq!(c13.map_codepoint(0x20005), Some(GlyphId(55)));
    assert_eq!(c13.map_codepoint(0x20006), None);

    // Windows symbol (3, 0): 0x0041 falls back to 0xF041 -> gid 42.
    let mut f4 = Vec::new();
    for v in [
        4u16, 32, 0, 4, 4, 1, 0, 0xF041, 0xFFFF, 0, 0xF041, 0xFFFF,
        42u16.wrapping_sub(0xF041), 1, 0, 0,
    ] {
        pu16(&mut f4, v);
    }
    let wsym = wrap(3, 0, &f4);
    let csym = Cmap::parse(&wsym).unwrap();
    assert_eq!(csym.map('A'), Some(GlyphId(42)));
    assert_eq!(csym.map('\u{F041}'), Some(GlyphId(42)));
    assert_eq!(csym.map('B'), None);

    // MacRoman (1, 0): Unicode 'é' -> 0x8E, '€' -> 0xDB; unmapped C1 control returns None.
    let mut f0 = vec![0u8; 262];
    f0[2..4].copy_from_slice(&262u16.to_be_bytes());
    f0[6 + 0x8E] = 15;
    f0[6 + 0xDB] = 16;
    let wmac = wrap(1, 0, &f0);
    let cmac = Cmap::parse(&wmac).unwrap();
    assert_eq!(cmac.map('é'), Some(GlyphId(15)));
    assert_eq!(cmac.map('€'), Some(GlyphId(16)));
    assert_eq!(cmac.map('\u{0080}'), None);
}

fn build_script_layout(script: Tag, features: &[(Tag, &[u16])], lookups: &[Vec<u8>]) -> Vec<u8> {
    let mut data = build_layout(features, lookups, None);
    data[12..16].copy_from_slice(&script.to_bytes());
    data
}

fn build_aliased_gsub(
    script: Tag,
    req_idx: u16,
    lang_feats: &[u16],
    features: &[(Tag, usize)],
    tables: &[&[u16]],
    lookup_count: u16,
) -> Vec<u8> {
    let mut sl = Vec::new();
    pu16(&mut sl, 1);
    sl.extend_from_slice(&script.to_bytes());
    for v in [8u16, 4, 0, 0, req_idx, lang_feats.len() as u16] {
        pu16(&mut sl, v);
    }
    for &fi in lang_feats {
        pu16(&mut sl, fi);
    }
    let mut fl = Vec::new();
    pu16(&mut fl, features.len() as u16);
    let mut t_off = 2 + features.len() * 6;
    let mut table_offs = Vec::with_capacity(tables.len());
    for t in tables {
        table_offs.push(u16::try_from(t_off).unwrap());
        t_off += 4 + t.len() * 2;
    }
    for &(tag, tid) in features {
        fl.extend_from_slice(&tag.to_bytes());
        pu16(&mut fl, table_offs[tid]);
    }
    for t in tables {
        pu16(&mut fl, 0);
        pu16(&mut fl, t.len() as u16);
        for &li in *t {
            pu16(&mut fl, li);
        }
    }
    let mut ll = Vec::new();
    pu16(&mut ll, lookup_count);
    for _ in 0..lookup_count {
        pu16(&mut ll, 0);
    }
    let feat_off = u16::try_from(10 + sl.len()).unwrap();
    let lookup_off = u16::try_from(10 + sl.len() + fl.len()).unwrap();
    let mut out = Vec::with_capacity(10 + sl.len() + fl.len() + ll.len());
    for v in [1u16, 0, 10, feat_off, lookup_off] {
        pu16(&mut out, v);
    }
    out.extend_from_slice(&sl);
    out.extend_from_slice(&fl);
    out.extend_from_slice(&ll);
    out
}

#[test]
fn complex_staged_lookups_repeated_and_aliased_features_bounded() {
    let plan_for = |gsub: Vec<u8>| {
        let mut t = base_tables(16, &[('\u{0915}', 1)], &[]);
        t.push((tags::GSUB, gsub));
        let bytes = build_sfnt(SFNT_TRUETYPE, t);
        let font = FontRef::from_data(&bytes).unwrap();
        let plan = ShapePlan::new(&font, tags::DEV2, None, Direction::Ltr, &[], &[]).unwrap();
        assert_eq!(
            plan.complex_shaper(),
            ComplexShaper::Indic {
                script: IndicScript::Devanagari,
                is_v2: true,
            }
        );
        plan
    };

    // Stack bitset (<= 1024 features): `req_idx` keeps non-default `ss01`, duplicates and
    // out-of-range lookup indices are filtered.
    let mut lang_stack = vec![0u16; 4000];
    lang_stack.extend(std::iter::repeat_n(1u16, 2000));
    let p_stack = plan_for(build_aliased_gsub(
        tags::DEV2,
        0,
        &lang_stack,
        &[(Tag::new(*b"ss01"), 0), (tags::CCMP, 1)],
        &[&[0, 99, 0], &[1, 100]],
        2,
    ));
    assert_eq!(p_stack.gsub_lookup_count(), 2);

    // Heap bitset (> 1024 features) with 1,199 aliased `ccmp` records (613,888 > 262,144 links):
    // triggers periodic deduplication and stops at the link cap before reaching feature 1,199.
    let mut shared: Vec<u16> = Vec::with_capacity(512);
    for i in 0..512usize {
        shared.push(if i % 2 == 0 { 0 } else { 999 });
    }
    let mut feats_cap = vec![(tags::CCMP, 0usize); 1199];
    feats_cap.push((tags::LIGA, 1));
    let mut lang_cap: Vec<u16> = (0..1200u16).collect();
    lang_cap.extend(std::iter::repeat_n(0u16, 1000));
    let p_cap = plan_for(build_aliased_gsub(
        tags::DEV2,
        0,
        &lang_cap,
        &feats_cap,
        &[shared.as_slice(), &[1]],
        2,
    ));
    assert_eq!(p_cap.gsub_lookup_count(), 1);

    // Heap bitset (> 1024 features) below the cap: feature index 1024 is visited and deduplicated,
    // and non-default `req_idx = 0` is retained even when repeated in `lang_feats`.
    let mut feats_heap = vec![(Tag::new(*b"ss02"), 0usize); 1024];
    feats_heap.push((tags::CCMP, 1));
    let mut lang_heap: Vec<u16> = (0..1025u16).collect();
    lang_heap.extend([0, 1024, 1024]);
    let p_heap = plan_for(build_aliased_gsub(
        tags::DEV2,
        0,
        &lang_heap,
        &feats_heap,
        &[&[0], &[1]],
        2,
    ));
    assert_eq!(p_heap.gsub_lookup_count(), 2);

    // Many single-lookup features grow `out` geometrically past `STAGED_MIN_CAP` (64).
    let (sf, sl) = (vec![(tags::CCMP, 0usize); 200], (0..200u16).collect::<Vec<_>>());
    let p_single = plan_for(build_aliased_gsub(tags::DEV2, 0xFFFF, &sl, &sf, &[&[0]], 1));
    assert_eq!(p_single.gsub_lookup_count(), 1);
}

#[test]
fn use_post_gsub_large_vpre_reordering_matches_reference_in_linear_time() {
    // Javanese ka=1, ta=2, taling=3 (VPre), dirga_mure=4 (VPre), pangkon=5 (H), tarung=6 (VPst),
    // Lepcha VMPre U+1C34=7, U+1C35=8, Balinese FAbv U+1B03=9.
    let cmap = [
        ('\u{A98F}', 1),
        ('\u{A9A0}', 2),
        ('\u{A9BA}', 3),
        ('\u{A9BB}', 4),
        ('\u{A9C0}', 5),
        ('\u{A9B4}', 6),
        ('\u{1C34}', 7),
        ('\u{1C35}', 8),
        ('\u{1B03}', 9),
    ];
    let expanded: Vec<u16> = (100..300u16).collect();
    // Ligating `3 + 4 -> 10` sets `lig_id != 0`, so `10 -> 100..300` keeps `lig_comp == 0` on all
    // 200 expanded VPres. Expanding unligated `7` and `8` gives `lig_comp = 1` on `41` and `51`.
    let lookups = vec![
        build_lookup(4, 0, None, &[&gsub_lig(3, &[4], 10)]),
        build_lookup(2, 0, None, &[&gsub_multiple(10, &expanded)]),
        build_lookup(2, 0, None, &[&gsub_multiple(7, &[40, 41])]),
        build_lookup(2, 0, None, &[&gsub_multiple(8, &[50, 51])]),
    ];
    let mut tables = base_tables(320, &cmap, &[]);
    tables.push((
        tags::GSUB,
        build_script_layout(tags::JAVA, &[(tags::CCMP, &[0, 1, 2, 3])], &lookups),
    ));
    let bytes = build_sfnt(SFNT_TRUETYPE, tables);
    let font = FontRef::from_data(&bytes).unwrap();
    let plan = ShapePlan::new(&font, tags::JAVA, None, Direction::Ltr, &[], &[]).unwrap();
    assert_eq!(plan.complex_shaper(), ComplexShaper::Use);

    let mut buf = ShapeBuffer::new();
    let text = "\u{A98F}\u{A9C0}\u{A9A0}\u{A9BA}\u{A9BB}\u{A9B4}\u{1C34}\u{1C35}\u{1B03}";
    plan.shape(&font, text, &[], &mut buf).unwrap();

    // Exact expected order: unligated halant `5` stops reordering; reversed `pre` glyphs move
    // before `2`, `lig_comp == 1` stays in place, `51` joins cluster `6`, and `9` stays at `24`.
    let mut expected_gids = vec![1u16, 5, 50, 40];
    expected_gids.extend((100..300u16).rev());
    expected_gids.extend([2, 6, 41, 51, 9]);
    let mut expected_clusters = vec![0u32, 3];
    expected_clusters.extend(std::iter::repeat_n(6u32, 206));
    expected_clusters.push(24);
    assert_eq!(shape_gids(&buf), expected_gids);
    assert_eq!(shape_clusters(&buf), expected_clusters);
}

#[test]
fn myanmar_and_indic_post_gsub_large_syllable_reordering_is_linear_and_exact() {
    let mut buf = ShapeBuffer::new();

    // Myanmar (`mym2`): ka=1, vblw=3, vpre=4, anusvara=5, mr=10.
    let myan_cmap = [
        ('\u{1000}', 1),
        ('\u{102F}', 3),
        ('\u{1031}', 4),
        ('\u{1036}', 5),
        ('\u{103C}', 10),
    ];
    let vpre_exp: Vec<u16> = (100..150u16).collect();
    let vblw_exp: Vec<u16> = (150..200u16).collect();
    let anus_exp: Vec<u16> = (200..220u16).collect();
    let myan_lookups = vec![
        build_lookup(2, 0, None, &[&gsub_multiple(4, &vpre_exp)]),
        build_lookup(2, 0, None, &[&gsub_multiple(3, &vblw_exp)]),
        build_lookup(2, 0, None, &[&gsub_multiple(5, &anus_exp)]),
    ];
    let mut myan_tables = base_tables(240, &myan_cmap, &[]);
    myan_tables.push((
        tags::GSUB,
        build_script_layout(tags::MYM2, &[(tags::CCMP, &[0, 1, 2])], &myan_lookups),
    ));
    let myan_bytes = build_sfnt(SFNT_TRUETYPE, myan_tables);
    let myan_font = FontRef::from_data(&myan_bytes).unwrap();
    let myan_plan =
        ShapePlan::new(&myan_font, tags::MYM2, None, Direction::Ltr, &[], &[]).unwrap();
    myan_plan
        .shape(&myan_font, "\u{1000}\u{103C}\u{1031}\u{102F}\u{1036}", &[], &mut buf)
        .unwrap();
    let mut myan_expected: Vec<u16> = (100..150u16).rev().collect();
    myan_expected.extend([10, 1]);
    myan_expected.extend(200..220u16);
    myan_expected.extend(150..200u16);
    assert_eq!(shape_gids(&buf), myan_expected);
    assert_eq!(shape_clusters(&buf), vec![0u32; 122]);

    // Already-sorted long Myanmar syllable (> 32 glyphs) must not merge clusters.
    myan_plan
        .shape(&myan_font, "\u{1000}\u{102F}", &[], &mut buf)
        .unwrap();
    let mut sorted_clusters = vec![0u32];
    sorted_clusters.extend(std::iter::repeat_n(3u32, 50));
    assert_eq!(shape_clusters(&buf), sorted_clusters);

    // Indic (`dev2`): ka=1, ta=2, halant=4, matra_i=5, matra_aa=6, zwnj=8, matra_u=9.
    let indic_cmap = [
        ('\u{0915}', 1),
        ('\u{0924}', 2),
        ('\u{094D}', 4),
        ('\u{093F}', 5),
        ('\u{093E}', 6),
        ('\u{200C}', 8),
        ('\u{0941}', 9),
    ];
    let indic_lookups = vec![
        build_lookup(2, 0, None, &[&gsub_multiple(5, &vpre_exp)]),
        build_lookup(2, 0, None, &[&gsub_multiple(1, &[20, 21])]),
    ];
    let mut indic_tables = base_tables(200, &indic_cmap, &[]);
    indic_tables.push((
        tags::GSUB,
        build_script_layout(tags::DEV2, &[(tags::CCMP, &[0, 1])], &indic_lookups),
    ));
    let indic_bytes = build_sfnt(SFNT_TRUETYPE, indic_tables);
    let indic_font = FontRef::from_data(&indic_bytes).unwrap();
    let indic_plan =
        ShapePlan::new(&indic_font, tags::DEV2, None, Direction::Ltr, &[], &[]).unwrap();

    // Post-GSUB `final_reorder_syllable` with `base > 32`, explicit halant, and trailing ZWNJ.
    indic_plan
        .shape(&indic_font, "\u{0915}\u{094D}\u{200C}\u{0924}\u{093F}", &[], &mut buf)
        .unwrap();
    let mut indic_expected = vec![20u16, 21, 4, 8];
    indic_expected.extend((100..150u16).rev());
    indic_expected.push(2);
    assert_eq!(shape_gids(&buf), indic_expected);
    // Only the reordered pre-base matras through the base merge (leaving `ka + virama + ZWNJ`
    // at their own byte offsets, matching HarfBuzz `final_reordering_syllable_indic`).
    let mut indic_clusters = vec![0u32, 0, 3, 6];
    indic_clusters.extend(std::iter::repeat_n(9u32, 51));
    assert_eq!(shape_clusters(&buf), indic_clusters);

    // Initial reordering counting sort (> 32 glyphs): unsorted merges, already-sorted preserves.
    let plain_bytes = build_sfnt(SFNT_TRUETYPE, base_tables(16, &indic_cmap, &[]));
    let plain_font = FontRef::from_data(&plain_bytes).unwrap();
    let plain_plan =
        ShapePlan::new(&plain_font, tags::DEV2, None, Direction::Ltr, &[], &[]).unwrap();
    let unsorted = format!(
        "\u{0924}{}{}{}",
        "\u{093E}".repeat(20),
        "\u{0941}".repeat(20),
        "\u{093F}".repeat(5),
    );
    plain_plan.shape(&plain_font, &unsorted, &[], &mut buf).unwrap();
    let mut init_expected = vec![5u16; 5];
    init_expected.push(2);
    init_expected.extend(std::iter::repeat_n(9u16, 20));
    init_expected.extend(std::iter::repeat_n(6u16, 20));
    assert_eq!(shape_gids(&buf), init_expected);
    assert_eq!(shape_clusters(&buf), vec![0u32; 46]);

    let sorted = format!("\u{0924}{}", "\u{093E}".repeat(40));
    plain_plan.shape(&plain_font, &sorted, &[], &mut buf).unwrap();
    assert_eq!(shape_clusters(&buf), (0..41u32).map(|i| i * 3).collect::<Vec<_>>());
}

#[test]
fn complex_staged_oob_kern_and_feature_subst_semantics() {
    // Out-of-bounds `GPOS` `kern` lookups must not suppress legacy `kern` fallback.
    let mut kern = Vec::new();
    for v in [0u16, 1, 0, 20, 0x0001, 1, 0, 0, 0, 1, 2] { pu16(&mut kern, v); }
    pi16(&mut kern, -40);
    let kern_adv = |lidxs: &[u16]| {
        let gpos = build_script_layout(tags::DEV2, &[(tags::KERN, lidxs)], &[build_lookup(2, 0, None, &[])]);
        let mut t = base_tables(4, &[('\u{0915}', 1), ('\u{0916}', 2)], &[0, 400, 300]);
        t.extend([(tags::GPOS, gpos), (tags::KERN, kern.clone())]);
        let bytes = build_sfnt(SFNT_TRUETYPE, t);
        let font = FontRef::from_data(&bytes).unwrap();
        let plan = ShapePlan::new(&font, tags::DEV2, None, Direction::Ltr, &[], &[]).unwrap();
        let mut buf = ShapeBuffer::new();
        plan.shape(&font, "\u{0915}\u{0916}", &[], &mut buf).unwrap();
        (plan.gpos_lookup_count(), buf.glyphs()[0].x_advance)
    };
    assert_eq!(kern_adv(&[99, 100]).0, 0);
    assert!(approx(kern_adv(&[99, 100]).1, 360.0));
    assert_eq!(kern_adv(&[99, 0]).0, 1);
    assert!(approx(kern_adv(&[99, 0]).1, 400.0));

    // Indexed `FeatureTableSubstitution` preserves first-match order on unsorted duplicates,
    // falls back to the base `FeatureList` when the first match is out-of-bounds, and leaves
    // unmatched features untouched.
    let mut fv = Vec::new();
    for v in [1u16, 0] { pu16(&mut fv, v); }
    for v in [1u32, 0, 16] { pu32(&mut fv, v); }
    for v in [1u16, 0, 4] { pu16(&mut fv, v); }
    for (fi, off) in [(1u16, 0xFFFFu32), (0, 36), (0, 42), (1, 30)] {
        pu16(&mut fv, fi);
        pu32(&mut fv, off);
    }
    for li in [4u16, 1, 2] {
        for v in [0u16, 1, li] { pu16(&mut fv, v); }
    }
    let lookups: Vec<Vec<u8>> = [(1, 10), (1, 11), (1, 12), (2, 20), (2, 21), (3, 30)]
        .into_iter()
        .map(|(a, b)| build_lookup(1, 0, None, &[&gsub_single2(&[a], &[b])]))
        .collect();
    let mut gsub = build_layout(&[(tags::CCMP, &[0]), (tags::LOCL, &[3]), (tags::CALT, &[5])], &lookups, Some(&fv));
    gsub[16..20].copy_from_slice(&tags::DEV2.to_bytes());
    let mut t = base_tables(32, &[('\u{0915}', 1), ('\u{0916}', 2), ('\u{0917}', 3)], &[]);
    t.push((tags::GSUB, gsub));
    let bytes = build_sfnt(SFNT_TRUETYPE, t);
    let font = FontRef::from_data(&bytes).unwrap();
    let plan = ShapePlan::new(&font, tags::DEV2, None, Direction::Ltr, &[], &[]).unwrap();
    let mut buf = ShapeBuffer::new();
    plan.shape(&font, "\u{0915}\u{0916}\u{0917}", &[], &mut buf).unwrap();
    assert_eq!(plan.gsub_lookup_count(), 3);
    assert_eq!(shape_gids(&buf), vec![11, 20, 30]);
}
