mod common;

use common::{
    approx, base_tables, build_layout, build_lookup, build_sfnt, classdef1, cov1, gsub_multiple,
    gsub_single2, pi16, pu16,
};
use rune_font::{
    ComplexShaper, Direction, FeatureSetting, FontRef, IndicScript, SFNT_TRUETYPE, ShapeBuffer,
    ShapePlan, Tag, USE_TABLE_BYTES, UseCategory, glyph_mask, guess_script_direction, tags,
    use_category,
};

fn gids(buf: &ShapeBuffer) -> Vec<u16> {
    buf.glyphs().iter().map(|g| g.gid.0).collect()
}

fn clusters(buf: &ShapeBuffer) -> Vec<u32> {
    buf.glyphs().iter().map(|g| g.cluster).collect()
}

fn cmap_zip(chars: &str, ids: &[u16]) -> Vec<(char, u16)> {
    chars.chars().zip(ids.iter().copied()).collect()
}

fn single_lu(from: u16, to: u16) -> Vec<u8> {
    build_lookup(1, 0, None, &[&gsub_single2(&[from], &[to])])
}

fn gsub_lig(first: u16, rest: &[u16], lig: u16) -> Vec<u8> {
    let mut sub = Vec::new();
    pu16(&mut sub, 1);
    pu16(&mut sub, 8);
    pu16(&mut sub, 1);
    pu16(&mut sub, 14);
    sub.extend_from_slice(&cov1(&[first]));
    pu16(&mut sub, 1);
    pu16(&mut sub, 4);
    pu16(&mut sub, lig);
    pu16(&mut sub, (rest.len() + 1) as u16);
    for &r in rest {
        pu16(&mut sub, r);
    }
    sub
}

fn lig_lu(first: u16, rest: &[u16], lig: u16) -> Vec<u8> {
    build_lookup(4, 0, None, &[&gsub_lig(first, rest, lig)])
}

fn gpos_single_xadv(gid: u16, dx: i16) -> Vec<u8> {
    let mut sub = Vec::new();
    pu16(&mut sub, 1);
    pu16(&mut sub, 8);
    pu16(&mut sub, 0x0004); // XAdvance
    pi16(&mut sub, dx);
    sub.extend_from_slice(&cov1(&[gid]));
    build_lookup(1, 0, None, &[&sub])
}

fn build_layout_script(script: Tag, features: &[(Tag, &[u16])], lookups: &[Vec<u8>]) -> Vec<u8> {
    let mut data = build_layout(features, lookups, None);
    data[12..16].copy_from_slice(&script.to_bytes());
    data
}

fn font_with(num_glyphs: u16, cmap: &[(char, u16)], extra: Vec<(Tag, Vec<u8>)>) -> Vec<u8> {
    let mut tables = base_tables(num_glyphs, cmap, &[]);
    tables.extend(extra);
    build_sfnt(SFNT_TRUETYPE, tables)
}

fn plan(font: &FontRef<'_>, script: Tag, dir: Direction, feats: &[FeatureSetting]) -> ShapePlan {
    ShapePlan::new(font, script, None, dir, feats, &[]).unwrap()
}

fn shape_gids(font: &FontRef<'_>, p: &ShapePlan, text: &str, buf: &mut ShapeBuffer) -> Vec<u16> {
    p.shape(font, text, &[], buf).unwrap();
    gids(buf)
}

