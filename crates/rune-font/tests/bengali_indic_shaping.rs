mod common;

use common::{
    anchor1, approx, base_tables, build_layout, build_lookup, build_sfnt, classdef1, cov1,
    gsub_multiple, gsub_single2, pu16, pu32,
};
use rune_font::{Direction, FontRef, SFNT_TRUETYPE, ShapeBuffer, ShapePlan, Tag, lookup_flag, tags};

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

fn build_bengali_test_font(script: Tag, v2: bool) -> Vec<u8> {
    // Base codepoints:
    // space=1, '('=2, ')'=3, '১'=4, ZWJ=5, dotted_circle=6,
    // অ=10, এ=11, ক=12, ঘ=13, ত=14, দ=15, প=16, ব=17, ম=18, য=19, র=20,
    // া=21, ু=22, ৃ=23, ে=24, ৈ=25, ো=26, ্=27.
    // Substituted glyphs:
    // reph=40, ra_phala=41, ya_phala=42, ka_half=43, a_half=44, e_init=45, ai_init=46.
    let cmap = [
        (' ', 1),
        ('(', 2),
        (')', 3),
        ('\u{09E7}', 4),
        ('\u{200D}', 5),
        ('\u{25CC}', 6),
        ('\u{0985}', 10),
        ('\u{098F}', 11),
        ('\u{0995}', 12),
        ('\u{0998}', 13),
        ('\u{09A4}', 14),
        ('\u{09A6}', 15),
        ('\u{09AA}', 16),
        ('\u{09AC}', 17),
        ('\u{09AE}', 18),
        ('\u{09AF}', 19),
        ('\u{09B0}', 20),
        ('\u{09BE}', 21),
        ('\u{09C1}', 22),
        ('\u{09C3}', 23),
        ('\u{09C7}', 24),
        ('\u{09C8}', 25),
        ('\u{09CB}', 26),
        ('\u{09CD}', 27),
    ];
    let (blwf_sub, pstf_sub) = if v2 {
        (gsub_lig(27, &[20], 41), gsub_lig(27, &[19], 42))
    } else {
        (gsub_lig(20, &[27], 41), gsub_lig(19, &[27], 42))
    };
    let lookups = vec![
        build_lookup(4, 0, None, &[&gsub_lig(20, &[27], 40)]), // 0: rphf (ra + virama -> reph)
        build_lookup(4, 0, None, &[&blwf_sub]),                // 1: blwf (ra-phala)
        build_lookup(4, 0, None, &[&gsub_lig(12, &[27], 43), &gsub_lig(10, &[27], 44)]), // 2: half
        build_lookup(4, 0, None, &[&pstf_sub]),                // 3: pstf (ya-phala)
        build_lookup(1, 0, None, &[&gsub_single2(&[24, 25], &[45, 46])]), // 4: init (e, ai)
    ];
    let features: &[(Tag, &[u16])] = &[
        (tags::RPHF, &[0]),
        (tags::BLWF, &[1]),
        (tags::HALF, &[2]),
        (tags::PSTF, &[3]),
        (tags::INIT, &[4]),
    ];
    let mut tables = base_tables(64, &cmap, &[]);
    tables.push((tags::GSUB, build_script_layout(script, features, &lookups)));
    build_sfnt(SFNT_TRUETYPE, tables)
}

