mod common;

use common::{base_tables, build_layout, build_lookup, build_sfnt, cov1, gsub_single2, pu16};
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
}