#[test]
fn use_script_routing_and_existing_shapers_preserved() {
    let use_tags = [
        tags::ADLM,
        tags::BALI,
        tags::BATK,
        tags::BRAH,
        tags::BUGI,
        tags::BUHD,
        tags::CAKM,
        tags::CHAM,
        tags::EGYP,
        tags::GRAN,
        tags::HANO,
        tags::JAVA,
        tags::KALI,
        tags::KAWI,
        tags::KHAR,
        tags::KHOJ,
        tags::KTHI,
        tags::LANA,
        tags::LEPC,
        tags::LIMB,
        tags::MAHJ,
        tags::MAKA,
        tags::MAND,
        tags::MODI,
        tags::MONG,
        tags::MTEI,
        tags::MULT,
        tags::NEWA,
        tags::NKO,
        tags::PHAG,
        tags::PLRD,
        tags::RJNG,
        tags::SAUR,
        tags::SHRD,
        tags::SIDD,
        tags::SIND,
        tags::SUND,
        tags::SYLO,
        tags::TAGB,
        tags::TAKR,
        tags::TALE,
        tags::TAVT,
        tags::TFNG,
        tags::TGLG,
        tags::TIRH,
        Tag::new(*b"ahom"),
        Tag::new(*b"bhks"),
        Tag::new(*b"diak"),
        Tag::new(*b"dogr"),
        Tag::new(*b"dupl"),
        Tag::new(*b"elym"),
        Tag::new(*b"gong"),
        Tag::new(*b"gonm"),
        Tag::new(*b"gukh"),
        Tag::new(*b"hmng"),
        Tag::new(*b"hmnp"),
        Tag::new(*b"kits"),
        Tag::new(*b"krai"),
        Tag::new(*b"mani"),
        Tag::new(*b"marc"),
        Tag::new(*b"medf"),
        Tag::new(*b"nagm"),
        Tag::new(*b"nand"),
        Tag::new(*b"ougr"),
        Tag::new(*b"phlp"),
        Tag::new(*b"rohg"),
        Tag::new(*b"sogd"),
        Tag::new(*b"sogo"),
        Tag::new(*b"soyo"),
        Tag::new(*b"sunu"),
        Tag::new(*b"tayo"),
        Tag::new(*b"tutg"),
        Tag::new(*b"wcho"),
        Tag::new(*b"yezi"),
        Tag::new(*b"zanb"),
        // Indic v3 tags (`indy3`)
        Tag::new(*b"bng3"),
        Tag::new(*b"dev3"),
        Tag::new(*b"gjr3"),
        Tag::new(*b"gur3"),
        Tag::new(*b"knd3"),
        Tag::new(*b"mlm3"),
        Tag::new(*b"ory3"),
        Tag::new(*b"tel3"),
        Tag::new(*b"tml3"),
    ];
    for tag in use_tags {
        assert_eq!(ComplexShaper::from_script(tag), ComplexShaper::Use, "{tag}");
    }

    // Existing dedicated shapers and Sinhala/Tibetan remain unchanged.
    assert_eq!(
        ComplexShaper::from_script(tags::ARAB),
        ComplexShaper::Arabic { syriac: false }
    );
    assert_eq!(
        ComplexShaper::from_script(tags::SYRC),
        ComplexShaper::Arabic { syriac: true }
    );
    assert_eq!(
        ComplexShaper::from_script(tags::HEBR),
        ComplexShaper::Hebrew
    );
    assert_eq!(
        ComplexShaper::from_script(tags::HANG),
        ComplexShaper::Hangul
    );
    assert_eq!(
        ComplexShaper::from_script(tags::JAMO),
        ComplexShaper::Hangul
    );
    assert_eq!(
        ComplexShaper::from_script(tags::DEV2),
        ComplexShaper::Indic {
            script: IndicScript::Devanagari,
            is_v2: true
        }
    );
    assert_eq!(
        ComplexShaper::from_script(tags::SINH),
        ComplexShaper::Indic {
            script: IndicScript::Sinhala,
            is_v2: true
        }
    );
    assert_eq!(
        ComplexShaper::from_script(tags::THAI),
        ComplexShaper::ThaiLao { is_lao: false }
    );
    assert_eq!(
        ComplexShaper::from_script(tags::LAO),
        ComplexShaper::ThaiLao { is_lao: true }
    );
    assert_eq!(ComplexShaper::from_script(tags::KHMR), ComplexShaper::Khmer);
    assert_eq!(
        ComplexShaper::from_script(tags::MYM2),
        ComplexShaper::Myanmar { is_v2: true }
    );
    assert_eq!(
        ComplexShaper::from_script(tags::MYMR),
        ComplexShaper::Myanmar { is_v2: false }
    );
    assert_eq!(
        ComplexShaper::from_script(tags::TIBT),
        ComplexShaper::Tibetan
    );
    for dflt in [
        tags::DFLT,
        tags::LATN,
        Tag::new(*b"grek"),
        Tag::new(*b"cyrl"),
        Tag::new(*b"hani"),
    ] {
        assert_eq!(ComplexShaper::from_script(dflt), ComplexShaper::Default);
    }

    assert_eq!(
        guess_script_direction("\u{A98F}"),
        (tags::JAVA, Direction::Ltr)
    );
    assert_eq!(
        guess_script_direction("\u{1B13}"),
        (tags::BALI, Direction::Ltr)
    );
    assert_eq!(
        guess_script_direction("\u{07CA}"),
        (tags::NKO, Direction::Rtl)
    );
    assert_eq!(
        guess_script_direction("\u{1E900}"),
        (tags::ADLM, Direction::Rtl)
    );
}

#[test]
fn use_category_table_size_and_spot_checks() {
    assert_eq!(USE_TABLE_BYTES, 5_199);
    assert!(USE_TABLE_BYTES <= 12 * 1024);

    let cases = [
        // Javanese
        ('\u{A98F}', UseCategory::B),
        ('\u{A9BA}', UseCategory::VPre),
        ('\u{A9B4}', UseCategory::VPst),
        ('\u{A9C0}', UseCategory::H),
        ('\u{A9BD}', UseCategory::MBlw),
        // Balinese
        ('\u{1B13}', UseCategory::B),
        ('\u{1B3E}', UseCategory::VPre),
        ('\u{1B35}', UseCategory::VPst),
        ('\u{1B44}', UseCategory::H),
        ('\u{1B03}', UseCategory::FAbv),
        // Buginese
        ('\u{1A00}', UseCategory::B),
        ('\u{1A19}', UseCategory::VPre),
        ('\u{1A1A}', UseCategory::VPst),
        ('\u{1A1B}', UseCategory::VAbv),
        // Tai Tham
        ('\u{1A20}', UseCategory::B),
        ('\u{1A60}', UseCategory::Sk),
        ('\u{1A6E}', UseCategory::VPre),
        ('\u{1A55}', UseCategory::MPre),
        ('\u{1A56}', UseCategory::MBlw),
        // Cham
        ('\u{AA00}', UseCategory::B),
        ('\u{AA2F}', UseCategory::VPre),
        ('\u{AA34}', UseCategory::MPre),
        // Grantha
        ('\u{11315}', UseCategory::B),
        ('\u{11347}', UseCategory::VPre),
        ('\u{1134D}', UseCategory::H),
        ('\u{1133E}', UseCategory::VPst),
        ('\u{113D1}', UseCategory::R),
        // Chakma
        ('\u{11107}', UseCategory::B),
        ('\u{1112C}', UseCategory::VPre),
        ('\u{11133}', UseCategory::Is),
        ('\u{11134}', UseCategory::CmAbv),
        // Lepcha
        ('\u{1C00}', UseCategory::B),
        ('\u{1C24}', UseCategory::Sub),
        ('\u{1C27}', UseCategory::VPre),
        ('\u{1C34}', UseCategory::VmPre),
        ('\u{1C35}', UseCategory::VmPre),
        // Egyptian Hieroglyphs, Brahmi numerals, Batak, shared markers
        ('\u{13000}', UseCategory::G),
        ('\u{13430}', UseCategory::J),
        ('\u{13437}', UseCategory::Sb),
        ('\u{13438}', UseCategory::Se),
        ('\u{11052}', UseCategory::N),
        ('\u{1107F}', UseCategory::Hn),
        ('\u{1BF2}', UseCategory::Rk),
        ('\u{11003}', UseCategory::Cs),
        ('\u{0DCA}', UseCategory::Hvm),
        ('\u{25CC}', UseCategory::B),
        ('\u{034F}', UseCategory::Cgj),
        ('\u{200D}', UseCategory::Cgj),
        ('\u{200C}', UseCategory::Zwnj),
        ('\u{2060}', UseCategory::Wj),
        ('\u{00A0}', UseCategory::Gb),
        ('\u{00B2}', UseCategory::FmPst),
        (' ', UseCategory::O),
        ('\u{10FFFF}', UseCategory::O),
    ];
    for (ch, expected) in cases {
        assert_eq!(use_category(ch), expected, "U+{:04X}", ch as u32);
    }
}

