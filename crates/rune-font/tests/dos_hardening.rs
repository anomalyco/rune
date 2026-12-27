mod common;

use common::{Sink, base_tables, build_sfnt, pi16, pu16, pu32};
use rune_font::{
    Direction, F2Dot14, FontError, FontRef, GlyphId, GlyphScratch, GposKern, SFNT_TRUETYPE,
    ShapePlan, Tag, tags,
};

#[test]
fn gpos_kern_deduplicates_overlapping_feature_and_lookup_lists() {
    let n: u16 = 20_000;
    let mut gpos = Vec::with_capacity(46 + n as usize * 2);
    // GPOS v1.0 header (10 bytes)
    pu16(&mut gpos, 1);
    pu16(&mut gpos, 0);
    pu16(&mut gpos, 10); // scriptListOffset
    pu16(&mut gpos, 22); // featureListOffset
    pu16(&mut gpos, 30); // lookupListOffset
    // ScriptList at 10 (12 bytes)
    pu16(&mut gpos, 1);
    gpos.extend_from_slice(b"latn");
    pu16(&mut gpos, 8); // Script at 18
    // Script at 18 (4 bytes)
    pu16(&mut gpos, 22); // defaultLangSys at 40
    pu16(&mut gpos, 0);
    // FeatureList at 22 (8 bytes)
    pu16(&mut gpos, 1);
    gpos.extend_from_slice(b"kern");
    pu16(&mut gpos, 20); // FeatureTable at 42 (overlaps LangSys at 40)
    // LookupList at 30 (10 bytes)
    pu16(&mut gpos, 1);
    pu16(&mut gpos, 4); // Lookup at 34
    pu16(&mut gpos, 1); // lookupType (non-PairPos)
    pu16(&mut gpos, 0); // lookupFlag
    pu16(&mut gpos, 0); // subtableCount
    // LangSys at 40 (and overlapping FeatureTable at 42)
    pu16(&mut gpos, 0);
    pu16(&mut gpos, 0xFFFF);
    pu16(&mut gpos, n);
    gpos.resize(gpos.len() + n as usize * 2, 0);

    assert!(GposKern::parse(&gpos).is_ok());
}

fn build_gvar_font(tuple_count: u16) -> Vec<u8> {
    // 1-contour glyph with 4,096 zero-delta points using REPEAT_FLAG (0x39, 255) x 16.
    let mut glyf = Vec::new();
    pi16(&mut glyf, 1);
    pi16(&mut glyf, 0);
    pi16(&mut glyf, 0);
    pi16(&mut glyf, 100);
    pi16(&mut glyf, 100);
    pu16(&mut glyf, 4095);
    pu16(&mut glyf, 0);
    for _ in 0..16 {
        glyf.extend_from_slice(&[0x39, 255]);
    }
    while glyf.len() % 4 != 0 {
        glyf.push(0);
    }
    let mut loca = Vec::new();
    pu16(&mut loca, 0);
    pu16(&mut loca, (glyf.len() / 2) as u16);

    // GlyphVariationData with shared point 0 and `tuple_count` active zero-delta tuples.
    let data_offset = 4u16 + tuple_count * 4;
    let mut gdata = Vec::new();
    pu16(&mut gdata, 0x8000 | tuple_count);
    pu16(&mut gdata, data_offset);
    for _ in 0..tuple_count {
        pu16(&mut gdata, 2); // varDataSize (1-byte zero dx + 1-byte zero dy)
        pu16(&mut gdata, 0); // shared tuple 0, shared points
    }
    gdata.extend_from_slice(&[0x01, 0x00, 0x00]); // 1 shared point: index 0
    for _ in 0..tuple_count {
        gdata.extend_from_slice(&[0x80, 0x80]);
    }

    // gvar v1.0 header (20 bytes) + 2 u32 offsets (8) + 1 shared tuple (2 + 2 pad) + gdata.
    let mut gvar = Vec::new();
    pu16(&mut gvar, 1);
    pu16(&mut gvar, 0);
    pu16(&mut gvar, 1); // axisCount
    pu16(&mut gvar, 1); // sharedTupleCount
    pu32(&mut gvar, 28); // sharedTuplesOffset
    pu16(&mut gvar, 1); // glyphCount
    pu16(&mut gvar, 1); // flags: 32-bit offsets
    pu32(&mut gvar, 32); // glyphVariationDataArrayOffset
    pu32(&mut gvar, 0);
    pu32(&mut gvar, gdata.len() as u32);
    pu16(&mut gvar, 0x4000); // peak = 1.0
    pu16(&mut gvar, 0);
    gvar.extend_from_slice(&gdata);

    let mut tables = base_tables(1, &[], &[]);
    tables.push((tags::LOCA, loca));
    tables.push((tags::GLYF, glyf));
    tables.push((tags::GVAR, gvar));
    build_sfnt(SFNT_TRUETYPE, tables)
}

