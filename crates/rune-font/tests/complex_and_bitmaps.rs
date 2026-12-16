mod common;

use common::{
    approx, base_tables, build_ivs, build_layout, build_lookup, build_sfnt, cov1, gsub_single2,
    pi16, pi32, pu16, pu32,
};
use rune_font::{
    AxisValue, AxisValuePair, BitmapDataFormat, BitmapMetrics, ComplexShaper, Direction,
    EmbeddedBitmaps, F2Dot14, Fixed, FontError, FontRef, GlyphId, IndicCategory, IndicScript,
    JOINING_TABLE_BYTES, JoiningType, MAX_SBIX_DUPE_DEPTH, Mvar, SFNT_TRUETYPE, Sbix, ShapeBuffer,
    ShapePlan, Stat, Svg, Tag, Vvar, axis_value_flags, compose_syllable, compute_joining_masks,
    decompose_syllable, glyph_mask, hebrew_combining_class, indic_category, is_hangul_syllable,
    joining_type, sbix_type, tags,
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

fn shape_gids(buf: &ShapeBuffer) -> Vec<u16> {
    buf.glyphs().iter().map(|g| g.gid.0).collect()
}

fn shape_clusters(buf: &ShapeBuffer) -> Vec<u32> {
    buf.glyphs().iter().map(|g| g.cluster).collect()
}

fn fixed(v: f32) -> i32 {
    (v * 65536.0) as i32
}

#[test]
fn arabic_joining_table_size_and_types() {
    assert!(JOINING_TABLE_BYTES < 1536, "table was {JOINING_TABLE_BYTES} bytes");
    assert_eq!(joining_type('\u{0621}'), JoiningType::NonJoining);
    assert_eq!(joining_type(' '), JoiningType::NonJoining);
    assert_eq!(joining_type('A'), JoiningType::NonJoining);
    assert_eq!(joining_type('\u{200C}'), JoiningType::NonJoining);
    assert_eq!(joining_type('\u{0627}'), JoiningType::RightJoining);
    assert_eq!(joining_type('\u{0631}'), JoiningType::RightJoining);
    assert_eq!(joining_type('\u{062F}'), JoiningType::RightJoining);
    assert_eq!(joining_type('\u{0710}'), JoiningType::RightJoining);
    assert_eq!(joining_type('\u{0715}'), JoiningType::RightJoining);
    assert_eq!(joining_type('\u{0628}'), JoiningType::DualJoining);
    assert_eq!(joining_type('\u{0644}'), JoiningType::DualJoining);
    assert_eq!(joining_type('\u{0645}'), JoiningType::DualJoining);
    assert_eq!(joining_type('\u{0647}'), JoiningType::DualJoining);
    assert_eq!(joining_type('\u{A872}'), JoiningType::LeftJoining);
    assert_eq!(joining_type('\u{10ACD}'), JoiningType::LeftJoining);
    assert_eq!(joining_type('\u{0640}'), JoiningType::JoinCausing);
    assert_eq!(joining_type('\u{200D}'), JoiningType::JoinCausing);
    assert_eq!(joining_type('\u{07FA}'), JoiningType::JoinCausing);
    assert_eq!(joining_type('\u{064E}'), JoiningType::Transparent);
    assert_eq!(joining_type('\u{0651}'), JoiningType::Transparent);
    assert_eq!(joining_type('\u{070F}'), JoiningType::Transparent);
}

#[test]
fn arabic_joining_masks_words_joiners_marks_and_syriac() {
    let masks_of = |s: &str, syriac: bool| {
        let chars: Vec<char> = s.chars().collect();
        let mut out = vec![0u32; chars.len()];
        compute_joining_masks(&chars, syriac, &mut out);
        out
    };
    use glyph_mask::{FIN2, FIN3, FINA, INIT, ISOL, MED2, MEDI};

    assert_eq!(masks_of("مرحبا", false), vec![INIT, FINA, INIT, MEDI, FINA]);
    assert_eq!(masks_of("الله", false), vec![ISOL, INIT, MEDI, FINA]);
    assert_eq!(masks_of("ب\u{200C}ب", false), vec![ISOL, 0, ISOL]);
    assert_eq!(masks_of("ب\u{200D}", false), vec![INIT, 0]);
    assert_eq!(masks_of("\u{200D}ب", false), vec![0, FINA]);
    assert_eq!(masks_of("\u{200D}ب\u{200D}", false), vec![0, MEDI, 0]);
    assert_eq!(masks_of("ب\u{064E}\u{0651}ب", false), vec![INIT, 0, 0, FINA]);
    assert_eq!(masks_of("ب\u{0640}ب", false), vec![INIT, MEDI, FINA]);

    // Syriac Alaph contextual forms: FIN3 after Dalath, FIN2 after Sadhe, MED2 between Beths.
    assert_eq!(masks_of("\u{0715}\u{0710}", true), vec![ISOL, FIN3]);
    assert_eq!(masks_of("\u{0728}\u{0710}", true), vec![ISOL, FIN2]);
    assert_eq!(masks_of("\u{0712}\u{0710}\u{0712}", true), vec![INIT, MED2, ISOL]);
}

#[test]
fn arabic_gsub_shaping_masks_and_mandatory_stage_ordering() {
    // Map: alef=1, lam=2, heh=3, fatha=4, lam_init=12, lam_medi=22, heh_fina=33, alef_isol=41,
    //      lam_lam_rlig=50, lam_lam_calt=51, lam_lam_mset=52.
    let cmap = [('\u{0627}', 1), ('\u{0644}', 2), ('\u{0647}', 3), ('\u{064E}', 4)];
    // Deliberately put mset (0), calt (1), rlig (2) BEFORE isol/fina/medi/init (3..6) to verify
    // Arabic stage ordering runs joining forms -> rlig -> calt -> mset regardless of lookup index.
    let lookups = vec![
        build_lookup(1, 0, None, &[&gsub_single2(&[51], &[52])]), // 0: mset
        build_lookup(1, 0, None, &[&gsub_single2(&[50], &[51])]), // 1: calt
        build_lookup(4, 0, None, &[&gsub_lig(12, &[22], 50)]),    // 2: rlig (lam_init + lam_medi)
        build_lookup(1, 0, None, &[&gsub_single2(&[1, 2], &[41, 42])]), // 3: isol
        build_lookup(1, 0, None, &[&gsub_single2(&[1, 2, 3], &[31, 32, 33])]), // 4: fina
        build_lookup(1, 0, None, &[&gsub_single2(&[2], &[22])]),        // 5: medi
        build_lookup(1, 0, None, &[&gsub_single2(&[2], &[12])]),        // 6: init
    ];
    let features: &[(Tag, &[u16])] = &[
        (tags::MSET, &[0]),
        (tags::CALT, &[1]),
        (tags::RLIG, &[2]),
        (tags::ISOL, &[3]),
        (tags::FINA, &[4]),
        (tags::MEDI, &[5]),
        (tags::INIT, &[6]),
    ];
    let mut tables = base_tables(64, &cmap, &[]);
    tables.push((tags::GSUB, build_layout(features, &lookups, None)));
    let bytes = build_sfnt(SFNT_TRUETYPE, tables);
    let font = FontRef::from_data(&bytes).unwrap();
    let plan = ShapePlan::new(&font, tags::ARAB, None, Direction::Rtl, &[], &[]).unwrap();
    assert_eq!(plan.script(), tags::ARAB);
    assert_eq!(plan.complex_shaper(), ComplexShaper::Arabic { syriac: false });

    let mut buf = ShapeBuffer::new();
    plan.shape(&font, "الله", &[], &mut buf).unwrap();
    // Logical: alef_isol(41) + lam_lam_mset(52) + heh_fina(33) -> RTL visual: [33, 52, 41].
    assert_eq!(shape_gids(&buf), vec![33, 52, 41]);
    assert_eq!(buf.masks(), &[glyph_mask::FINA, glyph_mask::INIT, glyph_mask::ISOL]);

    // Transparent fatha between the two lams must NOT break lam1=INIT / lam2=FINA masks.
    let plan_ltr = ShapePlan::new(&font, tags::ARAB, None, Direction::Ltr, &[], &[]).unwrap();
    plan_ltr.shape(&font, "\u{0644}\u{064E}\u{0644}", &[], &mut buf).unwrap();
    assert_eq!(shape_gids(&buf), vec![12, 4, 32]);
    assert_eq!(buf.masks(), &[glyph_mask::INIT, 0, glyph_mask::FINA]);

    // Default Latin script stays on ComplexShaper::Default with zero masks.
    let latn = ShapePlan::new(&font, tags::LATN, None, Direction::Ltr, &[], &[]).unwrap();
    assert_eq!(latn.complex_shaper(), ComplexShaper::Default);
    latn.shape(&font, "الله", &[], &mut buf).unwrap();
    assert_eq!(buf.masks(), &[0, 0, 0, 0]);
}

#[test]
fn hebrew_mark_ordering_and_ccmp() {
    let bet = '\u{05D1}';
    let shin_dot = '\u{05C1}';
    let dagesh = '\u{05BC}';
    let patah = '\u{05B7}';
    let sheva = '\u{05B0}';
    let meteg = '\u{05BD}';

    assert!(hebrew_combining_class(shin_dot) < hebrew_combining_class(dagesh));
    assert!(hebrew_combining_class(dagesh) < hebrew_combining_class(patah));
    assert!(hebrew_combining_class(patah) < hebrew_combining_class(sheva));
    assert!(hebrew_combining_class(sheva) < hebrew_combining_class(meteg));

    let cmap = [(bet, 1), (shin_dot, 2), (dagesh, 3), (patah, 4), (sheva, 5), (meteg, 6)];
    let lookups = vec![build_lookup(4, 0, None, &[&gsub_lig(1, &[2, 3], 20)])]; // ccmp bet+shin+dagesh
    let mut tables = base_tables(32, &cmap, &[]);
    tables.push((tags::GSUB, build_layout(&[(tags::CCMP, &[0])], &lookups, None)));
    let bytes = build_sfnt(SFNT_TRUETYPE, tables);
    let font = FontRef::from_data(&bytes).unwrap();
    let plan = ShapePlan::new(&font, tags::HEBR, None, Direction::Ltr, &[], &[]).unwrap();
    assert_eq!(plan.complex_shaper(), ComplexShaper::Hebrew);

    let mut buf = ShapeBuffer::new();
    // Unsorted marks reorder to shin_dot(2), dagesh(3), patah(4) so ccmp fires.
    let s1: String = [bet, patah, dagesh, shin_dot].into_iter().collect();
    plan.shape(&font, &s1, &[], &mut buf).unwrap();
    assert_eq!(shape_gids(&buf), vec![20, 4]);

    // SBL Hebrew 3-mark swap: (patah, sheva, meteg) -> (patah, meteg, sheva).
    let s2: String = [bet, sheva, meteg, patah].into_iter().collect();
    plan.shape(&font, &s2, &[], &mut buf).unwrap();
    assert_eq!(shape_gids(&buf), vec![1, 4, 6, 5]);
}

#[test]
fn hangul_jamo_decompose_compose_and_masks() {
    assert!(is_hangul_syllable('한'));
    assert!(!is_hangul_syllable('A'));
    assert_eq!(decompose_syllable('한'), Some(('\u{1112}', '\u{1161}', Some('\u{11AB}'))));
    assert_eq!(decompose_syllable('가'), Some(('\u{1100}', '\u{1161}', None)));
    assert_eq!(compose_syllable('\u{1112}', '\u{1161}', Some('\u{11AB}')), Some('한'));
    assert_eq!(compose_syllable('\u{1100}', '\u{1161}', None), Some('가'));

    // Font lacking precomposed '한' and '간', exposing Jamo glyphs + ljmo/vjmo/tjmo + calt.
    let cmap_jamo = [
        ('\u{1100}', 1),
        ('\u{1112}', 2),
        ('\u{1161}', 3),
        ('\u{11AB}', 4),
        ('가', 5),
    ];
    let lookups = vec![
        build_lookup(1, 0, None, &[&gsub_single2(&[1, 2, 3, 4], &[11, 12, 99, 99])]), // 0: ljmo
        build_lookup(1, 0, None, &[&gsub_single2(&[1, 2, 3, 4], &[99, 99, 13, 99])]), // 1: vjmo
        build_lookup(1, 0, None, &[&gsub_single2(&[1, 2, 3, 4], &[99, 99, 99, 14])]), // 2: tjmo
        build_lookup(1, 0, None, &[&gsub_single2(&[12, 13, 14], &[77, 77, 77])]),     // 3: calt (blocked on Jamo)
    ];
    let mut tables = base_tables(100, &cmap_jamo, &[]);
    tables.push((
        tags::GSUB,
        build_layout(
            &[(tags::LJMO, &[0]), (tags::VJMO, &[1]), (tags::TJMO, &[2]), (tags::CALT, &[3])],
            &lookups,
            None,
        ),
    ));
    let bytes = build_sfnt(SFNT_TRUETYPE, tables);
    let font = FontRef::from_data(&bytes).unwrap();
    let plan = ShapePlan::new(&font, tags::HANG, None, Direction::Ltr, &[], &[]).unwrap();
    assert_eq!(plan.complex_shaper(), ComplexShaper::Hangul);

    let mut buf = ShapeBuffer::new();
    plan.shape(&font, "한", &[], &mut buf).unwrap();
    assert_eq!(shape_gids(&buf), vec![12, 13, 14]);
    assert_eq!(shape_clusters(&buf), vec![0, 0, 0]);
    assert_eq!(buf.masks(), &[glyph_mask::LJMO, glyph_mask::VJMO, glyph_mask::TJMO]);

    // Partially precomposed <가, ᆫ> decomposes when '간' is missing.
    plan.shape(&font, "가\u{11AB}", &[], &mut buf).unwrap();
    assert_eq!(shape_gids(&buf), vec![11, 13, 14]);
    assert_eq!(shape_clusters(&buf), vec![0, 0, 0]);

    // Font containing precomposed '한' composes decomposed L+V+T into a single glyph.
    let mut cmap_pre = cmap_jamo.to_vec();
    cmap_pre.push(('한', 50));
    let bytes_pre = build_sfnt(SFNT_TRUETYPE, base_tables(64, &cmap_pre, &[]));
    let font_pre = FontRef::from_data(&bytes_pre).unwrap();
    let plan_pre = ShapePlan::new(&font_pre, tags::HANG, None, Direction::Ltr, &[], &[]).unwrap();
    plan_pre.shape(&font_pre, "\u{1112}\u{1161}\u{11AB}", &[], &mut buf).unwrap();
    assert_eq!(shape_gids(&buf), vec![50]);
}

#[test]
fn indic_devanagari_reordering_masks_bengali_and_adversarial_length() {
    assert_eq!(indic_category('\u{0915}', IndicScript::Devanagari), IndicCategory::Consonant);
    assert_eq!(indic_category('\u{0930}', IndicScript::Devanagari), IndicCategory::Ra);
    assert_eq!(indic_category('\u{094D}', IndicScript::Devanagari), IndicCategory::Halant);
    assert_eq!(indic_category('\u{093F}', IndicScript::Devanagari), IndicCategory::MatraPre);
    assert_eq!(indic_category('\u{0DD9}', IndicScript::Sinhala), IndicCategory::MatraPre);
    for (tag, expected) in [
        (tags::DEV2, IndicScript::Devanagari),
        (tags::BNG2, IndicScript::Bengali),
        (tags::GUR2, IndicScript::Gurmukhi),
        (tags::GJR2, IndicScript::Gujarati),
        (tags::ORY2, IndicScript::Oriya),
        (tags::TML2, IndicScript::Tamil),
        (tags::TEL2, IndicScript::Telugu),
        (tags::KND2, IndicScript::Kannada),
        (tags::MLM2, IndicScript::Malayalam),
        (tags::SINH, IndicScript::Sinhala),
    ] {
        assert_eq!(ComplexShaper::from_script(tag), ComplexShaper::Indic { script: expected, is_v2: true });
    }

    // ka=1, ta=2, ra=3, virama=4, matra_i=5, matra_aa=6, anusvara=7, zwnj=8
    // reph=20, ka_half=21, rakar=22
    let cmap = [
        ('\u{0915}', 1), ('\u{0924}', 2), ('\u{0930}', 3), ('\u{094D}', 4),
        ('\u{093F}', 5), ('\u{093E}', 6), ('\u{0902}', 7), ('\u{200C}', 8),
        // Bengali ka=30, matra_o=31, matra_e=32, matra_aa=33
        ('\u{0995}', 30), ('\u{09CB}', 31), ('\u{09C7}', 32), ('\u{09BE}', 33),
    ];
    let lookups = vec![
        build_lookup(4, 0, None, &[&gsub_lig(3, &[4], 20)]), // 0: rphf (ra + virama -> reph)
        build_lookup(4, 0, None, &[&gsub_lig(1, &[4], 21)]), // 1: half (ka + virama -> ka_half)
        build_lookup(4, 0, None, &[&gsub_lig(4, &[3], 22)]), // 2: blwf (virama + ra -> rakar)
    ];
    let mut tables = base_tables(64, &cmap, &[]);
    tables.push((
        tags::GSUB,
        build_layout(&[(tags::RPHF, &[0]), (tags::HALF, &[1]), (tags::BLWF, &[2])], &lookups, None),
    ));
    let bytes = build_sfnt(SFNT_TRUETYPE, tables);
    let font = FontRef::from_data(&bytes).unwrap();
    let plan = ShapePlan::new(&font, tags::DEV2, None, Direction::Ltr, &[], &[]).unwrap();
    let mut buf = ShapeBuffer::new();

    // कि -> [matra_i, ka]
    plan.shape(&font, "\u{0915}\u{093F}", &[], &mut buf).unwrap();
    assert_eq!(shape_gids(&buf), vec![5, 1]);
    assert_eq!(shape_clusters(&buf), vec![0, 0]);

    // र्कि -> [matra_i, ka, reph]
    plan.shape(&font, "\u{0930}\u{094D}\u{0915}\u{093F}", &[], &mut buf).unwrap();
    assert_eq!(shape_gids(&buf), vec![5, 1, 20]);
    assert_ne!(buf.mask(2).unwrap() & glyph_mask::RPHF, 0);

    // र्कां -> [ka, matra_aa, reph, anusvara]
    plan.shape(&font, "\u{0930}\u{094D}\u{0915}\u{093E}\u{0902}", &[], &mut buf).unwrap();
    assert_eq!(shape_gids(&buf), vec![1, 6, 20, 7]);

    // क्ति with half -> [matra_i, ka_half, ta]
    plan.shape(&font, "\u{0915}\u{094D}\u{0924}\u{093F}", &[], &mut buf).unwrap();
    assert_eq!(shape_gids(&buf), vec![5, 21, 2]);
    assert_ne!(buf.mask(1).unwrap() & glyph_mask::HALF, 0);

    // क्‌ति with ZWNJ suppresses half and stops matra_i after ZWNJ -> [ka, virama, zwnj, matra_i, ta]
    plan.shape(&font, "\u{0915}\u{094D}\u{200C}\u{0924}\u{093F}", &[], &mut buf).unwrap();
    assert_eq!(shape_gids(&buf), vec![1, 4, 8, 5, 2]);
    assert_eq!(buf.mask(0).unwrap() & glyph_mask::HALF, 0);

    // क्र -> [ka, rakar] (blwf mask on virama + ra, NOT rphf!)
    plan.shape(&font, "\u{0915}\u{094D}\u{0930}", &[], &mut buf).unwrap();
    assert_eq!(shape_gids(&buf), vec![1, 22]);
    assert_ne!(buf.mask(1).unwrap() & glyph_mask::BLWF, 0);
    assert_eq!(buf.mask(1).unwrap() & glyph_mask::RPHF, 0);

    // क् -> trailing halant receives HALN mask.
    plan.shape(&font, "\u{0915}\u{094D}", &[], &mut buf).unwrap();
    assert_ne!(buf.mask(0).unwrap() & glyph_mask::HALN, 0);
    assert_ne!(buf.mask(1).unwrap() & glyph_mask::HALN, 0);

    // Bengali two-part matra কো (ka + 09CB) splits into [09C7, ka, 09BE].
    let bng = ShapePlan::new(&font, tags::BNG2, None, Direction::Ltr, &[], &[]).unwrap();
    bng.shape(&font, "\u{0995}\u{09CB}", &[], &mut buf).unwrap();
    assert_eq!(shape_gids(&buf), vec![32, 30, 33]);

    // Adversarial oversized syllable completes cleanly without panic.
    let mut long = String::new();
    for _ in 0..320 {
        long.push('\u{0915}');
        long.push('\u{094D}');
    }
    long.push('\u{093F}');
    plan.shape(&font, &long, &[], &mut buf).unwrap();
    assert!(!buf.is_empty());
}

fn build_sbix(num_glyphs: u16, strikes: &[(u16, u16, Vec<Option<(i16, i16, Tag, &[u8])>>)]) -> Vec<u8> {
    let mut out = Vec::new();
    pu16(&mut out, 1);
    pu16(&mut out, 1);
    pu32(&mut out, strikes.len() as u32);
    let mut encoded = Vec::new();
    for (ppem, res, glyphs) in strikes {
        let mut s = Vec::new();
        pu16(&mut s, *ppem);
        pu16(&mut s, *res);
        let mut off = 4 + (num_glyphs as usize + 1) * 4;
        for g in glyphs {
            pu32(&mut s, off as u32);
            if let Some((_, _, _, data)) = g {
                off += 8 + data.len();
            }
        }
        for _ in glyphs.len()..num_glyphs as usize {
            pu32(&mut s, off as u32);
        }
        pu32(&mut s, off as u32);
        for (ox, oy, tag, data) in glyphs.iter().flatten() {
            pi16(&mut s, *ox);
            pi16(&mut s, *oy);
            s.extend_from_slice(&tag.to_bytes());
            s.extend_from_slice(data);
        }
        encoded.push(s);
    }
    let mut off = 8 + strikes.len() * 4;
    for s in &encoded {
        pu32(&mut out, off as u32);
        off += s.len();
    }
    for s in encoded {
        out.extend_from_slice(&s);
    }
    out
}

#[test]
fn sbix_strikes_formats_dupe_and_cycle_rejection() {
    let png = b"\x89PNG\r\n\x1a\npayload";
    let jpg = b"\xff\xd8\xff";
    let flip_data = b"FL";
    // 4->5->...->12->1 is 9 hops (rejected); 5->1 is 8 hops (accepted); 13<->14 cycle; 15->15 self-cycle.
    let targets: Vec<[u8; 2]> = (0u16..17).map(u16::to_be_bytes).collect();
    let mut entries: Vec<Option<(i16, i16, Tag, &[u8])>> = vec![
        None,
        Some((-2, 4, sbix_type::PNG, png)),
        Some((1, -1, sbix_type::JPG, jpg)),
        Some((0, 0, sbix_type::FLIP, flip_data)),
    ];
    for g in 4usize..12 {
        entries.push(Some((0, 0, sbix_type::DUPE, &targets[g + 1])));
    }
    entries.push(Some((0, 0, sbix_type::DUPE, &targets[1])));
    entries.push(Some((0, 0, sbix_type::DUPE, &targets[14])));
    entries.push(Some((0, 0, sbix_type::DUPE, &targets[13])));
    entries.push(Some((0, 0, sbix_type::DUPE, &targets[15])));
    entries.push(Some((0, 0, sbix_type::DUPE, &[0x01])));

    let raw = build_sbix(17, &[(32, 72, vec![]), (64, 144, entries), (128, 72, vec![])]);
    for cut in 0..8 {
        assert!(Sbix::parse(&raw[..cut], 17).is_err());
    }
    let mut tables = base_tables(17, &[], &[]);
    tables.push((tags::SBIX, raw));
    let bytes = build_sfnt(SFNT_TRUETYPE, tables);
    let font = FontRef::from_data(&bytes).unwrap();
    let sbix = font.sbix().unwrap().unwrap();
    assert_eq!(sbix.strike_count(), 3);
    assert_eq!(sbix.best_strike(48).unwrap().ppem(), 64);
    assert_eq!(sbix.best_strike(256).unwrap().ppem(), 128);

    let s = sbix.strike(1).unwrap().unwrap();
    assert_eq!(s.resolution(), 144);
    assert_eq!(s.glyph(GlyphId(0)).unwrap(), None);
    let g1 = s.glyph(GlyphId(1)).unwrap().unwrap();
    assert_eq!((g1.origin_offset_x, g1.origin_offset_y, g1.graphic_type, g1.data), (-2, 4, sbix_type::PNG, &png[..]));
    assert_eq!(s.glyph(GlyphId(2)).unwrap().unwrap().data, jpg);
    assert_eq!(s.glyph(GlyphId(3)).unwrap().unwrap().graphic_type, sbix_type::FLIP);
    assert_eq!(MAX_SBIX_DUPE_DEPTH, 8);
    assert_eq!(s.glyph(GlyphId(5)).unwrap().unwrap().data, png);
    assert_eq!(s.glyph(GlyphId(4)), Err(FontError::CompositeDepthExceeded));
    assert_eq!(s.glyph(GlyphId(13)), Err(FontError::CompositeDepthExceeded));
    assert_eq!(s.glyph(GlyphId(15)), Err(FontError::CompositeDepthExceeded));
    assert_eq!(s.glyph(GlyphId(16)), Err(FontError::InvalidTable(tags::SBIX)));
}

fn push_small(o: &mut Vec<u8>, h: u8, w: u8, bx: i8, by: i8, adv: u8) {
    o.extend_from_slice(&[h, w, bx as u8, by as u8, adv]);
}

fn push_big(o: &mut Vec<u8>, h: u8, w: u8, bx: i8, by: i8, adv: u8, vbx: i8, vby: i8, vadv: u8) {
    o.extend_from_slice(&[h, w, bx as u8, by as u8, adv, vbx as u8, vby as u8, vadv]);
}

fn build_cblc(major: u16, ppem: u8, bit_depth: u8, start: u16, end: u16, subs: &[(u16, u16, Vec<u8>)]) -> Vec<u8> {
    let mut list = Vec::new();
    let mut off = subs.len() * 8;
    for (f, l, sub) in subs {
        pu16(&mut list, *f);
        pu16(&mut list, *l);
        pu32(&mut list, off as u32);
        off += sub.len();
    }
    for (_, _, sub) in subs {
        list.extend_from_slice(sub);
    }
    let mut out = Vec::new();
    pu16(&mut out, major);
    pu16(&mut out, 0);
    pu32(&mut out, 1);
    pu32(&mut out, 8 + 48);
    pu32(&mut out, list.len() as u32);
    pu32(&mut out, subs.len() as u32);
    pu32(&mut out, 0);
    out.extend_from_slice(&[0u8; 24]);
    pu16(&mut out, start);
    pu16(&mut out, end);
    out.extend_from_slice(&[ppem, ppem, bit_depth, 1]);
    out.extend_from_slice(&list);
    out
}

#[test]
fn cblc_cbdt_and_eblc_ebdt_all_formats() {
    let mut cbdt = Vec::new();
    pu16(&mut cbdt, 3);
    pu16(&mut cbdt, 0);

    let off17 = cbdt.len() as u32;
    push_small(&mut cbdt, 16, 16, 1, 14, 18);
    pu32(&mut cbdt, 4);
    cbdt.extend_from_slice(b"PNG1");
    let len17 = cbdt.len() as u32 - off17;

    let off18 = cbdt.len() as u32;
    push_big(&mut cbdt, 20, 12, -1, 18, 14, -6, 0, 22);
    pu32(&mut cbdt, 4);
    cbdt.extend_from_slice(b"PNG2");
    let len18 = cbdt.len() as u32 - off18;

    let off19 = cbdt.len() as u32;
    pu32(&mut cbdt, 4);
    cbdt.extend_from_slice(b"PNG3");
    let len19 = cbdt.len() as u32 - off19;

    let mut s1 = Vec::new();
    pu16(&mut s1, 1); pu16(&mut s1, 17); pu32(&mut s1, off17);
    pu32(&mut s1, 0); pu32(&mut s1, len17);
    let mut s2 = Vec::new();
    pu16(&mut s2, 2); pu16(&mut s2, 19); pu32(&mut s2, off19);
    pu32(&mut s2, len19); push_big(&mut s2, 8, 8, 0, 7, 9, -4, 0, 10);
    let mut s3 = Vec::new();
    pu16(&mut s3, 3); pu16(&mut s3, 18); pu32(&mut s3, off18);
    pu16(&mut s3, 0); pu16(&mut s3, len18 as u16);
    let mut s4 = Vec::new();
    pu16(&mut s4, 4); pu16(&mut s4, 17); pu32(&mut s4, off17);
    pu32(&mut s4, 1); pu16(&mut s4, 5); pu16(&mut s4, 0); pu16(&mut s4, 0xFFFF); pu16(&mut s4, len17 as u16);
    let mut s5 = Vec::new();
    pu16(&mut s5, 5); pu16(&mut s5, 19); pu32(&mut s5, off19);
    pu32(&mut s5, len19); push_big(&mut s5, 10, 10, 1, 9, 11, -5, 0, 12);
    pu32(&mut s5, 1); pu16(&mut s5, 8);

    let cblc = build_cblc(3, 128, 32, 1, 9, &[(1, 1, s1), (2, 2, s2), (3, 3, s3), (5, 6, s4), (7, 9, s5)]);
    // Truncated prefix sweep must never panic.
    for cut in 0..cblc.len() {
        if let Ok(eb) = EmbeddedBitmaps::parse_color(&cblc[..cut], &cbdt) {
            if let Ok(Some(st)) = eb.strike(0) {
                for g in 1..=9 {
                    if let Ok(Some(bmp)) = st.glyph(GlyphId(g)) {
                        assert!(bmp.data.len() <= cbdt.len());
                    }
                }
            }
        }
    }
    let mut tables = base_tables(12, &[], &[]);
    tables.push((tags::CBLC, cblc));
    tables.push((tags::CBDT, cbdt));
    let bytes = build_sfnt(SFNT_TRUETYPE, tables);
    let font = FontRef::from_data(&bytes).unwrap();
    let color = font.color_bitmaps().unwrap().unwrap();
    let strike = color.best_strike(100).unwrap();
    assert_eq!((strike.ppem_x(), strike.ppem_y(), strike.bit_depth()), (128, 128, 32));

    let g1 = strike.glyph(GlyphId(1)).unwrap().unwrap();
    assert_eq!(g1.format, BitmapDataFormat::Png);
    assert_eq!(g1.metrics, BitmapMetrics { height: 16, width: 16, bearing_x: 1, bearing_y: 14, advance: 18 });
    assert_eq!(g1.data, b"PNG1");
    assert_eq!(strike.glyph(GlyphId(2)).unwrap().unwrap().data, b"PNG3");
    let g3 = strike.glyph(GlyphId(3)).unwrap().unwrap();
    assert_eq!(g3.data, b"PNG2");
    assert_eq!(g3.vert_metrics.unwrap().advance, 22);
    assert_eq!(strike.glyph(GlyphId(5)).unwrap().unwrap().data, b"PNG1");
    assert_eq!(strike.glyph(GlyphId(6)).unwrap(), None);
    assert_eq!(strike.glyph(GlyphId(7)).unwrap(), None);
    assert_eq!(strike.glyph(GlyphId(8)).unwrap().unwrap().data, b"PNG3");
    assert_eq!(strike.glyph(GlyphId(4)).unwrap(), None);

    // EBLC/EBDT v2.0 covering image formats 1, 2, 5, 6, 7.
    let mut ebdt = Vec::new();
    pu16(&mut ebdt, 2); pu16(&mut ebdt, 0);
    let o1 = ebdt.len() as u32; push_small(&mut ebdt, 2, 2, 0, 2, 3); ebdt.extend_from_slice(&[0xAA, 0xBB]);
    let o2 = ebdt.len() as u32; push_small(&mut ebdt, 2, 2, 0, 2, 3); ebdt.push(0xCC);
    let o5 = ebdt.len() as u32; ebdt.push(0xDD);
    let o6 = ebdt.len() as u32; push_big(&mut ebdt, 2, 2, 0, 2, 3, -1, 0, 4); ebdt.extend_from_slice(&[0xEE, 0xE1]);
    let o7 = ebdt.len() as u32; push_big(&mut ebdt, 2, 2, 0, 2, 3, -1, 0, 4); ebdt.push(0xFF);
    let mk_s1 = |fmt: u16, a: u32, b: u32| {
        let mut s = Vec::new();
        pu16(&mut s, 1); pu16(&mut s, fmt); pu32(&mut s, a);
        pu32(&mut s, 0); pu32(&mut s, b - a);
        s
    };
    let mut es5 = Vec::new();
    pu16(&mut es5, 2); pu16(&mut es5, 5); pu32(&mut es5, o5);
    pu32(&mut es5, 1); push_big(&mut es5, 2, 2, 0, 2, 3, -1, 0, 4);
    let eblc = build_cblc(2, 12, 1, 1, 5, &[
        (1, 1, mk_s1(1, o1, o2)), (2, 2, mk_s1(2, o2, o5)),
        (3, 3, es5), (4, 4, mk_s1(6, o6, o7)), (5, 5, mk_s1(7, o7, ebdt.len() as u32)),
    ]);
    let emb = EmbeddedBitmaps::parse_embedded(&eblc, &ebdt).unwrap();
    let es = emb.strike(0).unwrap().unwrap();
    assert_eq!(es.glyph(GlyphId(1)).unwrap().unwrap().format, BitmapDataFormat::ByteAligned);
    assert_eq!(es.glyph(GlyphId(2)).unwrap().unwrap().format, BitmapDataFormat::BitAligned);
    assert_eq!(es.glyph(GlyphId(3)).unwrap().unwrap().data, &[0xDD]);
    assert_eq!(es.glyph(GlyphId(4)).unwrap().unwrap().data, &[0xEE, 0xE1]);
    assert_eq!(es.glyph(GlyphId(5)).unwrap().unwrap().data, &[0xFF]);

    let bad_eblc = build_cblc(2, 12, 1, 1, 1, &[(1, 1, mk_s1(5, o5, o6))]);
    let bad = EmbeddedBitmaps::parse_embedded(&bad_eblc, &ebdt).unwrap().strike(0).unwrap().unwrap();
    assert_eq!(bad.glyph(GlyphId(1)), Err(FontError::InvalidTable(tags::EBDT)));
}

#[test]
fn svg_table_plain_and_gzip() {
    let plain = b"<svg id=\"glyph5\"/>";
    let gzip = b"\x1f\x8b\x08\x00\x00\x00\x00\x00";
    let mut list = Vec::new();
    pu16(&mut list, 2);
    let off0 = (2 + 24) as u32;
    let off1 = off0 + plain.len() as u32;
    pu16(&mut list, 5); pu16(&mut list, 7); pu32(&mut list, off0); pu32(&mut list, plain.len() as u32);
    pu16(&mut list, 10); pu16(&mut list, 10); pu32(&mut list, off1); pu32(&mut list, gzip.len() as u32);
    list.extend_from_slice(plain);
    list.extend_from_slice(gzip);

    let mut svg = Vec::new();
    pu16(&mut svg, 0);
    pu32(&mut svg, 10);
    pu32(&mut svg, 0);
    svg.extend_from_slice(&list);

    for cut in 0..svg.len() {
        if let Ok(t) = Svg::parse(&svg[..cut]) {
            let _ = t.glyph(GlyphId(6));
            let _ = t.glyph(GlyphId(10));
        }
    }
    let mut tables = base_tables(12, &[], &[]);
    tables.push((tags::SVG, svg));
    let bytes = build_sfnt(SFNT_TRUETYPE, tables);
    let font = FontRef::from_data(&bytes).unwrap();
    let table = font.svg().unwrap().unwrap();
    assert_eq!(table.document_count(), 2);
    assert_eq!(table.glyph(GlyphId(4)), None);
    let d6 = table.glyph(GlyphId(6)).unwrap();
    assert_eq!((d6.start_glyph_id, d6.end_glyph_id, d6.is_gzip, d6.data), (GlyphId(5), GlyphId(7), false, &plain[..]));
    assert_eq!(table.glyph(GlyphId(8)), None);
    let d10 = table.glyph(GlyphId(10)).unwrap();
    assert!(d10.is_gzip);
    assert_eq!(d10.data, gzip);
}

#[test]
fn stat_vvar_mvar_tables() {
    let mut axes = Vec::new();
    axes.extend_from_slice(&tags::WGHT.to_bytes()); pu16(&mut axes, 256); pu16(&mut axes, 0);
    axes.extend_from_slice(&tags::ITAL.to_bytes()); pu16(&mut axes, 257); pu16(&mut axes, 1);

    let mut av1 = Vec::new();
    pu16(&mut av1, 1); pu16(&mut av1, 0); pu16(&mut av1, 0); pu16(&mut av1, 300); pi32(&mut av1, fixed(700.0));
    let mut av2 = Vec::new();
    pu16(&mut av2, 2); pu16(&mut av2, 0); pu16(&mut av2, 0); pu16(&mut av2, 301);
    pi32(&mut av2, fixed(500.0)); pi32(&mut av2, fixed(450.0)); pi32(&mut av2, fixed(550.0));
    let mut av3 = Vec::new();
    pu16(&mut av3, 3); pu16(&mut av3, 0); pu16(&mut av3, axis_value_flags::ELIDABLE_AXIS_VALUE_NAME);
    pu16(&mut av3, 302); pi32(&mut av3, fixed(400.0)); pi32(&mut av3, fixed(700.0));
    let mut av4 = Vec::new();
    pu16(&mut av4, 4); pu16(&mut av4, 2); pu16(&mut av4, 0); pu16(&mut av4, 303);
    pu16(&mut av4, 0); pi32(&mut av4, fixed(700.0));
    pu16(&mut av4, 1); pi32(&mut av4, fixed(1.0));

    let subs = [av1, av2, av3, av4];
    let mut av_arr = Vec::new();
    let mut aoff = subs.len() * 2;
    for s in &subs {
        pu16(&mut av_arr, aoff as u16);
        aoff += s.len();
    }
    for s in &subs {
        av_arr.extend_from_slice(s);
    }
    let mut stat_bytes = Vec::new();
    pu16(&mut stat_bytes, 1); pu16(&mut stat_bytes, 2);
    pu16(&mut stat_bytes, 8); pu16(&mut stat_bytes, 2); pu32(&mut stat_bytes, 20);
    pu16(&mut stat_bytes, 4); pu32(&mut stat_bytes, (20 + axes.len()) as u32);
    pu16(&mut stat_bytes, 2);
    stat_bytes.extend_from_slice(&axes);
    stat_bytes.extend_from_slice(&av_arr);

    let stat = Stat::parse(&stat_bytes).unwrap();
    assert_eq!((stat.minor_version(), stat.design_axis_count(), stat.axis_value_count()), (2, 2, 4));
    assert_eq!(stat.elided_fallback_name_id(), Some(2));
    assert_eq!(stat.design_axis(0).unwrap().tag, tags::WGHT);
    assert_eq!(stat.match_axis_value(tags::WGHT, 700.0).unwrap().value_name_id(), 300);
    assert_eq!(stat.match_axis_value(tags::WGHT, 520.0).unwrap().value_name_id(), 301);
    assert_eq!(stat.match_axis_value(tags::WGHT, 400.0).unwrap().value_name_id(), 302);
    assert_eq!(stat.match_axis_value(tags::WGHT, 400.0).unwrap().flags(), axis_value_flags::ELIDABLE_AXIS_VALUE_NAME);
    assert_eq!(stat.match_axis_value(tags::WGHT, f32::NAN), None);
    let AxisValue::Format4 { values, .. } = stat.axis_value(3).unwrap().unwrap() else {
        panic!("expected Format4");
    };
    assert_eq!(
        values.iter().collect::<Vec<_>>(),
        vec![
            AxisValuePair { axis_index: 0, value: Fixed(fixed(700.0)) },
            AxisValuePair { axis_index: 1, value: Fixed(fixed(1.0)) },
        ]
    );

    let ivs = build_ivs(&[100, -40, 20, 50], &[(10, 20)]);
    let mut map_fmt0 = vec![0u8, 0x03];
    pu16(&mut map_fmt0, 2);
    map_fmt0.push(2);
    map_fmt0.push(3);
    let mut vvar_bytes = Vec::new();
    pu16(&mut vvar_bytes, 1); pu16(&mut vvar_bytes, 0);
    pu32(&mut vvar_bytes, 24);
    pu32(&mut vvar_bytes, 0);
    pu32(&mut vvar_bytes, (24 + ivs.len()) as u32);
    pu32(&mut vvar_bytes, 0);
    pu32(&mut vvar_bytes, (24 + ivs.len()) as u32);
    vvar_bytes.extend_from_slice(&ivs);
    vvar_bytes.extend_from_slice(&map_fmt0);

    let mut mvar_recs = vec![
        (tags::HASC, 0u16, 0u16), (tags::HDSC, 0, 1), (tags::HLGP, 0, 2),
        (tags::XHGT, 0, 3), (tags::CPHT, 1, 0), (tags::STRS, 0, 0),
        (tags::STRO, 0, 1), (tags::UNDO, 0, 2), (tags::UNDS, 0, 3),
    ];
    mvar_recs.sort_by_key(|(t, _, _)| t.to_u32());
    let mut mvar_bytes = Vec::new();
    pu16(&mut mvar_bytes, 1); pu16(&mut mvar_bytes, 0); pu16(&mut mvar_bytes, 0);
    pu16(&mut mvar_bytes, 8); pu16(&mut mvar_bytes, mvar_recs.len() as u16);
    pu16(&mut mvar_bytes, (12 + mvar_recs.len() * 8) as u16);
    for (t, o, i) in &mvar_recs {
        mvar_bytes.extend_from_slice(&t.to_bytes());
        pu16(&mut mvar_bytes, *o);
        pu16(&mut mvar_bytes, *i);
    }
    mvar_bytes.extend_from_slice(&ivs);

    let mut tables = base_tables(4, &[], &[]);
    tables.push((tags::STAT, stat_bytes));
    tables.push((tags::VVAR, vvar_bytes));
    tables.push((tags::MVAR, mvar_bytes));
    let bytes = build_sfnt(SFNT_TRUETYPE, tables);
    let font = FontRef::from_data(&bytes).unwrap();
    let half = [F2Dot14::from_f32(0.5)];
    let full = [F2Dot14::ONE];

    let vvar = font.vvar().unwrap().unwrap();
    assert!(approx(vvar.advance_delta(GlyphId(0), &half), 50.0));
    assert!(approx(vvar.advance_delta(GlyphId(1), &full), -40.0));
    assert!(approx(vvar.tsb_delta(GlyphId(0), &full).unwrap(), 20.0));
    assert_eq!(vvar.bsb_delta(GlyphId(0), &full), None);
    assert!(approx(vvar.vorg_delta(GlyphId(1), &half).unwrap(), 25.0));

    let mvar = font.mvar().unwrap().unwrap();
    assert_eq!(mvar.record_count(), 9);
    assert!(approx(mvar.delta(tags::HASC, &full).unwrap(), 100.0));
    assert!(approx(mvar.delta(tags::HDSC, &half).unwrap(), -20.0));
    assert!(approx(mvar.delta(tags::CPHT, &full).unwrap(), 30.0));
    assert!(approx(mvar.delta(tags::UNDS, &full).unwrap(), 50.0));
    assert_eq!(mvar.delta(tags::VASC, &full), None);
}

#[test]
fn malformed_and_truncated_tables_never_panic() {
    let empty_mvar = [0, 1, 0, 0, 0, 0, 0, 8, 0, 0, 0, 0];
    assert_eq!(Mvar::parse(&empty_mvar).unwrap().record_count(), 0);
    let bad_mvar = [0, 1, 0, 0, 0, 0, 0, 8, 0, 1, 0, 0, b'h', b'a', b's', b'c', 0, 0, 0, 0];
    assert_eq!(Mvar::parse(&bad_mvar).unwrap_err(), FontError::InvalidTable(tags::MVAR));

    assert_eq!(Sbix::parse(&[0, 2, 0, 0, 0, 0, 0, 0], 1).unwrap_err(), FontError::UnsupportedFormat);
    assert_eq!(Svg::parse(&[0, 1, 0, 0, 0, 10, 0, 0, 0, 0]).unwrap_err(), FontError::UnsupportedFormat);
    assert_eq!(EmbeddedBitmaps::parse_color(&[0, 2, 0, 0, 0, 0, 0, 0], &[0, 3, 0, 0]).unwrap_err(), FontError::UnsupportedFormat);
    assert_eq!(EmbeddedBitmaps::parse_embedded(&[0, 3, 0, 0, 0, 0, 0, 0], &[0, 2, 0, 0]).unwrap_err(), FontError::UnsupportedFormat);
    assert_eq!(Stat::parse(&[0, 2, 0, 0, 0, 8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]).unwrap_err(), FontError::UnsupportedFormat);
    assert_eq!(Vvar::parse(&[0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]).unwrap_err(), FontError::UnsupportedFormat);
    assert_eq!(Mvar::parse(&[0, 2, 0, 0, 0, 0, 0, 8, 0, 0, 0, 0]).unwrap_err(), FontError::UnsupportedFormat);

    assert!(Sbix::parse(&[0, 1, 0, 0, 0xFF, 0xFF, 0xFF, 0xFF], 1).is_err());
    assert!(EmbeddedBitmaps::parse_color(&[0, 3, 0, 0, 0xFF, 0xFF, 0xFF, 0xFF], &[0, 3, 0, 0]).is_err());
    assert!(Svg::parse(&[0, 0, 0, 0, 0, 0, 0, 0, 0, 0]).is_err());
    let mut stat_v11 = [0u8; 18];
    stat_v11[1] = 1;
    stat_v11[3] = 1;
    assert_eq!(Stat::parse(&stat_v11).unwrap_err(), FontError::InvalidTable(tags::STAT));
    let mut stat_v10 = [0u8; 18];
    stat_v10[1] = 1;
    assert_eq!(Stat::parse(&stat_v10).unwrap().elided_fallback_name_id(), None);
}