#[test]
fn use_prebase_vmpre_mpre_pref_and_halant_reordering() {
    // Javanese ka=1, ta=2, taling=3 (VPre), dirga_mure=4 (VPre), pangkon=5 (H),
    // Lepcha VMPre U+1C34=6, Tai Tham MPre U+1A55=7, ASCII 'a'=8 (O), dotted=9.
    let cmap = cmap_zip(
        "\u{A98F}\u{A9A0}\u{A9BA}\u{A9BB}\u{A9C0}\u{1C34}\u{1A55}a\u{25CC}",
        &[1, 2, 3, 4, 5, 6, 7, 8, 9],
    );
    let plain_bytes = font_with(32, &cmap, vec![]);
    let fp = FontRef::from_data(&plain_bytes).unwrap();
    let pp = plan(&fp, tags::JAVA, Direction::Ltr, &[]);
    let mut buf = ShapeBuffer::new();

    // Standard VPre reorders before base and merges clusters.
    assert_eq!(shape_gids(&fp, &pp, "\u{A98F}\u{A9BA}", &mut buf), [3, 1]);
    assert_eq!(clusters(&buf), [0, 0]);

    // Two consecutive VPres rotate left one by one (matches harfrust).
    assert_eq!(
        shape_gids(&fp, &pp, "\u{A98F}\u{A9BA}\u{A9BB}", &mut buf),
        [4, 3, 1]
    );
    assert_eq!(clusters(&buf), [0, 0, 0]);

    // VMPre reorders before base.
    assert_eq!(shape_gids(&fp, &pp, "\u{A98F}\u{1C34}", &mut buf), [6, 1]);
    assert_eq!(clusters(&buf), [0, 0]);

    // Symbol cluster (O + VPre) reorders without inserting a dotted circle.
    assert_eq!(shape_gids(&fp, &pp, "a\u{A9BA}", &mut buf), [3, 8]);
    assert_eq!(clusters(&buf), [0, 0]);

    // Unligated halant stops VPre from crossing it.
    assert_eq!(
        shape_gids(&fp, &pp, "\u{A98F}\u{A9C0}\u{A9A0}\u{A9BA}", &mut buf),
        [1, 5, 3, 2]
    );
    assert_eq!(clusters(&buf), [0, 3, 6, 6]);

    // MPre without `pref` substitution stays in place (matches harfrust / USE spec).
    assert_eq!(shape_gids(&fp, &pp, "\u{A98F}\u{1A55}", &mut buf), [1, 7]);
    assert_eq!(clusters(&buf), [0, 3]);

    // With GSUB:
    // 0 (ccmp): taling(3) -> [20, 21] (MultipleSubst: only first component lig_comp=0 reorders)
    // 1 (ccmp): MPre(7) -> 22 (must NOT trigger record_pref; flags are cleared before pref)
    // 2 (pref): MPre_2(22) -> 23 (triggers record_pref -> VPre, reorders before base)
    // 3 (pref): pangkon(5) + ta(2) -> 24 (ligature pref -> VPre, reorders before base)
    // 4 (blwf): pangkon(5) + ka(1) -> 25 (ligated halant lets VPre cross to front)
    let mult_sub = gsub_multiple(3, &[20, 21]);
    let lookups = vec![
        build_lookup(2, 0, None, &[&mult_sub]),
        single_lu(7, 22),
        single_lu(22, 23),
        lig_lu(5, &[2], 24),
        lig_lu(5, &[1], 25),
    ];
    let gsub = build_layout_script(
        tags::JAVA,
        &[
            (tags::CCMP, &[0, 1]),
            (tags::PREF, &[2, 3]),
            (tags::BLWF, &[4]),
        ],
        &lookups,
    );
    let ot_bytes = font_with(32, &cmap, vec![(tags::GSUB, gsub)]);
    let fo = FontRef::from_data(&ot_bytes).unwrap();
    let po = plan(&fo, tags::JAVA, Direction::Ltr, &[]);

    assert_eq!(
        shape_gids(&fo, &po, "\u{A98F}\u{A9BA}", &mut buf),
        [20, 1, 21]
    );
    assert_eq!(shape_gids(&fo, &po, "\u{A98F}\u{1A55}", &mut buf), [23, 1]);
    assert_eq!(
        shape_gids(&fo, &po, "\u{A98F}\u{A9C0}\u{A9A0}", &mut buf),
        [24, 1]
    );
    assert_eq!(
        shape_gids(&fo, &po, "\u{A9A0}\u{A9C0}\u{A98F}\u{A9BB}", &mut buf),
        [4, 2, 25]
    );
    assert_eq!(clusters(&buf), [0, 0, 0]);

    // Disabling `pref` proves `ccmp` (7 -> 22) alone does NOT falsely promote 22 to VPre.
    let po_nopref = plan(
        &fo,
        tags::JAVA,
        Direction::Ltr,
        &[FeatureSetting::off(tags::PREF)],
    );
    assert_eq!(
        shape_gids(&fo, &po_nopref, "\u{A98F}\u{1A55}", &mut buf),
        [1, 22]
    );
}