#[test]
fn bengali_ya_phala_after_vowel_dotted_circle_and_zwj() {
    let bytes = build_bengali_test_font(tags::BNG2, true);
    let font = FontRef::from_data(&bytes).unwrap();
    let plan = ShapePlan::new(&font, tags::BNG2, None, Direction::Ltr, &[], &[]).unwrap();
    let mut buf = ShapeBuffer::new();

    // অ্যাপ: vowel অ + virama + য + া + প -> [অ, ya_phala, া, প].
    plan.shape(&font, "অ্যাপ", &[], &mut buf).unwrap();
    assert_eq!(gids(&buf), vec![10, 42, 21, 16]);

    // অ্র: vowel অ + virama + র -> [অ, ra_phala].
    plan.shape(&font, "অ্র", &[], &mut buf).unwrap();
    assert_eq!(gids(&buf), vec![10, 41]);

    // ◌্য: dotted circle + virama + য -> [◌, ya_phala].
    plan.shape(&font, "\u{25CC}\u{09CD}\u{09AF}", &[], &mut buf).unwrap();
    assert_eq!(gids(&buf), vec![6, 42]);

    // অ্ক: vowel + virama + non-subjoined consonant does not trigger `half` on the vowel.
    plan.shape(&font, "অ্ক", &[], &mut buf).unwrap();
    assert_eq!(gids(&buf), vec![10, 27, 12]);

    // র‍্যাব: ra + ZWJ + virama + ya + aa + ba -> ya-phala, NOT reph (ZWJ hides as zero-width space gid 1).
    plan.shape(&font, "র\u{200D}্যাব", &[], &mut buf).unwrap();
    assert_eq!(gids(&buf), vec![20, 1, 42, 21, 17]);
    assert_eq!(buf.glyphs()[1].x_advance, 0.0);

    // র্য: ra + virama + ya -> [য, reph].
    plan.shape(&font, "র্য", &[], &mut buf).unwrap();
    assert_eq!(gids(&buf), vec![19, 40]);

    // র‍্যু: u-kar moves right after ra, before ZWJ + ya-phala, keeping clusters monotonic.
    plan.shape(&font, "র\u{200D}্যু", &[], &mut buf).unwrap();
    assert_eq!(gids(&buf), vec![20, 22, 1, 42]);
    assert!(clusters(&buf).windows(2).all(|w| w[0] <= w[1]), "clusters {:?}", clusters(&buf));

    // ক্‍য: ka + virama + ZWJ + ya -> half-ka + hidden ZWJ + full ya, NOT ya-phala.
    plan.shape(&font, "ক্\u{200D}য", &[], &mut buf).unwrap();
    assert_eq!(gids(&buf), vec![43, 1, 19]);
}

#[test]
fn bengali_reph_and_below_matra_precede_post_base_ya_phala() {
    let bytes = build_bengali_test_font(tags::BNG2, true);
    let font = FontRef::from_data(&bytes).unwrap();
    let plan = ShapePlan::new(&font, tags::BNG2, None, Direction::Ltr, &[], &[]).unwrap();
    let mut buf = ShapeBuffer::new();

    // দৈর্ঘ্য: [ai_init, দ, ঘ, reph, ya_phala].
    plan.shape(&font, "দৈর্ঘ্য", &[], &mut buf).unwrap();
    assert_eq!(gids(&buf), vec![46, 15, 13, 40, 42]);

    // মৃত্যু: [ম, ৃ, ত, ু, ya_phala] with monotonic clusters.
    plan.shape(&font, "মৃত্যু", &[], &mut buf).unwrap();
    assert_eq!(gids(&buf), vec![18, 23, 14, 22, 42]);
    assert!(clusters(&buf).windows(2).all(|w| w[0] <= w[1]), "clusters {:?}", clusters(&buf));

    // Legacy v1 `beng` swaps virama + ya and still keeps ya-phala at POS_POST_C.
    let v1_bytes = build_bengali_test_font(tags::BENG, false);
    let v1_font = FontRef::from_data(&v1_bytes).unwrap();
    let v1_plan = ShapePlan::new(&v1_font, tags::BENG, None, Direction::Ltr, &[], &[]).unwrap();
    v1_plan.shape(&v1_font, "মৃত্যু", &[], &mut buf).unwrap();
    assert_eq!(gids(&buf), vec![18, 23, 14, 22, 42]);
}

#[test]
fn bengali_init_applies_only_to_word_initial_pre_base_matras() {
    let bytes = build_bengali_test_font(tags::BNG2, true);
    let font = FontRef::from_data(&bytes).unwrap();
    let plan = ShapePlan::new(&font, tags::BNG2, None, Direction::Ltr, &[], &[]).unwrap();
    let mut buf = ShapeBuffer::new();

    plan.shape(&font, "কে", &[], &mut buf).unwrap();
    assert_eq!(gids(&buf), vec![45, 12]);

    plan.shape(&font, "একে", &[], &mut buf).unwrap();
    assert_eq!(gids(&buf), vec![11, 24, 12]);

    plan.shape(&font, "কে কে", &[], &mut buf).unwrap();
    assert_eq!(gids(&buf), vec![45, 12, 1, 45, 12]);

    plan.shape(&font, "(কে)", &[], &mut buf).unwrap();
    assert_eq!(gids(&buf), vec![2, 45, 12, 3]);

    plan.shape(&font, "১কে", &[], &mut buf).unwrap();
    assert_eq!(gids(&buf), vec![4, 45, 12]);

    // Split two-part matra ো -> ে + া: left half gets `init` only at word start.
    plan.shape(&font, "কো", &[], &mut buf).unwrap();
    assert_eq!(gids(&buf), vec![45, 12, 21]);
    plan.shape(&font, "একো", &[], &mut buf).unwrap();
    assert_eq!(gids(&buf), vec![11, 24, 12, 21]);

    // `init` runs after reph moves away from the start of the syllable.
    plan.shape(&font, "র্কে", &[], &mut buf).unwrap();
    assert_eq!(gids(&buf), vec![45, 12, 40]);
    plan.shape(&font, "এর্কে", &[], &mut buf).unwrap();
    assert_eq!(gids(&buf), vec![11, 24, 12, 40]);
}