#[test]
fn gvar_compute_deltas_enforces_work_budget() {
    let coords = [F2Dot14::from_raw(0x4000)];
    let mut scratch = GlyphScratch::new();

    let small = build_gvar_font(10);
    let small_font = FontRef::from_data(&small).unwrap();
    let mut sink = Sink::default();
    assert!(small_font.outline_glyph(GlyphId(0), &coords, &mut scratch, &mut sink).is_ok());

    // 600 active tuples * (4,096 + 4) points = 2,460,000 > MAX_GVAR_WORK (2,097,152).
    let huge = build_gvar_font(600);
    let huge_font = FontRef::from_data(&huge).unwrap();
    assert_eq!(
        huge_font.outline_glyph(GlyphId(0), &coords, &mut scratch, &mut sink),
        Err(FontError::InvalidTable(tags::GVAR))
    );
}

#[test]
fn thai_shape_plan_bounds_repeated_features_with_feature_variations() {
    let n: u16 = 8_000;
    let mut gpos = Vec::new();
    // GPOS v1.1 header (14 bytes)
    pu16(&mut gpos, 1);
    pu16(&mut gpos, 1);
    pu16(&mut gpos, 14); // scriptListOffset
    pu16(&mut gpos, 26); // featureListOffset
    pu16(&mut gpos, 38); // lookupListOffset
    let fv_off_pos = gpos.len();
    pu32(&mut gpos, 0); // featureVariationsOffset (patched below)
    // ScriptList at 14 (12 bytes)
    pu16(&mut gpos, 1);
    gpos.extend_from_slice(b"thai");
    pu16(&mut gpos, 8); // Script at 22
    // Script at 22 (4 bytes)
    pu16(&mut gpos, 18); // defaultLangSys at 40
    pu16(&mut gpos, 0);
    // FeatureList at 26 (12 bytes): 1 empty 'mark' feature
    pu16(&mut gpos, 1);
    gpos.extend_from_slice(b"mark");
    pu16(&mut gpos, 8); // FeatureTable at 34
    pu16(&mut gpos, 0); // featureParamsOffset
    pu16(&mut gpos, 0); // lookupIndexCount = 0
    // LookupList at 38 (2 bytes)
    pu16(&mut gpos, 0);
    // LangSys at 40: repeat feature index 0 `n` times
    pu16(&mut gpos, 0);
    pu16(&mut gpos, 0xFFFF);
    pu16(&mut gpos, n);
    gpos.resize(gpos.len() + n as usize * 2, 0);

    // FeatureVariations v1.0 with 1 always-matching record and `n` non-matching substitutions.
    let fv_off = gpos.len() as u32;
    gpos[fv_off_pos..fv_off_pos + 4].copy_from_slice(&fv_off.to_be_bytes());
    pu16(&mut gpos, 1);
    pu16(&mut gpos, 0);
    pu32(&mut gpos, 1); // recordCount
    pu32(&mut gpos, 16); // conditionSetOffset (empty ConditionSet)
    pu32(&mut gpos, 18); // featureTableSubstitutionOffset
    pu16(&mut gpos, 0); // conditionCount = 0
    // FeatureTableSubstitution v1.0
    pu16(&mut gpos, 1);
    pu16(&mut gpos, 0);
    pu16(&mut gpos, n);
    for _ in 0..n {
        pu16(&mut gpos, 1); // non-matching featureIndex
        pu32(&mut gpos, 0);
    }

    let mut tables = base_tables(1, &[], &[]);
    tables.push((tags::GPOS, gpos));
    let sfnt = build_sfnt(SFNT_TRUETYPE, tables);
    let font = FontRef::from_data(&sfnt).unwrap();
    let plan = ShapePlan::new(
        &font,
        Tag::new(*b"thai"),
        None,
        Direction::Ltr,
        &[],
        &[F2Dot14::from_raw(0x4000)],
    );
    assert!(plan.is_ok());
}