#[test]
fn use_rphf_mask_recording_and_repha_reordering() {
    // Grantha: ra=1 (U+11330 B), virama=2 (U+1134D H), ka=3 (U+11315 B), ee=4 (U+11347 VPre),
    // explicit repha=5 (U+113D1 R), ta=6 (U+11324 B).
    let cmap = cmap_zip(
        "\u{11330}\u{1134D}\u{11315}\u{11347}\u{113D1}\u{11324}",
        &[1, 2, 3, 4, 5, 6],
    );
    let lookups = vec![lig_lu(1, &[2], 20)]; // rphf: ra + virama -> repha(20)
    let gsub = build_layout_script(tags::GRAN, &[(tags::RPHF, &[0])], &lookups);
    let bytes = font_with(32, &cmap, vec![(tags::GSUB, gsub)]);
    let font = FontRef::from_data(&bytes).unwrap();
    let p = plan(&font, tags::GRAN, Direction::Ltr, &[]);
    let mut buf = ShapeBuffer::new();

    // Explicit R + ka + ee -> [ee, ka, R]; only R (initial 1 glyph) received RPHF mask.
    assert_eq!(
        shape_gids(&font, &p, "\u{113D1}\u{11315}\u{11347}", &mut buf),
        [4, 3, 5]
    );
    assert_eq!(clusters(&buf), [0, 0, 0]);
    assert_eq!(buf.mask(0).unwrap() & glyph_mask::RPHF, 0);
    assert_eq!(buf.mask(1).unwrap() & glyph_mask::RPHF, 0);
    assert_ne!(buf.mask(2).unwrap() & glyph_mask::RPHF, 0);

    // Initial ra + virama + ka + ee -> rphf ligates ra+virama -> 20, record_rphf marks R,
    // reordered to [ee, ka, 20].
    assert_eq!(
        shape_gids(&font, &p, "\u{11330}\u{1134D}\u{11315}\u{11347}", &mut buf),
        [4, 3, 20]
    );
    assert_eq!(clusters(&buf), [0, 0, 0]);

    // `rphf` mask covers only the first 3 glyphs of a syllable, so `ra + virama` at indices 4..5
    // inside `ta virama ka virama ra virama ka` does NOT ligate.
    assert_eq!(
        shape_gids(
            &font,
            &p,
            "\u{11324}\u{1134D}\u{11315}\u{1134D}\u{11330}\u{1134D}\u{11315}",
            &mut buf
        ),
        [6, 2, 3, 2, 1, 2, 3]
    );

    // Turning `rphf` off leaves `ra + virama` unligated and sets no RPHF mask bits.
    let p_off = plan(
        &font,
        tags::GRAN,
        Direction::Ltr,
        &[FeatureSetting::off(tags::RPHF)],
    );
    assert_eq!(
        shape_gids(&font, &p_off, "\u{113D1}\u{11315}", &mut buf),
        [3, 5]
    );
    assert!(buf.masks().iter().all(|&m| (m & glyph_mask::RPHF) == 0));
}

#[test]
fn use_syllables_isolation_dotted_circles_and_transparency() {
    // ka=1 (A98F B), ta=2 (A9A0 B), e=3 (A9BA VPre), sk=4 (1A60 Sk), rk=5 (1BF2 RK),
    // is=6 (11133 IS), r=7 (113D1 R), n1=8 (11052 N), hn=9 (1107F HN), n2=10 (11053 N),
    // cs=11 (11003 CS), fmpst=12 (00B2 FMPst), cgj=13 (034F CGJ), zwnj=14 (200C ZWNJ),
    // dotted=15 (25CC B).
    let cmap = cmap_zip(
        "\u{A98F}\u{A9A0}\u{A9BA}\u{1A60}\u{1BF2}\u{11133}\u{113D1}\u{11052}\u{1107F}\u{11053}\u{11003}\u{00B2}\u{034F}\u{200C}\u{25CC}",
        &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
    );
    let lookups = vec![
        lig_lu(3, &[2], 20), // cjct: e + ta (must NOT cross standard syllable boundary)
        lig_lu(5, &[2], 21), // cjct: rk + ta (must NOT cross virama-terminated boundary)
        lig_lu(4, &[2], 22), // cjct: sk + ta (MUST succeed inside `(Sk B)*` of standard cluster)
        lig_lu(4, &[8], 25), // cjct: sk + n1 (must NOT cross sakot-terminated boundary)
        lig_lu(8, &[9, 10], 23), // cjct: n1 + hn + n2 (MUST succeed inside one numeral cluster)
        lig_lu(14, &[2], 24), // cjct: zwnj + ta (must NOT cross when ZWNJ ends syllable)
    ];
    let gsub = build_layout_script(tags::JAVA, &[(tags::CJCT, &[0, 1, 2, 3, 4, 5])], &lookups);
    let bytes = font_with(32, &cmap, vec![(tags::GSUB, gsub)]);
    let font = FontRef::from_data(&bytes).unwrap();
    let p = plan(&font, tags::JAVA, Direction::Ltr, &[]);
    let mut buf = ShapeBuffer::new();

    // Two standard syllables stay isolated during `cjct`.
    assert_eq!(
        shape_gids(&font, &p, "\u{A98F}\u{A9BA}\u{A9A0}", &mut buf),
        [3, 1, 2]
    );
    // Virama-terminated (RK) ends syllable 1 with no dotted circle.
    assert_eq!(
        shape_gids(&font, &p, "\u{A98F}\u{1BF2}\u{A9A0}", &mut buf),
        [1, 5, 2]
    );
    // `B VPre Sk B` stays one standard cluster (`(Sk B)*` in `complex_syllable_middle`),
    // while `B VPre Sk` (not followed by `B`) is a sakot-terminated cluster with no dotted circle.
    assert_eq!(
        shape_gids(&font, &p, "\u{A98F}\u{A9BA}\u{1A60}\u{A9A0}", &mut buf),
        [3, 1, 22]
    );
    assert_eq!(
        shape_gids(&font, &p, "\u{A98F}\u{A9BA}\u{1A60}\u{11052}", &mut buf),
        [3, 1, 4, 8]
    );
    // Numeral cluster stays together in one syllable; number-joiner-terminated has no dotted circle.
    assert_eq!(
        shape_gids(&font, &p, "\u{11052}\u{1107F}\u{11053}", &mut buf),
        [23]
    );
    assert_eq!(
        shape_gids(&font, &p, "\u{11052}\u{1107F}", &mut buf),
        [8, 9]
    );
    // NonCluster (CS, standalone FMPst) gets NO dotted circle.
    assert_eq!(shape_gids(&font, &p, "\u{11003}", &mut buf), [11]);
    assert_eq!(shape_gids(&font, &p, "\u{00B2}", &mut buf), [12]);
    // Virama-terminated `R ka IS` moves R after ka, before IS (no dotted circle).
    assert_eq!(
        shape_gids(&font, &p, "\u{113D1}\u{A98F}\u{11133}", &mut buf),
        [1, 7, 6]
    );

    // CGJ and ZWNJ before a Unicode mark (U+A9BA) are transparent; ZWNJ before base splits.
    assert_eq!(
        shape_gids(&font, &p, "\u{A98F}\u{034F}\u{A9BA}", &mut buf),
        [3, 1, 13]
    );
    assert_eq!(
        shape_gids(&font, &p, "\u{A98F}\u{200C}\u{A9BA}", &mut buf),
        [3, 1, 14]
    );
    assert_eq!(
        shape_gids(&font, &p, "\u{A98F}\u{200C}\u{A9A0}", &mut buf),
        [1, 14, 2]
    );
    // Leading CGJ gets its own NonCluster syllable (no dotted circle inserted).
    assert_eq!(shape_gids(&font, &p, "\u{034F}\u{A98F}", &mut buf), [13, 1]);

    // Broken clusters insert U+25CC (after leading R) and then reorder.
    assert_eq!(shape_gids(&font, &p, "\u{A9BA}", &mut buf), [3, 15]);
    assert_eq!(
        shape_gids(&font, &p, "\u{113D1}\u{A9BA}", &mut buf),
        [3, 15, 7]
    );
    assert_eq!(shape_gids(&font, &p, "\u{1107F}", &mut buf), [15, 9]);
    // Input already starting with U+25CC is a StandardCluster (no duplicate dotted circle).
    assert_eq!(shape_gids(&font, &p, "\u{25CC}\u{A9BA}", &mut buf), [3, 15]);

    // Without U+25CC mapped, broken clusters skip insertion cleanly (no .notdef).
    let no_dc_bytes = font_with(16, &cmap_zip("\u{A9BA}", &[3]), vec![]);
    let f_nodc = FontRef::from_data(&no_dc_bytes).unwrap();
    let p_nodc = plan(&f_nodc, tags::JAVA, Direction::Ltr, &[]);
    assert_eq!(shape_gids(&f_nodc, &p_nodc, "\u{A9BA}", &mut buf), [3]);
}