#[cfg(target_os = "macos")]
#[test]
fn macos_kohinoor_bangla_shaping_invariants() {
    let Ok(bytes) = std::fs::read("/System/Library/Fonts/KohinoorBangla.ttc") else {
        return;
    };
    let font = FontRef::from_index(&bytes, 0).unwrap();
    let plan = ShapePlan::new(&font, tags::BNG2, None, Direction::Ltr, &[], &[]).unwrap();
    let mut buf = ShapeBuffer::new();
    let mut shape = |s: &str| -> Vec<u16> {
        plan.shape(&font, s, &[], &mut buf).unwrap();
        gids(&buf)
    };

    // Derive reference ya-phala and reph glyph IDs from the font itself so the check stays
    // independent of macOS font revisions.
    let kya = shape("ক্য");
    assert_eq!(kya.len(), 2, "ক্য -> {kya:?}");
    let ya_phala = kya[1];

    let rya = shape("র্য");
    assert_eq!(rya.len(), 2, "র্য -> {rya:?}");
    let reph = rya[1];
    assert_ne!(reph, ya_phala);

    let app = shape("অ্যাপ");
    assert_eq!(app.len(), 4, "অ্যাপ -> {app:?}");
    assert_eq!(app[1], ya_phala, "অ্যাপ -> {app:?}");

    let rab = shape("র\u{200D}্যাব");
    assert!(rab.contains(&ya_phala) && !rab.contains(&reph), "র‍্যাব -> {rab:?}");

    let dairghya = shape("দৈর্ঘ্য");
    let reph_pos = dairghya.iter().position(|&g| g == reph).expect("reph in দৈর্ঘ্য");
    let yp_pos = dairghya.iter().position(|&g| g == ya_phala).expect("ya-phala in দৈর্ঘ্য");
    assert!(reph_pos < yp_pos, "দৈর্ঘ্য -> {dairghya:?}");

    let mrityu = shape("মৃত্যু");
    assert_eq!(mrityu.last().copied(), Some(ya_phala), "মৃত্যু -> {mrityu:?}");

    let ke = shape("কে");
    let eke = shape("একে");
    let ke_ke = shape("কে কে");
    assert_eq!(ke.len(), 2);
    assert_eq!(eke.len(), 3);
    assert_ne!(ke[0], eke[1], "word-initial e-kar should use init form");
    assert_eq!(ke_ke[0], ke[0]);
    assert_eq!(ke_ke[3], ke[0]);

    let skra = shape("স্ক্র");
    assert!(!skra.is_empty() && skra.iter().all(|&g| g != 0), "স্ক্র -> {skra:?}");
}

fn gpos_mark_attach_1(
    mark_gid: u16,
    mark_anchor: (i16, i16),
    target_gid: u16,
    target_anchor: (i16, i16),
) -> Vec<u8> {
    let cm = cov1(&[mark_gid]);
    let ct = cov1(&[target_gid]);
    let mut ma = Vec::new();
    for v in [1u16, 0, 6] {
        pu16(&mut ma, v);
    }
    ma.extend_from_slice(&anchor1(mark_anchor.0, mark_anchor.1));
    let mut ta = Vec::new();
    for v in [1u16, 4] {
        pu16(&mut ta, v);
    }
    ta.extend_from_slice(&anchor1(target_anchor.0, target_anchor.1));
    let mut sub = Vec::new();
    let mut off = 12u16;
    pu16(&mut sub, 1);
    pu16(&mut sub, off);
    off += cm.len() as u16;
    pu16(&mut sub, off);
    off += ct.len() as u16;
    pu16(&mut sub, 1);
    pu16(&mut sub, off);
    off += ma.len() as u16;
    pu16(&mut sub, off);
    for part in [cm.as_slice(), &ct, &ma, &ta] {
        sub.extend_from_slice(part);
    }
    sub
}

