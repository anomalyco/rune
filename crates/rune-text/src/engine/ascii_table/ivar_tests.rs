//! Parity and fail-closed tests for `GDEF` `ItemVariationStore` `GPOS` `PairPos` deltas and
//! minimum-eligibility filtering in [`super::AsciiShapeTable`].

#![forbid(unsafe_code)]

use rune_font::audit::Gdef;
use rune_font::{
    BufferClusterLevel, Direction, F2Dot14, FontRef, SFNT_TRUETYPE, ShapeOptions, ShapePlan,
    ShaperData, ShaperInstance, Tag, UnicodeBuffer, Variation as FontVariation, tags,
};

use super::{AsciiShapeTable, MIN_ELIGIBLE_PRINTABLE, PRINTABLE_MASK, has_byte};

const INTER_VAR: &[u8] =
    include_bytes!("../../../../../themes/opencode/assets/fonts/InterVariable.ttf");

fn pu16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn pi16(out: &mut Vec<u8>, v: i16) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn pu32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn pi32(out: &mut Vec<u8>, v: i32) {
    out.extend_from_slice(&v.to_be_bytes());
}

const fn ascii_gid(byte: u8) -> u16 {
    (byte - b' ') as u16 + 1
}

fn build_sfnt(mut tables: Vec<(Tag, Vec<u8>)>) -> Vec<u8> {
    tables.sort_unstable_by_key(|(t, _)| t.to_u32());
    let mut out = Vec::new();
    pu32(&mut out, SFNT_TRUETYPE);
    pu16(&mut out, tables.len() as u16);
    for _ in 0..3 {
        pu16(&mut out, 0);
    }
    let mut off = 12 + tables.len() * 16;
    for (tag, data) in &tables {
        out.extend_from_slice(&tag.to_bytes());
        pu32(&mut out, 0);
        pu32(&mut out, off as u32);
        pu32(&mut out, data.len() as u32);
        off += (data.len() + 3) & !3;
    }
    for (_, data) in &tables {
        out.extend_from_slice(data);
        while out.len() % 4 != 0 {
            out.push(0);
        }
    }
    out
}

fn base_ascii_tables(include_fvar: bool) -> Vec<(Tag, Vec<u8>)> {
    let num_glyphs: u16 = 96;
    let mut head = vec![0_u8; 54];
    head[18..20].copy_from_slice(&1000_u16.to_be_bytes());
    let mut hhea = vec![0_u8; 36];
    hhea[34..36].copy_from_slice(&num_glyphs.to_be_bytes());
    let mut maxp = Vec::new();
    pu32(&mut maxp, 0x0000_5000);
    pu16(&mut maxp, num_glyphs);
    let mut hmtx = Vec::new();
    for _ in 0..num_glyphs {
        pu16(&mut hmtx, 500);
        pi16(&mut hmtx, 0);
    }
    let mut sub12 = Vec::new();
    pu16(&mut sub12, 12);
    pu16(&mut sub12, 0);
    pu32(&mut sub12, 16 + 12);
    pu32(&mut sub12, 0);
    pu32(&mut sub12, 1);
    pu32(&mut sub12, u32::from(b' '));
    pu32(&mut sub12, u32::from(b'~'));
    pu32(&mut sub12, 1);
    let mut cmap = Vec::new();
    for v in [0_u16, 1, 3, 10] {
        pu16(&mut cmap, v);
    }
    pu32(&mut cmap, 12);
    cmap.extend_from_slice(&sub12);

    let mut tables = vec![
        (tags::HEAD, head),
        (tags::HHEA, hhea),
        (tags::MAXP, maxp),
        (tags::HMTX, hmtx),
        (tags::CMAP, cmap),
    ];
    if include_fvar {
        let mut fvar = Vec::new();
        for v in [1_u16, 0, 16, 2, 1, 20, 0, 0] {
            pu16(&mut fvar, v);
        }
        fvar.extend_from_slice(b"wght");
        pi32(&mut fvar, 400 << 16);
        pi32(&mut fvar, 400 << 16);
        pi32(&mut fvar, 900 << 16);
        pu16(&mut fvar, 0);
        pu16(&mut fvar, 256);
        tables.push((tags::FVAR, fvar));
    }
    tables
}

/// 1-axis `GDEF` v1.3 table with a single region `[0, peak, peak]` and `i16` deltas in `ItemVariationData[0]`.
fn build_gdef_ivs_peak(peak: i16, deltas: &[i16]) -> Vec<u8> {
    let mut ivs = Vec::new();
    pu16(&mut ivs, 1);
    pu32(&mut ivs, 12);
    pu16(&mut ivs, 1);
    pu32(&mut ivs, 22);
    for v in [1_u16, 1] {
        pu16(&mut ivs, v);
    }
    for v in [0_i16, peak, peak] {
        pi16(&mut ivs, v);
    }
    for v in [deltas.len() as u16, 1, 1, 0] {
        pu16(&mut ivs, v);
    }
    for &d in deltas {
        pi16(&mut ivs, d);
    }
    let mut gdef = Vec::new();
    for v in [1_u16, 3, 0, 0, 0, 0, 0] {
        pu16(&mut gdef, v);
    }
    pu32(&mut gdef, 18);
    gdef.extend_from_slice(&ivs);
    gdef
}

fn build_gdef_ivs(deltas: &[i16]) -> Vec<u8> {
    build_gdef_ivs_peak(16384, deltas)
}

fn build_empty_gvar_tables(num_glyphs: u16) -> [(Tag, Vec<u8>); 3] {
    let offsets_len = usize::from(num_glyphs + 1) * 2;
    let mut gvar = Vec::with_capacity(20 + offsets_len);
    for v in [1_u16, 0, 1, 0] {
        pu16(&mut gvar, v);
    }
    pu32(&mut gvar, 0);
    pu16(&mut gvar, num_glyphs);
    pu16(&mut gvar, 0);
    pu32(&mut gvar, (20 + offsets_len) as u32);
    gvar.resize(20 + offsets_len, 0);
    [
        (tags::GVAR, gvar),
        (tags::GLYF, vec![0_u8; 4]),
        (tags::LOCA, vec![0_u8; offsets_len]),
    ]
}

