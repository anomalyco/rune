mod common;

#[cfg(feature = "aat")]
use common::{pi16, pu16, pu32};
use common::{base_tables, build_layout, build_lookup, build_sfnt, gsub_single2};
use rune_font::{
    DEFAULT_FEATURES, Direction, FontRef, GlyphId, SFNT_TRUETYPE, ShapeBuffer, ShapePlan, Tag, tags,
};

#[cfg(feature = "aat")]
fn aat_lookup8(first: u16, vals: &[u16]) -> Vec<u8> {
    let mut o = Vec::new();
    pu16(&mut o, 8);
    pu16(&mut o, first);
    pu16(&mut o, vals.len() as u16);
    for &v in vals {
        pu16(&mut o, v);
    }
    o
}

#[test]
fn direction_aliases_and_default_horizontal_features() {
    assert_eq!(Direction::LeftToRight, Direction::Ltr);
    assert_eq!(Direction::RightToLeft, Direction::Rtl);
    assert!(!Direction::LeftToRight.is_rtl());
    assert!(Direction::RightToLeft.is_rtl());
    for tag in [
        tags::ABVM,
        tags::BLWM,
        tags::CURS,
        tags::DIST,
        Tag::new(*b"rand"),
        Tag::new(*b"rvrn"),
    ] {
        assert!(
            DEFAULT_FEATURES.contains(&tag),
            "missing default feature {tag}"
        );
    }
}

#[cfg(feature = "aat")]
#[test]
fn shape_plan_dispatches_morx_kerx_and_fallback_marks() {
    let nc = aat_lookup8(1, &[2]);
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
    pu16(&mut kerx, 2);
    pu16(&mut kerx, 3);
    pi16(&mut kerx, -45);

    let mut tables = base_tables(
        6,
        &[('a', 1), ('b', 3), ('\u{0301}', 4)],
        &[0, 500, 500, 500, 200],
    );
    tables.push((Tag::new(*b"morx"), morx));
    tables.push((Tag::new(*b"kerx"), kerx));
    let sfnt = build_sfnt(SFNT_TRUETYPE, tables);
    let font = FontRef::from_data(&sfnt).unwrap();
    let plan = ShapePlan::new(&font, tags::LATN, None, Direction::LeftToRight, &[], &[]).unwrap();
    assert!(plan.has_morx());
    assert!(plan.has_kerx());
    assert!(!plan.has_trak());

    let mut buf = ShapeBuffer::new();
    plan.shape(&font, "ab\u{0301}", &[], &mut buf).unwrap();
    assert_eq!(buf.glyphs()[0].gid, GlyphId(2));
    assert_eq!(buf.glyphs()[0].x_advance, 455.0);
    assert_eq!(buf.glyphs()[2].x_advance, 0.0);
    assert_eq!(buf.glyphs()[2].x_offset, -200.0);
}

#[test]
fn shape_plan_auto_fraction_and_ltr_defaults() {
    let l_numr = build_lookup(1, 0, None, &[&gsub_single2(&[1], &[4])]);
    let l_frac = build_lookup(1, 0, None, &[&gsub_single2(&[2], &[5])]);
    let l_dnom = build_lookup(1, 0, None, &[&gsub_single2(&[1], &[6])]);
    let l_ltra = build_lookup(1, 0, None, &[&gsub_single2(&[3], &[7])]);
    let gsub = build_layout(
        &[
            (Tag::new(*b"numr"), &[0]),
            (Tag::new(*b"frac"), &[1]),
            (Tag::new(*b"dnom"), &[2]),
            (Tag::new(*b"ltra"), &[3]),
        ],
        &[l_numr, l_frac, l_dnom, l_ltra],
        None,
    );
    let mut tables = base_tables(8, &[('1', 1), ('\u{2044}', 2), ('x', 3)], &[500; 8]);
    tables.push((tags::GSUB, gsub));
    let sfnt = build_sfnt(SFNT_TRUETYPE, tables);
    let font = FontRef::from_data(&sfnt).unwrap();

    let mut buf = ShapeBuffer::new();
    let p_ltr = ShapePlan::new(&font, tags::LATN, None, Direction::LeftToRight, &[], &[]).unwrap();
    p_ltr.shape(&font, "1\u{2044}1x", &[], &mut buf).unwrap();
    let gids: Vec<u16> = buf.glyphs().iter().map(|g| g.gid.0).collect();
    assert_eq!(gids, [4, 5, 6, 7]);

    let p_rtl = ShapePlan::new(&font, tags::LATN, None, Direction::RightToLeft, &[], &[]).unwrap();
    p_rtl.shape(&font, "x", &[], &mut buf).unwrap();
    assert_eq!(buf.glyphs()[0].gid, GlyphId(3));
}