fn build_gdef_v12(classes: &[u16], mark_sets: &[&[u16]]) -> Vec<u8> {
    let cd = classdef1(1, classes);
    let mut mgs = Vec::new();
    pu16(&mut mgs, 1);
    pu16(&mut mgs, mark_sets.len() as u16);
    let covs: Vec<Vec<u8>> = mark_sets.iter().map(|s| cov1(s)).collect();
    let mut cov_off = 4 + covs.len() * 4;
    for c in &covs {
        pu32(&mut mgs, cov_off as u32);
        cov_off += c.len();
    }
    for c in &covs {
        mgs.extend_from_slice(c);
    }
    let cd_off = 14u16;
    let mgs_off = if mark_sets.is_empty() { 0 } else { cd_off + cd.len() as u16 };
    let mut gdef = Vec::new();
    for v in [1u16, 2, cd_off, 0, 0, 0, mgs_off] {
        pu16(&mut gdef, v);
    }
    gdef.extend_from_slice(&cd);
    if !mark_sets.is_empty() {
        gdef.extend_from_slice(&mgs);
    }
    gdef
}

fn build_skra_blwm_font(mkmk_before_mark_base: bool) -> Vec<u8> {
    // Models `স্ক্র` (and `স্ক্রু`) with GDEF classes and `blwm`-only GPOS (no `mkmk` feature):
    //   1=স (Base), 2=ক (Base), 3=র (Base), 4=্ (Mark), 5=ু (Mark),
    //   6=s_half (Base, adv 847), 7=baphala (Mark), 8=ka_part (Mark),
    //   9=raphala (Mark), 10=baphala_raphala (Mark), 11=headline (Mark), 12=reph (Mark).
    let cmap = [
        ('\u{09B8}', 1),
        ('\u{0995}', 2),
        ('\u{09B0}', 3),
        ('\u{09CD}', 4),
        ('\u{09C1}', 5),
    ];
    let advances = [0, 600, 600, 500, 0, 0, 847, 0, 0, 0, 0, 0, 0];
    let classes = [1, 1, 1, 3, 3, 1, 3, 3, 3, 3, 3, 3];
    // Set 0: {baphala (7), raphala (9)} so `blws` ligates them across skipped `ka_part` (8).
    // Set 1: {ka_part (8), baphala_raphala (10)} for `blwm` MarkMarkPos.
    // Set 2: {u_matra (5), ka_part (8)} for chained 3-level MarkMarkPos skipping `headline` (11).
    let gdef = build_gdef_v12(&classes, &[&[7, 9], &[8, 10], &[5, 8]]);

    let gsub_lookups = vec![
        build_lookup(4, 0, None, &[&gsub_lig(3, &[4], 12)]), // 0: rphf (Base + Mark -> reph)
        build_lookup(4, 0, None, &[&gsub_lig(4, &[3], 9)]),  // 1: blwf (halant + ra -> raphala)
        build_lookup(4, 0, None, &[&gsub_lig(1, &[4], 6)]),  // 2: half (sa + halant -> s_half)
        build_lookup(2, 0, None, &[&gsub_multiple(2, &[7, 8, 11])]), // 3: pres (ka -> baphala, ka_part, headline)
        // 4: blws mark ligature (baphala + raphala -> baphala_raphala) skipping ka_part & headline.
        build_lookup(4, lookup_flag::USE_MARK_FILTERING_SET, Some(0), &[&gsub_lig(7, &[9], 10)]),
    ];
    let gsub_features: &[(Tag, &[u16])] = &[
        (tags::RPHF, &[0]),
        (tags::BLWF, &[1]),
        (tags::HALF, &[2]),
        (tags::PRES, &[3]),
        (tags::BLWS, &[4]),
    ];

    // Base (6, adv 847) -> baphala_raphala (10) at (54, 138); headline (11) at (647, 0).
    let mb_sub_10 = gpos_mark_attach_1(10, (100, -20), 6, (154, 118));
    let mb_sub_11 = gpos_mark_attach_1(11, (0, 0), 6, (647, 0));
    let mb_lookup = build_lookup(4, 0, None, &[&mb_sub_10, &mb_sub_11]);
    // baphala_raphala (10) -> ka_part (8) delta (+455, -4) => (509, 134).
    let mm_sub_8 = gpos_mark_attach_1(8, (10, 10), 10, (465, 6));
    let mm_lookup_8 = build_lookup(6, lookup_flag::USE_MARK_FILTERING_SET, Some(1), &[&mm_sub_8]);
    // ka_part (8) -> u_matra (5) delta (-20, -150) => (489, -16), skipping headline (11).
    let mm_sub_5 = gpos_mark_attach_1(5, (0, 0), 8, (-20, -150));
    let mm_lookup_5 = build_lookup(6, lookup_flag::USE_MARK_FILTERING_SET, Some(2), &[&mm_sub_5]);

    let gpos_lookups = if mkmk_before_mark_base {
        vec![mm_lookup_8, mm_lookup_5, mb_lookup]
    } else {
        vec![mb_lookup, mm_lookup_8, mm_lookup_5]
    };
    let gpos_features: &[(Tag, &[u16])] = &[(tags::BLWM, &[0, 1, 2])];

    let mut tables = base_tables(13, &cmap, &advances);
    tables.push((tags::GDEF, gdef));
    tables.push((tags::GSUB, build_script_layout(tags::BNG2, gsub_features, &gsub_lookups)));
    tables.push((tags::GPOS, build_script_layout(tags::BNG2, gpos_features, &gpos_lookups)));
    build_sfnt(SFNT_TRUETYPE, tables)
}