fn cov1(gids: &[u16]) -> Vec<u8> {
    let mut out = Vec::new();
    pu16(&mut out, 1);
    pu16(&mut out, gids.len() as u16);
    for &g in gids {
        pu16(&mut out, g);
    }
    out
}

fn classdef1(classes: &[u16]) -> Vec<u8> {
    let mut out = Vec::new();
    pu16(&mut out, 1);
    pu16(&mut out, 0);
    pu16(&mut out, classes.len() as u16);
    for &c in classes {
        pu16(&mut out, c);
    }
    out
}

fn build_lookup(ltype: u16, subs: &[&[u8]]) -> Vec<u8> {
    let hdr = 6 + subs.len() * 2;
    let mut out = Vec::new();
    for v in [ltype, 0_u16, subs.len() as u16] {
        pu16(&mut out, v);
    }
    let mut off = hdr;
    for s in subs {
        pu16(&mut out, off as u16);
        off += s.len();
    }
    for s in subs {
        out.extend_from_slice(s);
    }
    out
}

fn build_gpos_latn(kern_lookups: &[u16], lookups: &[Vec<u8>]) -> Vec<u8> {
    let mut sl = Vec::new();
    pu16(&mut sl, 1);
    sl.extend_from_slice(b"latn");
    for v in [8_u16, 4, 0, 0, 0xFFFF, 1, 0] {
        pu16(&mut sl, v);
    }
    let mut fl = Vec::new();
    pu16(&mut fl, 1);
    fl.extend_from_slice(&tags::KERN.to_bytes());
    pu16(&mut fl, 8);
    pu16(&mut fl, 0);
    pu16(&mut fl, kern_lookups.len() as u16);
    for &li in kern_lookups {
        pu16(&mut fl, li);
    }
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
    let mut out = Vec::new();
    for v in [
        1_u16,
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

fn pair_set_varidx(second: u16, x_adv: i16, inner: u16) -> Vec<u8> {
    let mut ps = Vec::new();
    pu16(&mut ps, 1);
    pu16(&mut ps, second);
    pi16(&mut ps, x_adv);
    // Offset relative to start of `PairSet` (`2 + 2 + 2 + 2 = 8`).
    pu16(&mut ps, 8);
    for v in [0_u16, inner, 0x8000] {
        pu16(&mut ps, v);
    }
    ps
}

fn pair_set_static(second: u16, x_adv: i16) -> Vec<u8> {
    let mut ps = Vec::new();
    pu16(&mut ps, 1);
    pu16(&mut ps, second);
    pi16(&mut ps, x_adv);
    ps
}

fn build_single_fmt1_static(gids: &[u16], x_adv: i16) -> Vec<u8> {
    let cov = cov1(gids);
    let mut out = Vec::new();
    for v in [1_u16, 8, 0x0004] {
        pu16(&mut out, v);
    }
    pi16(&mut out, x_adv);
    out.extend_from_slice(&cov);
    out
}

fn pair_set_bitmap_device(second: u16, x_adv: i16) -> Vec<u8> {
    let mut ps = Vec::new();
    pu16(&mut ps, 1);
    pu16(&mut ps, second);
    pi16(&mut ps, x_adv);
    pu16(&mut ps, 8);
    // Bitmap `Device` table (deltaFormat = 1, startSize = 12, endSize = 12, one 16-bit delta word).
    for v in [12_u16, 12, 1, 0] {
        pu16(&mut ps, v);
    }
    ps
}

fn build_pair_fmt1(first_gids: &[u16], vf1: u16, vf2: u16, pair_sets: &[&[u8]]) -> Vec<u8> {
    let cov = cov1(first_gids);
    let cov_off = 10 + pair_sets.len() * 2;
    let mut out = Vec::new();
    for v in [1_u16, cov_off as u16, vf1, vf2, pair_sets.len() as u16] {
        pu16(&mut out, v);
    }
    let mut off = cov_off + cov.len();
    for ps in pair_sets {
        pu16(&mut out, off as u16);
        off += ps.len();
    }
    out.extend_from_slice(&cov);
    for ps in pair_sets {
        out.extend_from_slice(ps);
    }
    out
}

fn build_pair_fmt2(first_gids: &[u16], second_gids: &[u16], x_adv: i16, inner: u16) -> Vec<u8> {
    let cov = cov1(first_gids);
    let mut c1 = vec![0_u16; 96];
    let mut c2 = vec![0_u16; 96];
    for &g in first_gids {
        c1[usize::from(g)] = 1;
    }
    for &g in second_gids {
        c2[usize::from(g)] = 1;
    }
    let cd1 = classdef1(&c1);
    let cd2 = classdef1(&c2);
    let cov_off = 16 + 4 * 4;
    let cd1_off = cov_off + cov.len();
    let cd2_off = cd1_off + cd1.len();
    let dev_off = cd2_off + cd2.len();

    let mut out = Vec::new();
    for v in [
        2_u16,
        cov_off as u16,
        0x0044,
        0,
        cd1_off as u16,
        cd2_off as u16,
        2,
        2,
    ] {
        pu16(&mut out, v);
    }
    for _ in 0..3 {
        pi16(&mut out, 0);
        pu16(&mut out, 0);
    }
    pi16(&mut out, x_adv);
    pu16(&mut out, dev_off as u16);
    out.extend_from_slice(&cov);
    out.extend_from_slice(&cd1);
    out.extend_from_slice(&cd2);
    for v in [0_u16, inner, 0x8000] {
        pu16(&mut out, v);
    }
    out
}

fn build_single_fmt1_var(gids: &[u16], inner: u16) -> Vec<u8> {
    let cov = cov1(gids);
    let cov_off = 10_u16;
    let dev_off = cov_off + cov.len() as u16;
    let mut out = Vec::new();
    for v in [1_u16, cov_off, 0x0044] {
        pu16(&mut out, v);
    }
    pi16(&mut out, 0);
    pu16(&mut out, dev_off);
    out.extend_from_slice(&cov);
    for v in [0_u16, inner, 0x8000] {
        pu16(&mut out, v);
    }
    out
}

fn shape_pair(
    shaper: &rune_font::Shaper<'_>,
    plan: &ShapePlan,
    b1: u8,
    b2: u8,
    mut buf: UnicodeBuffer,
) -> ([(u32, i32, i32, i32, i32); 2], UnicodeBuffer) {
    buf.clear();
    buf.set_cluster_level(BufferClusterLevel::MonotoneCharacters);
    buf.add(char::from(b1), 0);
    buf.add(char::from(b2), 1);
    buf.set_direction(Direction::LeftToRight);
    buf.set_script(tags::LATN);
    let gbuf = shaper.shape(buf, ShapeOptions::new().plan(Some(plan)));
    let (infos, positions) = (gbuf.glyph_infos(), gbuf.glyph_positions());
    assert_eq!((infos.len(), positions.len()), (2, 2));
    let out = [
        (
            infos[0].glyph_id,
            positions[0].x_advance,
            positions[0].y_advance,
            positions[0].x_offset,
            positions[0].y_offset,
        ),
        (
            infos[1].glyph_id,
            positions[1].x_advance,
            positions[1].y_advance,
            positions[1].x_offset,
            positions[1].y_offset,
        ),
    ];
    (out, gbuf.clear())
}

fn build_at_coords(bytes: &[u8], coords: &[F2Dot14]) -> Option<Box<AsciiShapeTable>> {
    let font = FontRef::from_index(bytes, 0).expect("valid font");
    let data = ShaperData::new(&font);
    let inst = ShaperInstance::from_coords(&font, coords);
    let shaper = data.shaper(&font).instance(Some(&inst)).build();
    let plan = ShapePlan::for_shaper(&shaper, Direction::LeftToRight, Some(tags::LATN), None, &[])
        .expect("shape plan");
    AsciiShapeTable::build(bytes, 0, &shaper, &plan, None, &[], UnicodeBuffer::new()).0
}

#[test]
fn synthetic_pair_pos_variation_index_formats_1_and_2_match_shaper_including_half_ties() {
    let ps_av = pair_set_varidx(ascii_gid(b'V'), -20, 0);
    let sub1 = build_pair_fmt1(&[ascii_gid(b'A')], 0x0044, 0, &[&ps_av]);
    let sub2 = build_pair_fmt2(
        &[ascii_gid(b'A'), ascii_gid(b'T')],
        &[ascii_gid(b'o')],
        -10,
        1,
    );
    let lookup = build_lookup(2, &[&sub1, &sub2]);
    let mut tables = base_ascii_tables(true);
    tables.push((tags::GDEF, build_gdef_ivs(&[-5, -7])));
    tables.push((tags::GPOS, build_gpos_latn(&[0], &[lookup])));
    let sfnt = build_sfnt(tables);

    let font = FontRef::from_data(&sfnt).expect("font");
    let gdef = Gdef::from_font(&font).expect("gdef").expect("some gdef");
    assert!(gdef.has_item_var_store());
    assert!(gdef.item_var_store().is_some());

    // At 0.5, `('A','V')` has delta `-22.5` (`500.0 - 22.5 = 477.5 -> 478`, not `500 - 23 = 477`)
    // and `('A','o')`/`('T','o')` have `-13.5` (`500.0 - 13.5 = 486.5 -> 487`).
    let cases = [
        (F2Dot14::ZERO, -20_i32, -10_i32),
        (F2Dot14::from_raw(8192), -22_i32, -13_i32),
        (F2Dot14::ONE, -25_i32, -17_i32),
    ];
    let data = ShaperData::new(&font);
    for (coord, exp_av, exp_to) in cases {
        let coords = [coord];
        let inst = ShaperInstance::from_coords(&font, &coords);
        let shaper = data.shaper(&font).instance(Some(&inst)).build();
        let plan =
            ShapePlan::for_shaper(&shaper, Direction::LeftToRight, Some(tags::LATN), None, &[])
                .expect("plan");
        let (table, mut buf) =
            AsciiShapeTable::build(&sfnt, 0, &shaper, &plan, None, &[], UnicodeBuffer::new());
        let table = table.expect("table should build");
        assert_eq!((table.eligible_mask & PRINTABLE_MASK).count_ones(), 95);
        assert_eq!(table.pair_delta(b'A', b'V'), exp_av, "coord={coord:?} AV");
        assert_eq!(table.pair_delta(b'A', b'o'), exp_to, "coord={coord:?} Ao");
        assert_eq!(table.pair_delta(b'T', b'o'), exp_to, "coord={coord:?} To");

        for &b1 in b"AVTo " {
            for &b2 in b"AVTo " {
                let (shaped, ret) = shape_pair(&shaper, &plan, b1, b2, buf);
                buf = ret;
                assert_eq!(
                    shaped[0].1,
                    table.base_x_advance(b1) + table.pair_delta(b1, b2),
                    "coord={coord:?} pair={}{}",
                    b1 as char,
                    b2 as char
                );
                assert_eq!(shaped[1].1, table.base_x_advance(b2));
            }
        }
    }
}

#[test]
fn synthetic_bitmap_device_missing_ivs_and_var_single_pos_fail_closed() {
    let half = [F2Dot14::from_raw(8192)];

    // Bitmap `Device` table (deltaFormat = 1) on `('X','Y')` evicts `'X'` while keeping `'A'`.
    let ps_av = pair_set_varidx(ascii_gid(b'V'), -20, 0);
    let ps_xy = pair_set_bitmap_device(ascii_gid(b'Y'), -10);
    let sub_mixed = build_pair_fmt1(
        &[ascii_gid(b'A'), ascii_gid(b'X')],
        0x0044,
        0,
        &[&ps_av, &ps_xy],
    );
    let mut tables = base_ascii_tables(true);
    tables.push((tags::GDEF, build_gdef_ivs(&[-5])));
    tables.push((
        tags::GPOS,
        build_gpos_latn(&[0], &[build_lookup(2, &[&sub_mixed])]),
    ));
    let sfnt_dev = build_sfnt(tables);
    let table_dev = build_at_coords(&sfnt_dev, &half).expect("table");
    assert!(has_byte(table_dev.eligible_mask, b'A'));
    assert!(!has_byte(table_dev.eligible_mask, b'X'));
    assert_eq!(table_dev.pair_delta(b'A', b'V'), -22);

    // Missing `ItemVariationStore` evicts `'A'` at non-zero coords, keeps it at default coords.
    let sub_av = build_pair_fmt1(&[ascii_gid(b'A')], 0x0044, 0, &[&ps_av]);
    let mut no_ivs = base_ascii_tables(true);
    no_ivs.push((
        tags::GPOS,
        build_gpos_latn(&[0], &[build_lookup(2, &[&sub_av])]),
    ));
    let sfnt_no_ivs = build_sfnt(no_ivs);
    let table_nz = build_at_coords(&sfnt_no_ivs, &half).expect("table");
    assert!(!has_byte(table_nz.eligible_mask, b'A'));
    let table_z = build_at_coords(&sfnt_no_ivs, &[F2Dot14::ZERO]).expect("table");
    assert!(has_byte(table_z.eligible_mask, b'A'));
    assert_eq!(table_z.pair_delta(b'A', b'V'), -20);

    // `SinglePos` `X_ADVANCE_DEVICE` combined with `PairPos` evicts `'A'` to avoid probe rounding skew.
    let single = build_single_fmt1_var(&[ascii_gid(b'A')], 0);
    let mut with_single = base_ascii_tables(true);
    with_single.push((tags::GDEF, build_gdef_ivs(&[-5])));
    with_single.push((
        tags::GPOS,
        build_gpos_latn(
            &[0, 1],
            &[build_lookup(1, &[&single]), build_lookup(2, &[&sub_av])],
        ),
    ));
    let sfnt_single = build_sfnt(with_single);
    let table_single = build_at_coords(&sfnt_single, &half).expect("table");
    assert!(!has_byte(table_single.eligible_mask, b'A'));
    assert!(has_byte(table_single.eligible_mask, b'B'));

    // `gvar` + `glyf` + `loca` without `HVAR`: fail closed on `VariationIndex` pairs (`'A'`) at
    // non-zero coords while preserving static `PairPos` pairs (`'B'`) and default coords.
    let ps_bc = pair_set_static(ascii_gid(b'C'), -15);
    let sub_bc = build_pair_fmt1(&[ascii_gid(b'B')], 0x0004, 0, &[&ps_bc]);
    let mut gvar_tables = base_ascii_tables(true);
    gvar_tables.extend(build_empty_gvar_tables(96));
    gvar_tables.push((tags::GDEF, build_gdef_ivs(&[-5])));
    gvar_tables.push((
        tags::GPOS,
        build_gpos_latn(&[0], &[build_lookup(2, &[&sub_av, &sub_bc])]),
    ));
    let sfnt_gvar = build_sfnt(gvar_tables);
    let table_gvar_nz = build_at_coords(&sfnt_gvar, &half).expect("gvar table at non-zero");
    assert!(!has_byte(table_gvar_nz.eligible_mask, b'A'));
    assert!(has_byte(table_gvar_nz.eligible_mask, b'B'));
    assert_eq!(table_gvar_nz.pair_delta(b'B', b'C'), -15);
    let table_gvar_z = build_at_coords(&sfnt_gvar, &[F2Dot14::ZERO]).expect("gvar table at zero");
    assert!(has_byte(table_gvar_z.eligible_mask, b'A'));
    assert_eq!(table_gvar_z.pair_delta(b'A', b'V'), -20);
}

#[test]
fn post_pair_static_single_pos_f32_non_associativity_fails_closed() {
    // At `coord = 2650/16384`, `peak = 10000/16384`, `delta = 100`, `compute_delta` yields
    // `26.499998_f32`: `round((500.0 + vd) - 500.0) == 27`, whereas `round(0.0 + vd) == 26`.
    let coords = [F2Dot14::from_raw(2650)];
    let ps_av = pair_set_varidx(ascii_gid(b'V'), 0, 0);
    let sub_pair = build_pair_fmt1(&[ascii_gid(b'A')], 0x0044, 0, &[&ps_av]);
    let sub_single = build_single_fmt1_static(&[ascii_gid(b'A')], -500);
    let l_pair = build_lookup(2, &[&sub_pair]);
    let l_single = build_lookup(1, &[&sub_single]);

    // `PairPos` -> `SinglePos` (-500): `rune-font` rounds to 27; auditor must evict `'A'`.
    let mut after_tables = base_ascii_tables(true);
    after_tables.push((tags::GDEF, build_gdef_ivs_peak(10000, &[100])));
    after_tables.push((
        tags::GPOS,
        build_gpos_latn(&[0, 1], &[l_pair.clone(), l_single.clone()]),
    ));
    let sfnt_after = build_sfnt(after_tables);
    let font_after = FontRef::from_data(&sfnt_after).expect("font");
    let data_after = ShaperData::new(&font_after);
    let inst_after = ShaperInstance::from_coords(&font_after, &coords);
    let shaper_after = data_after
        .shaper(&font_after)
        .instance(Some(&inst_after))
        .build();
    let plan_after = ShapePlan::for_shaper(
        &shaper_after,
        Direction::LeftToRight,
        Some(tags::LATN),
        None,
        &[],
    )
    .expect("plan");
    let (shaped_after, _) =
        shape_pair(&shaper_after, &plan_after, b'A', b'V', UnicodeBuffer::new());
    assert_eq!(shaped_after[0].1, 27);
    let table_after = AsciiShapeTable::build(
        &sfnt_after,
        0,
        &shaper_after,
        &plan_after,
        None,
        &[],
        UnicodeBuffer::new(),
    )
    .0
    .expect("table");
    assert!(!has_byte(table_after.eligible_mask, b'A'));
    assert!(has_byte(table_after.eligible_mask, b'B'));

    // Reverse order (`SinglePos` -> `PairPos`): both evaluate `0.0 + vd -> 26`, so `'A'` stays.
    let mut before_tables = base_ascii_tables(true);
    before_tables.push((tags::GDEF, build_gdef_ivs_peak(10000, &[100])));
    before_tables.push((tags::GPOS, build_gpos_latn(&[0, 1], &[l_single, l_pair])));
    let sfnt_before = build_sfnt(before_tables);
    let font_before = FontRef::from_data(&sfnt_before).expect("font");
    let data_before = ShaperData::new(&font_before);
    let inst_before = ShaperInstance::from_coords(&font_before, &coords);
    let shaper_before = data_before
        .shaper(&font_before)
        .instance(Some(&inst_before))
        .build();
    let plan_before = ShapePlan::for_shaper(
        &shaper_before,
        Direction::LeftToRight,
        Some(tags::LATN),
        None,
        &[],
    )
    .expect("plan");
    let (shaped_before, _) = shape_pair(
        &shaper_before,
        &plan_before,
        b'A',
        b'V',
        UnicodeBuffer::new(),
    );
    assert_eq!(shaped_before[0].1, 26);
    let table_before = AsciiShapeTable::build(
        &sfnt_before,
        0,
        &shaper_before,
        &plan_before,
        None,
        &[],
        UnicodeBuffer::new(),
    )
    .0
    .expect("table");
    assert!(has_byte(table_before.eligible_mask, b'A'));
    assert_eq!(
        table_before.base_x_advance(b'A') + table_before.pair_delta(b'A', b'V'),
        26
    );
}

#[test]
fn zombie_table_below_min_eligible_printable_returns_none() {
    let build_with_evicted = |evict: usize| {
        let gids: Vec<u16> = (1..=evict as u16).collect();
        let empty_ps = [0_u8, 0_u8];
        let cov = cov1(&gids);
        let cov_off = 10 + evict * 2;
        let ps_off = cov_off + cov.len();
        let mut sub = Vec::new();
        for v in [1_u16, cov_off as u16, 0, 0x0004, evict as u16] {
            pu16(&mut sub, v);
        }
        for _ in 0..evict {
            pu16(&mut sub, ps_off as u16);
        }
        sub.extend_from_slice(&cov);
        sub.extend_from_slice(&empty_ps);
        let mut tables = base_ascii_tables(false);
        tables.push((
            tags::GPOS,
            build_gpos_latn(&[0], &[build_lookup(2, &[&sub])]),
        ));
        build_at_coords(&build_sfnt(tables), &[])
    };

    assert!(build_with_evicted(95 - (MIN_ELIGIBLE_PRINTABLE as usize - 1)).is_none());
    let borderline = build_with_evicted(95 - MIN_ELIGIBLE_PRINTABLE as usize)
        .expect("exact MIN_ELIGIBLE_PRINTABLE count must succeed");
    assert_eq!(
        (borderline.eligible_mask & PRINTABLE_MASK).count_ones(),
        MIN_ELIGIBLE_PRINTABLE
    );
}

#[test]
fn inter_variable_nonzero_coords_keeps_ascii_eligible_and_matches_shaper_0ulp() {
    let font = FontRef::from_index(INTER_VAR, 0).expect("InterVariable");
    let gdef = Gdef::from_font(&font)
        .expect("GDEF")
        .expect("InterVariable has GDEF");
    assert!(gdef.has_item_var_store());
    assert!(gdef.item_var_store().is_some());

    let data = ShaperData::new(&font);
    let mut default_deltas = Vec::new();
    let mut heavy_deltas = Vec::new();

    for &(opsz, wght) in &[
        (14.0_f32, 400.0_f32),
        (14.0, 500.0),
        (14.0, 600.0),
        (18.0, 550.0),
        (32.0, 900.0),
    ] {
        let inst = ShaperInstance::from_variations(
            &font,
            [
                FontVariation {
                    tag: Tag::new(*b"opsz"),
                    value: opsz,
                },
                FontVariation {
                    tag: Tag::new(*b"wght"),
                    value: wght,
                },
            ],
        );
        let shaper = data.shaper(&font).instance(Some(&inst)).build();
        let plan =
            ShapePlan::for_shaper(&shaper, Direction::LeftToRight, Some(tags::LATN), None, &[])
                .expect("plan");
        let (table, mut buf) = AsciiShapeTable::build(
            INTER_VAR,
            0,
            &shaper,
            &plan,
            None,
            &[],
            UnicodeBuffer::new(),
        );
        let table = table.unwrap_or_else(|| {
            panic!("InterVariable at opsz={opsz} wght={wght} must build AsciiShapeTable")
        });
        let eligible = (table.eligible_mask & PRINTABLE_MASK).count_ones();
        assert!(
            eligible >= 90,
            "InterVariable at opsz={opsz} wght={wght} kept only {eligible}/95 printable bytes"
        );
        assert!(table.has_any_kerning());

        for b1 in 0x20_u8..=0x7E {
            for b2 in 0x20_u8..=0x7E {
                let d = table.pair_delta(b1, b2);
                if (opsz, wght) == (14.0, 400.0) {
                    default_deltas.push(d);
                } else if (opsz, wght) == (32.0, 900.0) {
                    heavy_deltas.push(d);
                }
                let pair = [b1, b2];
                let mask = (1_u128 << b1) | (1_u128 << b2);
                if !table.can_shape(&pair, mask, true, true) {
                    continue;
                }
                let (shaped, ret) = shape_pair(&shaper, &plan, b1, b2, buf);
                buf = ret;
                assert_eq!(
                    shaped[0].0,
                    u32::from(table.glyph_id(b1)),
                    "opsz={opsz} wght={wght} pair={:?} gid0",
                    (b1 as char, b2 as char)
                );
                assert_eq!(
                    shaped[0].1,
                    table.base_x_advance(b1) + d,
                    "opsz={opsz} wght={wght} pair={:?} adv0",
                    (b1 as char, b2 as char)
                );
                assert_eq!((shaped[0].2, shaped[0].3, shaped[0].4), (0, 0, 0));
                assert_eq!(shaped[1].0, u32::from(table.glyph_id(b2)));
                assert_eq!(shaped[1].1, table.base_x_advance(b2));
            }
        }
    }
    assert_ne!(
        default_deltas, heavy_deltas,
        "variable kerning must differ between default and heavy opsz"
    );
}

#[test]
fn resolve_gsub_active_rejects_corrupt_lookup_list_when_empty() {
    use rune_font::audit::Gsub;

    let make_gsub = |lookup_off: u16, with_lookup: bool| {
        let mut g = Vec::new();
        pu16(&mut g, 1); // majorVersion
        pu16(&mut g, 0); // minorVersion
        pu16(&mut g, 10); // scriptListOffset
        pu16(&mut g, 22); // featureListOffset
        pu16(&mut g, lookup_off); // lookupListOffset
        // ScriptList at 10: 1 record `latn` -> Script at 10 + 8 = 18
        pu16(&mut g, 1);
        g.extend_from_slice(b"latn");
        pu16(&mut g, 8);
        // Script at 18: defaultLangSys=0, langSysCount=0
        pu16(&mut g, 0);
        pu16(&mut g, 0);
        // FeatureList at 22: featureCount=0
        pu16(&mut g, 0);
        if with_lookup {
            // LookupList at 24: lookupCount=0
            pu16(&mut g, 0);
        } else {
            // Truncated LookupList at 24: claims 100 lookup offsets with 0 trailing bytes
            pu16(&mut g, 100);
        }
        build_sfnt(vec![(Tag::new(*b"GSUB"), g)])
    };

    let valid_sfnt = make_gsub(24, true);
    let valid_font = FontRef::from_index(&valid_sfnt, 0).expect("valid sfnt");
    let valid_gsub = Gsub::from_font(&valid_font).expect("valid gsub").expect("present");
    assert_eq!(super::audit::resolve_gsub_active(&valid_gsub, &[], false), Some(Vec::new()));

    let bad_sfnt = make_gsub(24, false);
    let bad_font = FontRef::from_index(&bad_sfnt, 0).expect("bad sfnt");
    let bad_gsub = Gsub::from_font(&bad_font).expect("bad gsub header").expect("present");
    assert_eq!(super::audit::resolve_gsub_active(&bad_gsub, &[], false), None);
}

#[test]
fn pair_pos_preindex_and_fmt2_scratch_parity() {
    use rune_core::HashMap as FxHashMap;
    use rune_font::GlyphId;
    use rune_font::audit::{Gpos, PairPos, PairPosFormat2, PositionSubtables};

    use super::bounds::{PairLookupBounds, Reachable, accumulate_gpos_bounds};
    use super::bounds_exact::{
        MAX_DENSE_CLASSES, PairFmt2Scratch, collect_gpos_tables, lookup_pair_x, pair_closure_exact,
    };

    fn cov1(gs: &[u16]) -> Vec<u8> {
        let mut b = Vec::with_capacity(4 + gs.len() * 2);
        pu16(&mut b, 1); pu16(&mut b, gs.len() as u16);
        for &g in gs { pu16(&mut b, g); }
        b
    }
    fn cov2_one(g: u16, start_idx: u16) -> Vec<u8> {
        let mut b = Vec::with_capacity(10);
        for v in [2, 1, g, g, start_idx] { pu16(&mut b, v); }
        b
    }
    fn cd2(ranges: &[(u16, u16, u16)]) -> Vec<u8> {
        let mut b = Vec::with_capacity(4 + ranges.len() * 6);
        pu16(&mut b, 2); pu16(&mut b, ranges.len() as u16);
        for &(s, e, c) in ranges { pu16(&mut b, s); pu16(&mut b, e); pu16(&mut b, c); }
        b
    }
    fn pair_f1(cov: &[u8], sets: &[&[(u16, i16)]]) -> Vec<u8> {
        let cov_off = 10 + sets.len() * 2;
        let mut b = Vec::new();
        for v in [1, cov_off as u16, 0x0004, 0, sets.len() as u16] { pu16(&mut b, v); }
        let mut cur = cov_off + cov.len();
        for s in sets { pu16(&mut b, cur as u16); cur += 2 + s.len() * 4; }
        b.extend_from_slice(cov);
        for s in sets {
            pu16(&mut b, s.len() as u16);
            for &(g2, xa) in *s { pu16(&mut b, g2); pi16(&mut b, xa); }
        }
        b
    }
    fn pair_f2(
        cov: &[u8], c1d: &[u8], c2d: &[u8], vf: (u16, u16),
        counts: (u16, u16), cells: &[(u16, u16, i16, i16)],
    ) -> Vec<u8> {
        let (has1, has2) = ((vf.0 & 0x0004) != 0, (vf.1 & 0x0004) != 0);
        let (s1, stride) = (usize::from(has1) * 2, (usize::from(has1) + usize::from(has2)) * 2);
        let mat_len = usize::from(counts.0) * usize::from(counts.1) * stride;
        let cov_off = 16 + mat_len;
        let (c1_off, c2_off) = (cov_off + cov.len(), cov_off + cov.len() + c1d.len());
        let mut b = vec![0_u8; cov_off];
        for (k, v) in [2, cov_off as u16, vf.0, vf.1, c1_off as u16, c2_off as u16, counts.0, counts.1].into_iter().enumerate() {
            b[k * 2..k * 2 + 2].copy_from_slice(&v.to_be_bytes());
        }
        for &(r, c, x1, x2) in cells {
            let off = 16 + (usize::from(r) * usize::from(counts.1) + usize::from(c)) * stride;
            if has1 { b[off..off + 2].copy_from_slice(&x1.to_be_bytes()); }
            if has2 { b[off + s1..off + s1 + 2].copy_from_slice(&x2.to_be_bytes()); }
        }
        b.extend_from_slice(cov); b.extend_from_slice(c1d); b.extend_from_slice(c2d);
        b
    }
    fn gpos_of(lookups: &[&[&[u8]]]) -> Vec<u8> {
        let mut enc = Vec::with_capacity(lookups.len());
        for subs in lookups {
            let mut l = Vec::new();
            for v in [2, 0, subs.len() as u16] { pu16(&mut l, v); }
            let mut off = 6 + subs.len() * 2;
            for s in *subs { pu16(&mut l, off as u16); off += s.len(); }
            for s in *subs { l.extend_from_slice(s); }
            enc.push(l);
        }
        let mut b = Vec::new();
        for v in [1, 0, 10, 12, 14, 0, 0, enc.len() as u16] { pu16(&mut b, v); }
        let mut off = 2 + enc.len() * 2;
        for l in &enc { pu16(&mut b, off as u16); off += l.len(); }
        for l in enc { b.extend_from_slice(&l); }
        b
    }
    fn first_f2<'a>(gpos: &Gpos<'a>, li: usize) -> PairPosFormat2<'a> {
        let PositionSubtables::Pair(ps) = gpos.lookup_list().unwrap().get(li).unwrap().subtables().unwrap() else { panic!() };
        let PairPos::Format2(f2) = ps.iter().next().unwrap().unwrap() else { panic!() };
        f2
    }

    let glyphs: Vec<GlyphId> = [2, 3, 4, 5, 6, 9].into_iter().map(GlyphId::new).collect();
    let mut index_of = FxHashMap::default();
    for (i, &g) in glyphs.iter().enumerate() { index_of.insert(g, i); }
    let reach = Reachable { glyphs, raw_adv: vec![500; 6], index_of };

    // Lookup 0: F1 (2,3->-12; 2,4->0) then F2 (cov 2,5; class2==0 for unlisted g2; g2=9 uncovered
    // in F2 coverage still uses ClassDef2 class 2). Lookup 1: F2 accumulates across lookups.
    let s0a = pair_f1(&cov1(&[2]), &[&[(3, -12), (4, 0)]]);
    let s0b = pair_f2(
        &cov1(&[2, 5]), &cd2(&[(2, 2, 1), (5, 5, 0)]), &cd2(&[(3, 3, 1), (9, 9, 2)]),
        (0x0004, 0), (2, 3), &[(0, 0, 5, 0), (0, 2, -4, 0), (1, 0, -50, 0), (1, 1, -99, 0), (1, 2, 8, 0)],
    );
    let s1 = pair_f2(
        &cov1(&[2, 5]), &cd2(&[(2, 2, 0), (5, 5, 1)]), &cd2(&[(3, 3, 1)]),
        (0x0004, 0), (2, 2), &[(0, 0, 3, 0), (0, 1, 2, 0), (1, 0, 3, 0), (1, 1, -10, 0)],
    );
    let bytes = gpos_of(&[&[s0a.as_slice(), s0b.as_slice()], &[s1.as_slice()]]);
    let gpos = Gpos::parse(&bytes).unwrap();
    let tbl = collect_gpos_tables(Some(&gpos), &[0, 1], &reach).unwrap();
    assert!(tbl.all_pair_x_advance_only);
    let ll = gpos.lookup_list().unwrap();
    let raw_subs: Vec<Vec<PairPos<'_>>> = (0..2).map(|li| {
        let PositionSubtables::Pair(ps) = ll.get(li).unwrap().subtables().unwrap() else { panic!() };
        ps.iter().map(Result::unwrap).collect()
    }).collect();
    let indexed: Vec<_> = tbl.pair_lookups.iter().collect();
    for (i1, &g1) in reach.glyphs.iter().enumerate() {
        for (i2, &g2) in reach.glyphs.iter().enumerate() {
            for (subs, raw) in indexed.iter().zip(&raw_subs) {
                let want = raw.iter().find_map(|s| match s {
                    PairPos::Format1(f1) => f1.coverage().get(g1).and_then(|ci| {
                        f1.pair_set(usize::from(ci)).ok()?.iter()
                            .find(|r| r.second_glyph == g2).map(|r| i32::from(r.value1.x_advance))
                    }),
                    PairPos::Format2(f2) => f2.coverage().get(g1).and_then(|_| {
                        f2.values(f2.class_def1().get(g1), f2.class_def2().get(g2)).ok()
                            .map(|[v, _]| i32::from(v.x_advance))
                    }),
                }).unwrap_or(0);
                assert_eq!(lookup_pair_x(subs, i1, i2, g2), Some(want));
            }
        }
    }
    assert_eq!(lookup_pair_x(indexed[0], 0, 2, GlyphId::new(4)), Some(0));
    assert_eq!(lookup_pair_x(indexed[0], 0, 4, GlyphId::new(6)), Some(-50));
    assert_eq!(lookup_pair_x(indexed[0], 0, 5, GlyphId::new(9)), Some(8));
    assert_eq!(lookup_pair_x(indexed[0], 4, 1, GlyphId::new(3)), Some(0));
    assert!(!pair_closure_exact(&tbl.pair_lookups, &reach.glyphs, 0, &[3], 4, &[]));
    // Multi-lookup sum parity: (2,3) = -12 + 2 = -10 == (5,3) = 0 + (-10), though lookups differ.
    assert!(pair_closure_exact(&tbl.pair_lookups, &reach.glyphs, 0, &[3], 1, &[]));
    assert!(pair_closure_exact(&tbl.pair_lookups, &reach.glyphs, 4, &[], 0, &[1, 2]));

    // u16::MAX coverage & class boundary: never collides with NOT_COVERED sentinel.
    let f1_max = gpos_of(&[&[pair_f1(&cov2_one(5, u16::MAX), &[&[(6, -1)]]).as_slice()]]);
    assert!(collect_gpos_tables(Some(&Gpos::parse(&f1_max).unwrap()), &[0], &reach).is_none());
    let f2_oob = gpos_of(&[&[pair_f2(&cov2_one(5, u16::MAX), &cd2(&[(5, 5, u16::MAX)]), &cd2(&[]), (0, 0), (u16::MAX, u16::MAX), &[]).as_slice()]]);
    let g_oob = Gpos::parse(&f2_oob).unwrap();
    let t_oob = collect_gpos_tables(Some(&g_oob), &[0], &reach).unwrap();
    assert!(!t_oob.all_pair_x_advance_only);
    let l_oob = t_oob.pair_lookups.iter().next().unwrap();
    assert_eq!(lookup_pair_x(l_oob, 3, 4, GlyphId::new(6)), None);
    assert_eq!(lookup_pair_x(l_oob, 4, 4, GlyphId::new(6)), Some(0));
    assert!(accumulate_gpos_bounds(Some(&g_oob), &[0], &reach).is_none());
    let f2_cm = gpos_of(&[&[pair_f2(&cov2_one(5, u16::MAX), &cd2(&[]), &cd2(&[]), (0x0004, 0), (1, 1), &[(0, 0, -7, 0)]).as_slice()]]);
    let g_cm = Gpos::parse(&f2_cm).unwrap();
    let t_cm = collect_gpos_tables(Some(&g_cm), &[0], &reach).unwrap();
    assert_eq!(lookup_pair_x(t_cm.pair_lookups.iter().next().unwrap(), 3, 4, GlyphId::new(6)), Some(-7));

    // PairFmt2Scratch reuse across dense, failed, shrinking dense, sparse (> MAX_DENSE_CLASSES), empty.
    let d_big = pair_f2(&cov1(&[2, 5]), &cd2(&[(2, 2, 1), (5, 5, 2)]), &cd2(&[(3, 3, 1), (4, 4, 2)]), (0x0004, 0x0004), (3, 3), &[(1, 1, -10, 4), (2, 0, 6, -3), (2, 2, -2, 9)]);
    let d_small = pair_f2(&cov1(&[2]), &cd2(&[(2, 2, 0)]), &cd2(&[]), (0x0004, 0), (1, 1), &[(0, 0, 11, 0)]);
    let sp_cnt = (MAX_DENSE_CLASSES + 1) as u16;
    let sp1 = pair_f2(&cov1(&[5]), &cd2(&[(5, 5, sp_cnt - 1)]), &cd2(&[]), (0x0004, 0x0004), (sp_cnt, 1), &[(sp_cnt - 1, 0, -25, 13)]);
    let sp2 = pair_f2(&cov1(&[2]), &cd2(&[]), &cd2(&[(9, 9, sp_cnt - 1)]), (0x0004, 0x0004), (1, sp_cnt), &[(0, sp_cnt - 1, 7, -17)]);
    let sp_bytes = gpos_of(&[&[d_big.as_slice()], &[d_small.as_slice()], &[sp1.as_slice()], &[sp2.as_slice()]]);
    let sp_gpos = Gpos::parse(&sp_bytes).unwrap();
    let (emn, emx, hv2) = accumulate_gpos_bounds(Some(&sp_gpos), &[0, 1, 2, 3], &reach).unwrap();
    assert!(hv2 && emn == [-13, 0, 0, -30, -3, -20] && emx == [31, 17, 22, 19, 13, 13]);
    let mut sc = PairFmt2Scratch::new();
    let (mut mn1, mut mx1, mut mn2, mut mx2, mut v2) = ([0; 6], [0; 6], [0; 6], [0; 6], false);
    let mut out = PairLookupBounds { min1: &mut mn1, max1: &mut mx1, min2: &mut mn2, max2: &mut mx2, has_value2: &mut v2 };
    assert!(sc.accumulate(first_f2(&sp_gpos, 0), &reach.glyphs, &mut out).is_some());
    let caps = (sc.c1_slot.capacity(), sc.used_c1.capacity(), sc.row_min.capacity(), sc.map1.entries.capacity());
    assert!(sc.accumulate(first_f2(&g_oob, 0), &reach.glyphs, &mut out).is_none());
    out.min1.fill(0); out.max1.fill(0); out.min2.fill(0); out.max2.fill(0); *out.has_value2 = false;
    assert!(sc.accumulate(first_f2(&sp_gpos, 1), &reach.glyphs, &mut out).is_some());
    assert_eq!((&*out.min1, &*out.max1, &*out.min2, &*out.max2, *out.has_value2), ([0; 6].as_slice(), [11, 0, 0, 0, 0, 0].as_slice(), [0; 6].as_slice(), [0; 6].as_slice(), false));
    assert_eq!((sc.c1_slot.capacity(), sc.used_c1.capacity(), sc.row_min.capacity(), sc.map1.entries.capacity()), caps);
    assert!(sc.accumulate(first_f2(&sp_gpos, 2), &reach.glyphs, &mut out).is_some());
    assert!(sc.accumulate(first_f2(&sp_gpos, 3), &reach.glyphs, &mut out).is_some());
    assert!(sc.map1.entries.capacity() <= MAX_DENSE_CLASSES && sc.map2.entries.capacity() <= MAX_DENSE_CLASSES);
    assert!(sc.accumulate(first_f2(&sp_gpos, 0), &[], &mut out).is_some());
}