#[test]
fn use_stages_topographical_arabic_joining_gpos_and_split_marks() {
    // Balinese ka=1 (1B13), e=2 (1B3E VPre), tedong=3 (1B35 VPst), o=4 (1B40 -> 1B3E+1B35),
    // hieroglyph g=5 (13000 G), cs=6 (11003 CS).
    let cmap = cmap_zip(
        "\u{1B13}\u{1B3E}\u{1B35}\u{1B40}\u{13000}\u{11003}",
        &[1, 2, 3, 4, 5, 6],
    );
    let lookups = vec![
        single_lu(1, 10),      // isol
        single_lu(1, 11),      // init
        single_lu(1, 12),      // medi
        single_lu(1, 13),      // fina
        lig_lu(2, &[10], 20),  // pres: sees reordered [e, ka_isol] AFTER topo pause
        lig_lu(11, &[13], 21), // liga: crosses cleared syllable boundary
        single_lu(5, 30),      // isol on hieroglyph (must NOT fire)
        single_lu(6, 31),      // isol on NonCluster (must NOT fire)
    ];
    let gsub = build_layout_script(
        tags::BALI,
        &[
            (tags::ISOL, &[0, 6, 7]),
            (tags::INIT, &[1]),
            (tags::MEDI, &[2]),
            (tags::FINA, &[3]),
            (tags::PRES, &[4]),
            (tags::LIGA, &[5]),
        ],
        &lookups,
    );
    let gpos_lu = vec![gpos_single_xadv(20, 75)];
    let gpos = build_layout_script(tags::BALI, &[(tags::DIST, &[0])], &gpos_lu);
    let bytes = font_with(40, &cmap, vec![(tags::GSUB, gsub), (tags::GPOS, gpos)]);
    let font = FontRef::from_data(&bytes).unwrap();
    let p = plan(&font, tags::BALI, Direction::Ltr, &[]);
    let mut buf = ShapeBuffer::new();

    // Split mark U+1B40 -> 1B3E + 1B35, 1B3E reorders before ka, ka -> isol(10),
    // pres ligates [2, 10] -> 20, GPOS `dist` adds +75 to gid 20 (500 -> 575).
    assert_eq!(shape_gids(&font, &p, "\u{1B13}\u{1B40}", &mut buf), [20, 3]);
    assert_eq!(clusters(&buf), [0, 0]);
    assert!(approx(buf.glyphs()[0].x_advance, 575.0));

    // Topographical forms across 3 syllables: init(11), medi(12), fina(13).
    assert_eq!(
        shape_gids(&font, &p, "\u{1B13}\u{1B13}\u{1B13}", &mut buf),
        [11, 12, 13]
    );
    // 2 syllables -> init(11), fina(13), then cross-syllable `liga` -> 21.
    assert_eq!(shape_gids(&font, &p, "\u{1B13}\u{1B13}", &mut buf), [21]);
    // Hieroglyph and NonCluster break topographical joining and stay unsubstituted.
    assert_eq!(shape_gids(&font, &p, "\u{13000}", &mut buf), [5]);
    assert_eq!(shape_gids(&font, &p, "\u{11003}", &mut buf), [6]);
    assert_eq!(
        shape_gids(&font, &p, "\u{1B13}\u{13000}\u{1B13}", &mut buf),
        [10, 5, 10]
    );

    // Split mark stays intact when a component (U+1B3E) is absent from cmap.
    let partial_bytes = font_with(16, &cmap_zip("\u{1B13}\u{1B40}", &[1, 4]), vec![]);
    let f_part = FontRef::from_data(&partial_bytes).unwrap();
    let p_part = plan(&f_part, tags::BALI, Direction::Ltr, &[]);
    assert_eq!(
        shape_gids(&f_part, &p_part, "\u{1B13}\u{1B40}", &mut buf),
        [4, 1]
    );

    // Arabic-joining USE script (N'Ko) uses Arabic joining masks (not syllable topographical
    // joining, so a space `O` leaves `U+07CA` isolated rather than initial) and RTL ordering.
    let nko_cmap = cmap_zip("\u{07CA}\u{07CB} ", &[1, 2, 3]);
    let nko_lu = vec![
        single_lu(1, 10), // init
        single_lu(2, 11), // fina
        single_lu(1, 12), // isol
    ];
    let nko_gsub = build_layout_script(
        tags::NKO,
        &[(tags::INIT, &[0]), (tags::FINA, &[1]), (tags::ISOL, &[2])],
        &nko_lu,
    );
    let nko_bytes = font_with(16, &nko_cmap, vec![(tags::GSUB, nko_gsub)]);
    let f_nko = FontRef::from_data(&nko_bytes).unwrap();
    let p_nko = plan(&f_nko, tags::NKO, Direction::Rtl, &[]);
    assert_eq!(p_nko.complex_shaper(), ComplexShaper::Use);
    assert_eq!(
        shape_gids(&f_nko, &p_nko, "\u{07CA}\u{07CB}", &mut buf),
        [11, 10]
    );
    assert_eq!(shape_gids(&f_nko, &p_nko, "\u{07CA} ", &mut buf), [3, 12]);

    // Empty input and ShapeBuffer capacity reuse.
    assert!(shape_gids(&font, &p, "", &mut buf).is_empty());
    let cap = buf.capacity();
    let _ = shape_gids(&font, &p, "\u{1B13}\u{1B40}", &mut buf);
    assert_eq!(buf.capacity(), cap);
}