#[test]
fn bengali_blwm_mark_to_mark_attaches_after_mark_ligature() {
    for reverse_order in [false, true] {
        let bytes = build_skra_blwm_font(reverse_order);
        let font = FontRef::from_data(&bytes).unwrap();
        let plan = ShapePlan::new(&font, tags::BNG2, None, Direction::Ltr, &[], &[]).unwrap();
        assert!(plan.has_mark_positioning(), "blwm MarkBase + MarkMark should report mark pos");
        let mut buf = ShapeBuffer::new();

        plan.shape(&font, "স্ক্র", &[], &mut buf).unwrap();
        assert_eq!(gids(&buf), vec![6, 10, 8, 11]);
        let gs = buf.glyphs();
        assert!(approx(gs[0].x_advance, 847.0));
        // Absolute positions from start of word (pen = 847 for all three zero-advance marks).
        assert!(approx(847.0 + gs[1].x_offset, 54.0) && approx(gs[1].y_offset, 138.0), "{gs:?}");
        assert!(approx(847.0 + gs[2].x_offset, 509.0) && approx(gs[2].y_offset, 134.0), "{gs:?}");
        assert!(approx(847.0 + gs[3].x_offset, 647.0) && approx(gs[3].y_offset, 0.0), "{gs:?}");

        // Chained 3-level attachment: base (6) -> baphala_raphala (10) -> ka_part (8) -> u_matra (5).
        plan.shape(&font, "স্ক্রু", &[], &mut buf).unwrap();
        assert_eq!(gids(&buf), vec![6, 10, 8, 11, 5]);
        let gs = buf.glyphs();
        assert!(approx(847.0 + gs[4].x_offset, 489.0) && approx(gs[4].y_offset, -16.0), "{gs:?}");

        // Reph formed from Base (র) + Mark (্) is a base ligature and must still reorder after স.
        plan.shape(&font, "র্স", &[], &mut buf).unwrap();
        assert_eq!(gids(&buf), vec![1, 12]);
    }
}

#[test]
fn base_and_mark_ligatures_preserve_mark_attachment_components() {
    // 1=a (Base), 2=b (Base), 3=ab (Ligature), 4=m1 (Mark), 5=m2 (Mark), 6=m3 (Mark),
    // 7=a_m2 (Base), 8=m1_m2 (Mark).
    let gdef = build_gdef_v12(&[1, 1, 2, 3, 3, 3, 1, 3], &[&[5]]);
    let gsub = build_layout(
        &[(tags::LIGA, &[0, 1])],
        &[
            // 0: Base + Base -> Ligature, skipping marks.
            build_lookup(4, lookup_flag::IGNORE_MARKS, None, &[&gsub_lig(1, &[2], 3)]),
            // 1: Mark + Mark -> Mark (m1 + m2 -> m1_m2) must keep m1's enclosing lig_id/lig_comp.
            build_lookup(4, 0, None, &[&gsub_lig(4, &[5], 8)]),
        ],
        None,
    );
    // MarkLigPos: m1_m2 (8) on ab (3): comp 0 -> (100, 100), comp 1 -> (400, 100).
    let cm = cov1(&[8]);
    let cl = cov1(&[3]);
    let mut ma = Vec::new();
    for v in [1u16, 0, 6] {
        pu16(&mut ma, v);
    }
    ma.extend_from_slice(&anchor1(0, 0));
    let mut la = Vec::new();
    for v in [1u16, 4, 2, 6, 12] {
        pu16(&mut la, v);
    }
    la.extend_from_slice(&anchor1(100, 100));
    la.extend_from_slice(&anchor1(400, 100));
    let mut mtl = Vec::new();
    let mut off = 12u16;
    pu16(&mut mtl, 1);
    pu16(&mut mtl, off);
    off += cm.len() as u16;
    pu16(&mut mtl, off);
    off += cl.len() as u16;
    pu16(&mut mtl, 1);
    pu16(&mut mtl, off);
    off += ma.len() as u16;
    pu16(&mut mtl, off);
    for part in [cm.as_slice(), &cl, &ma, &la] {
        mtl.extend_from_slice(part);
    }

    let gpos = build_layout(&[(tags::MARK, &[0])], &[build_lookup(5, 0, None, &[&mtl])], None);
    let cmap = [('a', 1), ('b', 2), ('x', 4), ('y', 5), ('z', 6)];
    let mut tables = base_tables(9, &cmap, &[0, 500, 500, 600, 0, 0, 0, 500, 0]);
    tables.push((tags::GDEF, gdef));
    tables.push((tags::GSUB, gsub));
    tables.push((tags::GPOS, gpos));
    let bytes = build_sfnt(SFNT_TRUETYPE, tables);
    let font = FontRef::from_data(&bytes).unwrap();
    let plan = ShapePlan::new(&font, tags::DFLT, None, Direction::Ltr, &[], &[]).unwrap();
    let mut buf = ShapeBuffer::new();

    // "axyb" -> ab (3) + m1_m2 (8): m1_m2 stays on component 0 (x = 100, offset = 100 - 600 = -500).
    plan.shape(&font, "axyb", &[], &mut buf).unwrap();
    assert_eq!(gids(&buf), vec![3, 8]);
    assert!(approx(buf.glyphs()[1].x_offset, -500.0), "{:?}", buf.glyphs());

    // Base + mark ligature skipping m1 (without the mark+mark ligature above) leaves m1 untagged.
    let gsub_bm = build_layout(
        &[(tags::LIGA, &[0])],
        &[build_lookup(4, lookup_flag::USE_MARK_FILTERING_SET, Some(0), &[&gsub_lig(1, &[5], 7)])],
        None,
    );
    let gpos_bm = build_layout(
        &[(tags::MARK, &[0]), (tags::MKMK, &[1])],
        &[
            build_lookup(4, 0, None, &[&gpos_mark_attach_1(4, (0, 0), 7, (200, -50))]),
            build_lookup(6, 0, None, &[&gpos_mark_attach_1(6, (0, 0), 4, (0, -40))]),
        ],
        None,
    );
    let mut tables_bm = base_tables(9, &cmap, &[0, 500, 500, 600, 0, 0, 0, 500, 0]);
    tables_bm.push((tags::GDEF, build_gdef_v12(&[1, 1, 2, 3, 3, 3, 1, 3], &[&[5]])));
    tables_bm.push((tags::GSUB, gsub_bm));
    tables_bm.push((tags::GPOS, gpos_bm));
    let bytes_bm = build_sfnt(SFNT_TRUETYPE, tables_bm);
    let font_bm = FontRef::from_data(&bytes_bm).unwrap();
    let plan_bm = ShapePlan::new(&font_bm, tags::DFLT, None, Direction::Ltr, &[], &[]).unwrap();
    // "axyz" -> a_m2 (7) + m1 (4, skipped) + m3 (6, trailing): m3 must still attach to m1.
    plan_bm.shape(&font_bm, "axyz", &[], &mut buf).unwrap();
    assert_eq!(gids(&buf), vec![7, 4, 6]);
    assert!(approx(buf.glyphs()[1].x_offset, -300.0) && approx(buf.glyphs()[1].y_offset, -50.0));
    assert!(approx(buf.glyphs()[2].x_offset, -300.0) && approx(buf.glyphs()[2].y_offset, -90.0));
}