fn build_gdef_classes(classes: &[u16]) -> Vec<u8> {
    let gcd = classdef1(1, classes);
    let mut out = Vec::new();
    for v in [1u16, 0, 12, 0, 0, 0] {
        pu16(&mut out, v);
    }
    out.extend_from_slice(&gcd);
    out
}

fn build_multi_script_gsub(scripts: &[(Tag, u16)], lookups: &[Vec<u8>]) -> Vec<u8> {
    let mut sorted = scripts.to_vec();
    sorted.sort_unstable_by_key(|(t, _)| t.to_u32());
    let mut sl = Vec::new();
    pu16(&mut sl, sorted.len() as u16);
    let st_base = 2 + sorted.len() * 6;
    for (i, (tag, _)) in sorted.iter().enumerate() {
        sl.extend_from_slice(&tag.to_bytes());
        pu16(&mut sl, (st_base + i * 4) as u16);
    }
    let ls_base = st_base + sorted.len() * 4;
    for i in 0..sorted.len() {
        pu16(&mut sl, (ls_base - (st_base + i * 4) + i * 8) as u16);
        pu16(&mut sl, 0);
    }
    for &(_, feat_idx) in &sorted {
        pu16(&mut sl, 0);
        pu16(&mut sl, 0xFFFF);
        pu16(&mut sl, 1);
        pu16(&mut sl, feat_idx);
    }
    let mut fl = Vec::new();
    pu16(&mut fl, lookups.len() as u16);
    let f_base = 2 + lookups.len() * 6;
    for i in 0..lookups.len() {
        fl.extend_from_slice(b"ccmp");
        pu16(&mut fl, (f_base + i * 6) as u16);
    }
    for i in 0..lookups.len() {
        pu16(&mut fl, 0);
        pu16(&mut fl, 1);
        pu16(&mut fl, i as u16);
    }
    let mut ll = Vec::new();
    pu16(&mut ll, lookups.len() as u16);
    let mut l_off = 2 + lookups.len() * 2;
    for l in lookups {
        pu16(&mut ll, l_off as u16);
        l_off += l.len();
    }
    for l in lookups {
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
}

#[test]
fn use_mongolian_fvs_and_early_gdef_mark_zeroing() {
    // Mongolian a=1 (1820), fvs1=2 (180B), fvs4=3 (180F), e=4 (1821).
    let cmap = cmap_zip("\u{1820}\u{180B}\u{180F}\u{1821}", &[1, 2, 3, 4]);
    let lookups = vec![
        lig_lu(1, &[2], 10), // init: a + fvs1 -> 10 (requires both glyphs to carry INIT)
        lig_lu(1, &[3], 11), // init: a + fvs4 -> 11
        single_lu(4, 12),    // fina: e -> 12
    ];
    let gsub = build_layout_script(
        tags::MONG,
        &[(tags::INIT, &[0, 1]), (tags::FINA, &[2])],
        &lookups,
    );
    let bytes = font_with(16, &cmap, vec![(tags::GSUB, gsub)]);
    let font = FontRef::from_data(&bytes).unwrap();
    let p = plan(&font, tags::MONG, Direction::Ltr, &[]);
    let mut buf = ShapeBuffer::new();

    assert_eq!(
        shape_gids(&font, &p, "\u{1820}\u{180B}\u{1821}", &mut buf),
        [10, 12]
    );
    assert_eq!(
        shape_gids(&font, &p, "\u{1820}\u{180F}\u{1821}", &mut buf),
        [11, 12]
    );
    // Unconsumed FVS in isolated form copies ISOL from `a` and gets zero advance.
    assert_eq!(shape_gids(&font, &p, "\u{1820}\u{180B}", &mut buf), [1, 2]);
    assert_eq!(buf.mask(0).unwrap() & glyph_mask::ISOL, glyph_mask::ISOL);
    assert_eq!(buf.mask(1).unwrap() & glyph_mask::ISOL, glyph_mask::ISOL);
    assert!(approx(buf.glyphs()[1].x_advance, 0.0));

    // Early GDEF mark-width zeroing before GPOS (`ZeroWidthMarks::ByGdefEarly`).
    // gid 1 = Base (class 1), gid 2 = Mark (class 3); advances = [0, 500, 300].
    let m_cmap = cmap_zip("\u{A98F}\u{A9B6}", &[1, 2]);
    let gdef = build_gdef_classes(&[1, 3]);
    let gpos = build_layout_script(
        tags::JAVA,
        &[(tags::DIST, &[0])],
        &[gpos_single_xadv(2, 40)],
    );

    let mut t_gpos = base_tables(8, &m_cmap, &[0, 500, 300]);
    t_gpos.push((tags::GDEF, gdef.clone()));
    t_gpos.push((tags::GPOS, gpos));
    let f_gpos_bytes = build_sfnt(SFNT_TRUETYPE, t_gpos);
    let f_gpos = FontRef::from_data(&f_gpos_bytes).unwrap();
    let p_gpos = plan(&f_gpos, tags::JAVA, Direction::Ltr, &[]);
    p_gpos
        .shape(&f_gpos, "\u{A98F}\u{A9B6}", &[], &mut buf)
        .unwrap();
    assert!(approx(buf.glyphs()[0].x_advance, 500.0));
    assert!(approx(buf.glyphs()[1].x_advance, 40.0));
    assert!(approx(buf.glyphs()[1].x_offset, 0.0));

    // Without GPOS in LTR, zeroing also shifts mark x_offset by -x_advance (-300).
    let mut t_plain = base_tables(8, &m_cmap, &[0, 500, 300]);
    t_plain.push((tags::GDEF, gdef));
    let f_plain_bytes = build_sfnt(SFNT_TRUETYPE, t_plain);
    let f_plain = FontRef::from_data(&f_plain_bytes).unwrap();
    let p_plain = plan(&f_plain, tags::JAVA, Direction::Ltr, &[]);
    p_plain
        .shape(&f_plain, "\u{A98F}\u{A9B6}", &[], &mut buf)
        .unwrap();
    assert!(approx(buf.glyphs()[1].x_advance, 0.0));
    assert!(approx(buf.glyphs()[1].x_offset, -300.0));

    // Non-USE script (`latn`) keeps mark advance untouched.
    let p_latn = plan(&f_plain, tags::LATN, Direction::Ltr, &[]);
    p_latn
        .shape(&f_plain, "\u{A98F}\u{A9B6}", &[], &mut buf)
        .unwrap();
    assert!(approx(buf.glyphs()[1].x_advance, 300.0));
}

#[test]
fn use_cgj_syllable_cap_dflt_fallback_and_rtla_order() {
    // Base + 300 CGJs splits at MAX_SYLLABLE_LEN (256); `rphf` marks indices 0..3 and 256..259.
    let cmap = cmap_zip("\u{A98F}\u{034F}\u{A9BA}\u{25CC}", &[1, 2, 3, 4]);
    let gsub = build_layout_script(tags::JAVA, &[(tags::RPHF, &[0])], &[single_lu(10, 11)]);
    let bytes = font_with(16, &cmap, vec![(tags::GSUB, gsub)]);
    let font = FontRef::from_data(&bytes).unwrap();
    let p = plan(&font, tags::JAVA, Direction::Ltr, &[]);
    let mut buf = ShapeBuffer::new();

    let mut base_cgj = String::from("\u{A98F}");
    for _ in 0..300 {
        base_cgj.push('\u{034F}');
    }
    base_cgj.push('\u{A9BA}');
    p.shape(&font, &base_cgj, &[], &mut buf).unwrap();
    assert_eq!(buf.glyphs()[0].gid.0, 1);
    assert_ne!(buf.mask(0).unwrap() & glyph_mask::RPHF, 0);
    assert_eq!(buf.mask(255).unwrap() & glyph_mask::RPHF, 0);
    assert_ne!(buf.mask(256).unwrap() & glyph_mask::RPHF, 0);
    // Trailing VPre sits past index 256 so it becomes its own broken cluster [VPre, dotted].
    let tail = gids(&buf);
    assert_eq!(&tail[tail.len() - 2..], &[3, 4]);

    let lead_cgj = "\u{034F}".repeat(300);
    p.shape(&font, &lead_cgj, &[], &mut buf).unwrap();
    assert_ne!(buf.mask(0).unwrap() & glyph_mask::RPHF, 0);
    assert_eq!(buf.mask(255).unwrap() & glyph_mask::RPHF, 0);
    assert_ne!(buf.mask(256).unwrap() & glyph_mask::RPHF, 0);

    // DFLT-only GSUB falls back from USE to Default (no VPre reordering).
    let dflt_gsub = build_layout(&[(tags::CCMP, &[0])], &[single_lu(10, 11)], None);
    let dflt_bytes = font_with(16, &cmap, vec![(tags::GSUB, dflt_gsub)]);
    let f_dflt = FontRef::from_data(&dflt_bytes).unwrap();
    let p_dflt = plan(&f_dflt, tags::JAVA, Direction::Ltr, &[]);
    assert_eq!(p_dflt.complex_shaper(), ComplexShaper::Default);
    assert_eq!(
        shape_gids(&f_dflt, &p_dflt, "\u{A98F}\u{A9BA}", &mut buf),
        [1, 3]
    );

    // `rtla` (stage 0, higher lookup index 1) runs before syllable setup and before `ccmp`
    // (stage 1, lookup index 0), so it can ligate across two N'Ko syllables while `ccmp` cannot.
    let nko_cmap = cmap_zip("\u{07CA}\u{07CB}", &[1, 2]);
    let nko_lu = vec![lig_lu(1, &[2], 20), lig_lu(1, &[2], 30)];
    let nko_gsub = build_layout_script(
        tags::NKO,
        &[(tags::CCMP, &[0]), (tags::RTLA, &[1])],
        &nko_lu,
    );
    let f_rtla_bytes = font_with(36, &nko_cmap, vec![(tags::GSUB, nko_gsub)]);
    let f_rtla = FontRef::from_data(&f_rtla_bytes).unwrap();
    let p_rtla = plan(&f_rtla, tags::NKO, Direction::Rtl, &[]);
    assert_eq!(
        shape_gids(&f_rtla, &p_rtla, "\u{07CA}\u{07CB}", &mut buf),
        [30]
    );
    let p_nortla = plan(
        &f_rtla,
        tags::NKO,
        Direction::Rtl,
        &[FeatureSetting::off(tags::RTLA)],
    );
    assert_eq!(
        shape_gids(&f_rtla, &p_nortla, "\u{07CA}\u{07CB}", &mut buf),
        [2, 1]
    );
}

#[test]
fn use_indic_v3_resolution_and_vowel_constraints() {
    let dev3 = Tag::new(*b"dev3");
    let cmap = cmap_zip("\u{0915}\u{0930}\u{094D}\u{0907}\u{25CC}", &[1, 2, 3, 4, 5]);
    let lookups = vec![
        single_lu(1, 10),
        single_lu(1, 20),
        single_lu(1, 30),
        single_lu(1, 40),
    ];

    // `dev3` > `dev2` > `deva` > `DFLT` when resolving `DEV2`.
    let gsub_all = build_multi_script_gsub(
        &[(tags::DFLT, 3), (dev3, 0), (tags::DEV2, 1), (tags::DEVA, 2)],
        &lookups,
    );
    let f_all_bytes = font_with(48, &cmap, vec![(tags::GSUB, gsub_all)]);
    let f_all = FontRef::from_data(&f_all_bytes).unwrap();
    let p_v3 = plan(&f_all, tags::DEV2, Direction::Ltr, &[]);
    assert_eq!(p_v3.script(), dev3);
    assert_eq!(p_v3.complex_shaper(), ComplexShaper::Use);
    let mut buf = ShapeBuffer::new();
    assert_eq!(shape_gids(&f_all, &p_v3, "\u{0915}", &mut buf), [10]);
    // Explicit v1 request (`DEVA`) stays on Indic v1 even when `dev3` exists.
    let p_v1 = plan(&f_all, tags::DEVA, Direction::Ltr, &[]);
    assert_eq!(p_v1.script(), tags::DEVA);
    assert_eq!(
        p_v1.complex_shaper(),
        ComplexShaper::Indic {
            script: IndicScript::Devanagari,
            is_v2: false
        }
    );
    // Devanagari v3 triple constraint `U+0930 U+094D U+0907` inserts `U+25CC` before `U+0907`.
    assert_eq!(
        shape_gids(&f_all, &p_v3, "\u{0930}\u{094D}\u{0907}", &mut buf),
        [2, 3, 5, 4]
    );

    // Without `dev3`, explicit `dev3` falls back to `dev2` (Indic v2).
    let gsub_v2 = build_multi_script_gsub(&[(tags::DEV2, 1), (tags::DEVA, 2)], &lookups);
    let f_v2_bytes = font_with(48, &cmap, vec![(tags::GSUB, gsub_v2)]);
    let f_v2 = FontRef::from_data(&f_v2_bytes).unwrap();
    let p_fb = plan(&f_v2, dev3, Direction::Ltr, &[]);
    assert_eq!(p_fb.script(), tags::DEV2);
    assert_eq!(
        p_fb.complex_shaper(),
        ComplexShaper::Indic {
            script: IndicScript::Devanagari,
            is_v2: true
        }
    );

    // Brahmi pair `U+11005 U+11038` and Gujarati v3 overlapping `U+0A85 U+0AC5 U+0ABE`
    // (`VAbv` + `VPst` stays one valid syllable after consuming the first constrained pair, while
    // `U+0A95 U+0AC5 U+0ABE` triggers the second pair `(0x0AC5, 0x0ABE)`).
    let vc_cmap = cmap_zip(
        "\u{11005}\u{11038}\u{0A85}\u{0AC5}\u{0ABE}\u{25CC}\u{0A95}",
        &[1, 2, 3, 4, 5, 6, 7],
    );
    let f_vc_bytes = font_with(16, &vc_cmap, vec![]);
    let f_vc = FontRef::from_data(&f_vc_bytes).unwrap();
    let p_brah = plan(&f_vc, tags::BRAH, Direction::Ltr, &[]);
    assert_eq!(
        shape_gids(&f_vc, &p_brah, "\u{11005}\u{11038}", &mut buf),
        [1, 6, 2]
    );
    assert_eq!(clusters(&buf), [0, 4, 4]);
    let p_gjr3 = plan(&f_vc, Tag::new(*b"gjr3"), Direction::Ltr, &[]);
    assert_eq!(
        shape_gids(&f_vc, &p_gjr3, "\u{0A85}\u{0AC5}\u{0ABE}", &mut buf),
        [3, 6, 4, 5]
    );
    assert_eq!(
        shape_gids(&f_vc, &p_gjr3, "\u{0A95}\u{0AC5}\u{0ABE}", &mut buf),
        [7, 4, 6, 5]
    );

    // Missing `U+25CC` skips constraint insertion cleanly (no .notdef).
    let f_nodc_bytes = font_with(16, &cmap_zip("\u{11005}\u{11038}", &[1, 2]), vec![]);
    let f_nodc = FontRef::from_data(&f_nodc_bytes).unwrap();
    let p_nodc = plan(&f_nodc, tags::BRAH, Direction::Ltr, &[]);
    assert_eq!(
        shape_gids(&f_nodc, &p_nodc, "\u{11005}\u{11038}", &mut buf),
        [1, 2]
    );
}
