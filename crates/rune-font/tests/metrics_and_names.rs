mod common;

use common::{build_ivs, build_sfnt, pi16, pi32, pu16, pu32};
use rune_font::{
    Avar, Cmap, F2Dot14, Fixed, FontRef, Fvar, GlyphId, Name, Os2, Post, SFNT_TRUETYPE, Tag,
    name_id, normalize_coords, tags,
};

fn eq_all(pairs: &[(f32, f32)]) {
    for &(actual, expected) in pairs {
        assert!(
            (actual - expected).abs() <= 1e-4,
            "want {expected}, got {actual}"
        );
    }
}

fn eq_bits(actual: Option<f32>, expected: f32) {
    let got = actual.unwrap_or_else(|| panic!("want Some({expected}), got None"));
    assert_eq!(
        got.to_bits(),
        expected.to_bits(),
        "want {expected}, got {got}"
    );
}

fn put_u16s(out: &mut Vec<u8>, vals: &[u16]) {
    for &v in vals {
        pu16(out, v);
    }
}

fn put_u32s(out: &mut Vec<u8>, vals: &[u32]) {
    for &v in vals {
        pu32(out, v);
    }
}

fn put_i16s(out: &mut Vec<u8>, vals: &[i16]) {
    for &v in vals {
        pi16(out, v);
    }
}

fn utf16be(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(u16::to_be_bytes).collect()
}

fn build_name(ver: u16, recs: &[(u16, u16, u16, u16, &[u8])], ltags: &[&[u8]]) -> Vec<u8> {
    let (mut out, mut storage) = (Vec::new(), Vec::new());
    let extra = if ver == 1 { 2 + ltags.len() * 4 } else { 0 };
    let str_off = (6 + recs.len() * 12 + extra) as u16;
    put_u16s(&mut out, &[ver, recs.len() as u16, str_off]);
    for &(plat, enc, lang, nid, bytes) in recs {
        let off = storage.len() as u16;
        storage.extend_from_slice(bytes);
        put_u16s(&mut out, &[plat, enc, lang, nid, bytes.len() as u16, off]);
    }
    if ver == 1 {
        pu16(&mut out, ltags.len() as u16);
        for &tb in ltags {
            let off = storage.len() as u16;
            storage.extend_from_slice(tb);
            put_u16s(&mut out, &[tb.len() as u16, off]);
        }
    }
    out.extend_from_slice(&storage);
    out
}

fn build_head(upem: u16, bbox: [i16; 4], long_loca: bool) -> Vec<u8> {
    let mut h = vec![0u8; 54];
    h[18..20].copy_from_slice(&upem.to_be_bytes());
    for (i, v) in bbox.into_iter().enumerate() {
        h[36 + i * 2..38 + i * 2].copy_from_slice(&v.to_be_bytes());
    }
    h[50..52].copy_from_slice(&i16::from(long_loca).to_be_bytes());
    h
}

fn build_hhea(asc: i16, desc: i16, gap: i16, adv_max: u16, num_h: u16) -> Vec<u8> {
    let mut h = vec![0u8; 36];
    h[4..10].copy_from_slice([asc, desc, gap].map(i16::to_be_bytes).as_flattened());
    h[10..12].copy_from_slice(&adv_max.to_be_bytes());
    h[34..36].copy_from_slice(&num_h.to_be_bytes());
    h
}

fn build_maxp(num_glyphs: u16) -> Vec<u8> {
    let mut m = Vec::new();
    pu32(&mut m, 0x0001_0000);
    pu16(&mut m, num_glyphs);
    m
}

fn build_os2(
    ver: u16,
    fs_sel: u16,
    typo: [i16; 3],
    win: [u16; 2],
    ranges: [u32; 4],
    extra: Option<[i16; 2]>,
) -> Vec<u8> {
    let mut o = vec![0u8; if ver == 0 { 78 } else { 96 }];
    o[0..2].copy_from_slice(&ver.to_be_bytes());
    o[2..4].copy_from_slice(&520i16.to_be_bytes());
    o[26..30].copy_from_slice([50i16, 300].map(i16::to_be_bytes).as_flattened());
    o[42..58].copy_from_slice(ranges.map(u32::to_be_bytes).as_flattened());
    o[62..64].copy_from_slice(&fs_sel.to_be_bytes());
    o[68..74].copy_from_slice(typo.map(i16::to_be_bytes).as_flattened());
    o[74..78].copy_from_slice(win.map(u16::to_be_bytes).as_flattened());
    if let Some(xh_ch) = extra
        && o.len() >= 90
    {
        o[86..90].copy_from_slice(xh_ch.map(i16::to_be_bytes).as_flattened());
    }
    o
}

fn build_post(version: u32, angle: i32, u_pos: i16, u_thick: i16, mono: bool) -> Vec<u8> {
    let mut p = Vec::new();
    pu32(&mut p, version);
    pi32(&mut p, angle);
    put_i16s(&mut p, &[u_pos, u_thick]);
    pu32(&mut p, u32::from(mono));
    p.resize(32, 0);
    p
}

fn build_post_v2(indices: &[u16], extra_names: &[&str]) -> Vec<u8> {
    let mut p = build_post(0x0002_0000, 0, -100, 50, false);
    pu16(&mut p, indices.len() as u16);
    put_u16s(&mut p, indices);
    for &name in extra_names {
        p.push(name.len() as u8);
        p.extend_from_slice(name.as_bytes());
    }
    p
}

fn build_mvar(records: &[(Tag, u16, u16)], ivs: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let count = records.len() as u16;
    put_u16s(&mut out, &[1, 0, 0, 8, count, 12 + count * 8]);
    for &(tag, outer, inner) in records {
        out.extend_from_slice(&tag.to_bytes());
        put_u16s(&mut out, &[outer, inner]);
    }
    out.extend_from_slice(ivs);
    out
}

fn build_hvar(ivs: &[u8], lsb_map: Option<&[(u8, u8)]>) -> Vec<u8> {
    let mut out = Vec::new();
    let lsb_off = lsb_map.map_or(0, |_| (20 + ivs.len()) as u32);
    put_u16s(&mut out, &[1, 0]);
    put_u32s(&mut out, &[20, 0, lsb_off, 0]);
    out.extend_from_slice(ivs);
    if let Some(entries) = lsb_map {
        out.extend_from_slice(&[0, 0x03]); // format 0: 4 inner bits, 1 byte/entry
        pu16(&mut out, entries.len() as u16);
        for &(outer, inner) in entries {
            out.push((outer << 4) | (inner & 0x0F));
        }
    }
    out
}

fn build_gvar_phantom(point_count: u8, pp0_dx: i8, pp1_dx: i8) -> Vec<u8> {
    let payload = [2u8, 1, point_count, 1, 1, pp0_dx as u8, pp1_dx as u8, 0x81];
    let mut g = Vec::new();
    put_u16s(&mut g, &[1, 8, payload.len() as u16, 0x2000]);
    g.extend_from_slice(&payload);
    g
}

fn build_gvar(glyph_datas: &[Vec<u8>]) -> Vec<u8> {
    let shared_off = (20 + (glyph_datas.len() + 1) * 4) as u32;
    let mut out = Vec::new();
    put_u16s(&mut out, &[1, 0, 1, 1]);
    pu32(&mut out, shared_off);
    put_u16s(&mut out, &[glyph_datas.len() as u16, 1]); // 32-bit offsets
    pu32(&mut out, shared_off + 2);
    let mut cursor = 0u32;
    for gd in glyph_datas {
        pu32(&mut out, cursor);
        cursor += gd.len() as u32;
    }
    pu32(&mut out, cursor);
    pi16(&mut out, F2Dot14::ONE.to_raw());
    for gd in glyph_datas {
        out.extend_from_slice(gd);
    }
    out
}

fn glyph_stub(contours: i16, body: &[u8]) -> Vec<u8> {
    let mut g = vec![0u8; 10];
    g[0..2].copy_from_slice(&contours.to_be_bytes());
    g.extend_from_slice(body);
    g
}

fn build_fvar(axes: &[(Tag, i32, i32, i32, u16)]) -> Vec<u8> {
    let mut out = Vec::new();
    put_u16s(&mut out, &[1, 0, 16, 2, axes.len() as u16, 20, 0, 0]);
    for &(tag, min_v, def_v, max_v, flags) in axes {
        out.extend_from_slice(&tag.to_bytes());
        for v in [min_v, def_v, max_v] {
            pi32(&mut out, v << 16);
        }
        put_u16s(&mut out, &[flags, 256]);
    }
    out
}

fn build_avar(maps: &[&[(i16, i16)]]) -> Vec<u8> {
    let mut out = Vec::new();
    put_u16s(&mut out, &[1, 0, 0, maps.len() as u16]);
    for &pairs in maps {
        pu16(&mut out, pairs.len() as u16);
        for &(from, to) in pairs {
            put_i16s(&mut out, &[from, to]);
        }
    }
    out
}

fn build_cmap(entries: &[(u16, u16, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    put_u16s(&mut out, &[0, entries.len() as u16]);
    let mut off = 4 + entries.len() * 8;
    for &(plat, enc, sub) in entries {
        put_u16s(&mut out, &[plat, enc]);
        pu32(&mut out, off as u32);
        off += sub.len();
    }
    for &(_, _, sub) in entries {
        out.extend_from_slice(sub);
    }
    out
}

fn sub_stub(fmt: u16, len: usize, len_at_4: bool) -> Vec<u8> {
    let mut s = vec![0u8; len];
    s[0..2].copy_from_slice(&fmt.to_be_bytes());
    if len_at_4 {
        s[4..8].copy_from_slice(&(len as u32).to_be_bytes());
    } else {
        s[2..4].copy_from_slice(&(len as u16).to_be_bytes());
    }
    s
}

#[test]
fn name_v0_v1_localized_strings_and_precedence() {
    assert_eq!((name_id::WWS_FAMILY, name_id::WWS_SUBFAMILY), (21, 22));
    let (fr, de, uni) = (utf16be("Famille"), utf16be("Familie"), utf16be("Unicode"));
    let (gb, us) = (utf16be("Colour"), utf16be("Color😀"));
    let mac_en: &[u8] = b"caf\x8E";
    let fam = name_id::FAMILY;
    let pick = |recs: &[(u16, u16, u16, u16, &[u8])]| {
        let buf = build_name(0, recs, &[]);
        let n = Name::parse(&buf).unwrap();
        let s = n.localized_strings(fam).english_or_first().unwrap();
        (s.language().map(str::to_owned), s.to_string())
    };
    let r_fr = (3, 1, 0x040C, fam, fr.as_slice());
    let r_de = (3, 1, 0x0407, fam, de.as_slice());
    let r_uni = (0, 3, 0, fam, uni.as_slice());
    let r_mac = (1, 0, 0, fam, mac_en);
    let r_gb = (3, 1, 0x0809, fam, gb.as_slice());
    let r_us = (3, 1, 0x0409, fam, us.as_slice());

    assert_eq!(
        pick(&[r_fr, r_uni, r_mac, r_gb, r_us]),
        (Some("en-US".into()), "Color😀".into())
    );
    // Matches skrifa: exact "en-GB" is not promoted above bare Unicode or an earlier record.
    assert_eq!(pick(&[r_fr, r_uni, r_gb]), (None, "Unicode".into()));
    assert_eq!(
        pick(&[r_fr, r_gb]),
        (Some("fr-FR".into()), "Famille".into())
    );
    assert_eq!(pick(&[r_gb, r_fr]), (Some("en-GB".into()), "Colour".into()));
    assert_eq!(
        pick(&[r_fr, r_uni, r_mac]),
        (Some("en".into()), "café".into())
    );
    assert_eq!(pick(&[r_fr, r_uni]), (None, "Unicode".into()));
    assert_eq!(
        pick(&[r_fr, r_de]),
        (Some("fr-FR".into()), "Famille".into())
    );

    let broken: &[u8] = &[0xD8, 0x00, 0x00, b'A'];
    let n0_bytes = build_name(0, &[r_us, (3, 1, 0x0409, name_id::WWS_FAMILY, broken)], &[]);
    let n0 = Name::parse(&n0_bytes).unwrap();
    let iter = n0.localized_strings(fam);
    assert_eq!(iter.id(), fam);
    assert_eq!(
        iter.english_or_first().unwrap().chars().collect::<String>(),
        "Color😀"
    );
    let wws = n0
        .localized_strings(name_id::WWS_FAMILY)
        .english_or_first()
        .unwrap();
    assert_eq!(format!("{wws}"), "\u{FFFD}A");
    assert!(
        n0.localized_strings(name_id::WWS_SUBFAMILY)
            .english_or_first()
            .is_none()
    );

    // Name v1 langTagRecord: 0x8009 is tag index 9 ("ja-JP"), not Windows English (0x0009).
    let (t_fr, t_en, t_us) = (utf16be("fr-CA"), utf16be("en"), utf16be("en-US"));
    let (t_ja, t_bad) = (utf16be("ja-JP"), utf16be("é"));
    let t_long = utf16be("en-Latn-US-x-this-tag-is-far-too-long");
    let mut lt: Vec<&[u8]> = vec![&t_fr, &t_en, &t_us, &t_bad, &t_long];
    lt.resize(9, &t_fr);
    lt.push(&t_ja);

    let (ja_v, en_v, us_v) = (utf16be("Kana"), utf16be("PlainEn"), utf16be("TagEnUs"));
    let sub = name_id::SUBFAMILY;
    let v1_bytes = build_name(
        1,
        &[
            (3, 1, 0x8009, fam, ja_v.as_slice()),
            (0, 3, 0, fam, uni.as_slice()),
            (3, 1, 0x8003, sub, fr.as_slice()),
            (3, 1, 0x8004, sub, de.as_slice()),
            (3, 1, 0x80FF, sub, uni.as_slice()),
            (1, 1, 0, sub, b"unsupported".as_slice()),
        ],
        &lt,
    );
    let v1 = Name::parse(&v1_bytes).unwrap();
    let best = v1.localized_strings(fam).english_or_first().unwrap();
    assert_eq!(best.to_string(), "Unicode");
    let ja = v1.localized_strings(fam).next().unwrap();
    assert_eq!(
        (ja.language(), ja.record().language_id),
        (Some("ja-JP"), 0x8009)
    );
    let subs: Vec<_> = v1.localized_strings(sub).collect();
    assert_eq!(
        (subs[0].language(), subs[1].language(), subs[2].language()),
        (None, None, None)
    );
    assert_eq!(subs[3].to_string(), "");

    let v1_en_recs = [
        (3, 1, 0x8009, fam, ja_v.as_slice()),
        (3, 1, 0x8001, fam, en_v.as_slice()),
        (0, 3, 0x8002, fam, us_v.as_slice()),
    ];
    let v1_en_bytes = build_name(1, &v1_en_recs, &lt);
    let v1_en = Name::parse(&v1_en_bytes).unwrap();
    assert_eq!(
        v1_en
            .localized_strings(fam)
            .english_or_first()
            .unwrap()
            .to_string(),
        "TagEnUs"
    );
}

#[test]
fn os2_unicode_ranges_v0_and_v4() {
    let ranges = [
        0x0000_0001,
        (1 << 17) | (1 << 24) | (1 << 27),
        0xDEAD_BEEF,
        0x8000_0000,
    ];
    let b0 = build_os2(0, 0, [0; 3], [0; 2], ranges, None);
    let b4 = build_os2(4, 0, [0; 3], [0; 2], ranges, Some([500, 700]));
    assert_eq!(Os2::parse(&b0).unwrap().unicode_ranges(), ranges);
    assert_eq!(Os2::parse(&b4).unwrap().unicode_ranges(), ranges);
    let sfnt = build_sfnt(SFNT_TRUETYPE, vec![(tags::OS2, b4)]);
    let os2 = FontRef::from_data(&sfnt).unwrap().os2().unwrap();
    assert_eq!(os2.unicode_ranges(), ranges);
}

#[test]
fn post_v1_v2_v3_glyph_id_by_name() {
    let v1_bytes = build_post(0x0001_0000, 0, -100, 50, true);
    let v1 = Post::parse(&v1_bytes).unwrap();
    for (name, want) in [
        (".notdef", Some(0)),
        ("space", Some(3)),
        ("A", Some(36)),
        ("fi", Some(192)),
        ("dcroat", Some(257)),
        ("missing", None),
        ("é", None),
    ] {
        assert_eq!(v1.glyph_id_by_name(name), want, "v1 {name}");
    }

    let v2_bytes = build_post_v2(&[0, 258, 36, 259, 36], &["uni20AC", "f_f_i"]);
    let v2 = Post::parse(&v2_bytes).unwrap();
    assert_eq!(v2.glyph_id_by_name(".notdef"), Some(0));
    assert_eq!(v2.glyph_id_by_name("uni20AC"), Some(1));
    assert_eq!(v2.glyph_id_by_name("A"), Some(2));
    assert_eq!(v2.glyph_id_by_name("f_f_i"), Some(3));
    assert_eq!(v2.glyph_id_by_name("B"), None);

    let dup = build_post_v2(&[259, 258], &["dup", "dup"]);
    assert_eq!(Post::parse(&dup).unwrap().glyph_id_by_name("dup"), Some(0));

    let hdr_v2 = build_post(0x0002_0000, 0, 0, 0, false);
    assert_eq!(Post::parse(&hdr_v2).unwrap().glyph_id_by_name("A"), None);
    let mut trunc_idx = hdr_v2.clone();
    pu16(&mut trunc_idx, 4);
    assert_eq!(Post::parse(&trunc_idx).unwrap().glyph_id_by_name("A"), None);
    let mut trunc_str = hdr_v2;
    put_u16s(&mut trunc_str, &[1, 258]);
    trunc_str.extend_from_slice(&[10, b'a', b'b']);
    assert_eq!(
        Post::parse(&trunc_str).unwrap().glyph_id_by_name("ab"),
        None
    );

    let v3 = build_post(0x0003_0000, 0, 0, 0, false);
    assert_eq!(Post::parse(&v3).unwrap().glyph_id_by_name("A"), None);
    assert!(Post::parse(&[0u8; 31]).is_err());

    let sfnt = build_sfnt(SFNT_TRUETYPE, vec![(tags::POST, v2_bytes)]);
    let post = FontRef::from_data(&sfnt).unwrap().post().unwrap();
    assert_eq!(post.glyph_id_by_name("uni20AC"), Some(1));
}

#[test]
fn scaled_metrics_precedence_and_mvar() {
    let head = build_head(1000, [-50, -250, 950, 900], true);
    let hhea_nz = build_hhea(820, -220, 20, 600, 1);
    let hhea_z = build_hhea(0, 0, 0, 600, 1);
    let line = |hhea: &[u8], os2: Option<Vec<u8>>| {
        let mut t = vec![(tags::HEAD, head.clone()), (tags::HHEA, hhea.to_vec())];
        if let Some(o) = os2 {
            t.push((tags::OS2, o));
        }
        let sfnt = build_sfnt(SFNT_TRUETYPE, t);
        FontRef::from_data(&sfnt).unwrap().scaled_metrics(None, &[])
    };

    let os2_v4 = |fs, typo, win| build_os2(4, fs, typo, win, [0; 4], None);
    let m = line(&hhea_nz, Some(os2_v4(0, [800, -200, 40], [900, 300])));
    eq_all(&[(m.ascent, 820.0), (m.descent, -220.0), (m.leading, 20.0)]);
    let m = line(&hhea_z, Some(os2_v4(0, [750, -180, 10], [900, 300])));
    eq_all(&[(m.ascent, 750.0), (m.descent, -180.0), (m.leading, 10.0)]);
    let m = line(&hhea_z, Some(os2_v4(0, [0; 3], [910, 290])));
    eq_all(&[(m.ascent, 910.0), (m.descent, -290.0)]);
    let m = line(&hhea_nz, None);
    eq_all(&[(m.ascent, 820.0)]);
    assert!(m.cap_height.is_none() && m.strikeout.is_none());

    // All 9 sorted MVAR tags with scale 0.5 (ppem=500, upem=1000).
    let ivs = build_ivs(&[20, 100, -40, 10, 30, 12, -16, 8, 24], &[]);
    #[rustfmt::skip]
    let mvar_tags = [tags::CPHT, tags::HASC, tags::HDSC, tags::HLGP, tags::STRO, tags::STRS, tags::UNDO, tags::UNDS, tags::XHGT];
    let recs: Vec<_> = mvar_tags
        .iter()
        .enumerate()
        .map(|(i, &t)| (t, 0, i as u16))
        .collect();
    let os2 = build_os2(
        4,
        0x0080,
        [800, -200, 40],
        [900, 300],
        [0; 4],
        Some([500, 700]),
    );
    let post = build_post(0x0003_0000, -12 << 16, -120, 60, true);
    let sfnt = build_sfnt(
        SFNT_TRUETYPE,
        vec![
            (tags::HEAD, head),
            (tags::MAXP, build_maxp(12)),
            (tags::POST, post),
            (tags::HHEA, hhea_nz),
            (tags::OS2, os2),
            (tags::MVAR, build_mvar(&recs, &ivs)),
        ],
    );
    let font = FontRef::from_data(&sfnt).unwrap();
    let base = font.scaled_metrics(None, &[]);
    assert_eq!((base.units_per_em, base.glyph_count), (1000, 12));
    assert!(base.is_monospace);
    let bb = base.bounds.unwrap();
    #[rustfmt::skip]
    eq_all(&[(base.italic_angle, -12.0), (base.ascent, 800.0), (base.average_width.unwrap(), 520.0), (base.max_width.unwrap(), 600.0), (bb.x_min, -50.0), (bb.y_max, 900.0)]);
    let full = font.scaled_metrics(Some(500.0), &[F2Dot14::ONE]);
    let (u, s) = (full.underline.unwrap(), full.strikeout.unwrap());
    #[rustfmt::skip]
    eq_all(&[(full.ascent, 450.0), (full.descent, -120.0), (full.leading, 25.0), (full.cap_height.unwrap(), 360.0), (full.x_height.unwrap(), 262.0), (u.offset, -68.0), (u.thickness, 34.0), (s.offset, 165.0), (s.thickness, 31.0)]);

    // MVAR rounds accumulated deltas with ties toward +inf: +7*0.5 -> +4, -7*0.5 -> -3.
    let r_ivs = build_ivs(&[7, -7], &[]);
    let r_mvar = build_mvar(&[(tags::HASC, 0, 0), (tags::HDSC, 0, 1)], &r_ivs);
    let r_sfnt = build_sfnt(
        SFNT_TRUETYPE,
        vec![
            (tags::HEAD, build_head(1000, [0; 4], true)),
            (tags::HHEA, build_hhea(800, -200, 0, 600, 1)),
            (tags::MVAR, r_mvar),
        ],
    );
    let rm = FontRef::from_data(&r_sfnt)
        .unwrap()
        .scaled_metrics(None, &[F2Dot14::from_raw(8192)]);
    eq_all(&[(rm.ascent, 804.0), (rm.descent, -203.0)]);
}

#[test]
fn advance_width_and_lsb_fixed_scale_hvar_and_gvar() {
    let mut hmtx = Vec::new();
    pu16(&mut hmtx, 500);
    put_i16s(&mut hmtx, &[-50, 15]);
    let ivs = build_ivs(&[7, -7, 5, -5], &[]);
    let sfnt_hvar = build_sfnt(
        SFNT_TRUETYPE,
        vec![
            (tags::HEAD, build_head(1000, [0; 4], true)),
            (tags::HHEA, build_hhea(800, -200, 0, 500, 1)),
            (tags::MAXP, build_maxp(2)),
            (tags::HMTX, hmtx),
            (tags::HVAR, build_hvar(&ivs, Some(&[(0, 2), (0, 3)]))),
        ],
    );
    let font = FontRef::from_data(&sfnt_hvar).unwrap();
    let (g0, g1, g2, g3) = (GlyphId(0), GlyphId(1), GlyphId(2), GlyphId(3));
    assert!(font.advance_width(g2, None, &[]).is_none() && font.lsb(g2, None, &[]).is_none());
    eq_bits(font.advance_width(g0, None, &[]), 500.0);
    eq_bits(font.lsb(g0, None, &[]), -50.0);
    eq_bits(font.advance_width(g1, None, &[]), 500.0);
    eq_bits(font.lsb(g1, None, &[]), 15.0);
    // FreeType 16.16: upem=1000, ppem=16 => scale=67109.
    eq_bits(
        font.advance_width(g0, Some(16.0), &[]),
        Fixed(524_289).to_f32(),
    );
    eq_bits(font.lsb(g0, Some(16.0), &[]), Fixed(-52_429).to_f32());
    // HVAR half-up rounding (ties toward +inf): +3.5 -> +4, -3.5 -> -3, +2.5 -> +3, -2.5 -> -2.
    let half = [F2Dot14::from_raw(8192)];
    eq_bits(font.advance_width(g0, None, &half), 504.0);
    eq_bits(
        font.advance_width(g0, Some(16.0), &half),
        Fixed(528_483).to_f32(),
    );
    eq_bits(font.advance_width(g1, None, &half), 497.0);
    eq_bits(font.lsb(g0, None, &half), -47.0);
    eq_bits(font.lsb(g1, None, &half), 13.0);

    // gvar phantom-point fallback: empty, simple (3 pts), composite (USE_MY_METRICS), composite.
    let stubs = [
        Vec::new(),
        glyph_stub(1, &[0, 2, 0, 0]),
        glyph_stub(-1, &[0x02, 0x00, 0, 1, 0, 0]),
        glyph_stub(-1, &[0x00, 0x00, 0, 1, 0, 0]),
    ];
    let (mut loca, mut glyf, mut hmtx4) = (Vec::new(), Vec::new(), Vec::new());
    for g in &stubs {
        pu32(&mut loca, glyf.len() as u32);
        glyf.extend_from_slice(g);
        pu16(&mut hmtx4, 400);
        pi16(&mut hmtx4, 20);
    }
    pu32(&mut loca, glyf.len() as u32);
    let gvar = build_gvar(&[
        build_gvar_phantom(0, 10, 40),
        build_gvar_phantom(3, -5, 25),
        Vec::new(),
        build_gvar_phantom(1, 2, 9),
    ]);
    let base_t = vec![
        (tags::HEAD, build_head(2048, [0; 4], true)),
        (tags::HHEA, build_hhea(1600, -400, 0, 400, 4)),
        (tags::MAXP, build_maxp(4)),
        (tags::HMTX, hmtx4),
        (tags::LOCA, loca),
        (tags::GLYF, glyf),
        (tags::GVAR, gvar),
    ];
    let sfnt_gvar = build_sfnt(SFNT_TRUETYPE, base_t.clone());
    let fg = FontRef::from_data(&sfnt_gvar).unwrap();
    let one = [F2Dot14::ONE];
    for (gid, want_lsb, want_adv) in [
        (g0, 30.0, 430.0),
        (g1, 15.0, 430.0),
        (g2, 15.0, 430.0),
        (g3, 22.0, 407.0),
    ] {
        eq_bits(fg.lsb(gid, None, &one), want_lsb);
        eq_bits(fg.advance_width(gid, None, &one), want_adv);
    }
    eq_bits(fg.advance_width(g0, None, &[F2Dot14::ZERO]), 400.0);
    eq_bits(fg.advance_width(g0, Some(16.0), &[]), 3.125);
    // gvar half-up rounding: g1 pp0=-5*0.5=-2.5 -> -2; g3 (pp1-pp0)=7*0.5=3.5 -> +4.
    eq_bits(fg.lsb(g1, None, &half), 18.0);
    eq_bits(fg.advance_width(g3, None, &half), 404.0);

    // HVAR without lsbMap does not fall back to gvar for LSB.
    let mut both_t = base_t;
    both_t.push((
        tags::HVAR,
        build_hvar(&build_ivs(&[10, 0, 0, 0], &[]), None),
    ));
    let sfnt_both = build_sfnt(SFNT_TRUETYPE, both_t);
    let fb = FontRef::from_data(&sfnt_both).unwrap();
    eq_bits(fb.advance_width(g0, None, &one), 410.0);
    eq_bits(fb.lsb(g0, None, &one), 20.0);
}

#[test]
fn fvar_is_hidden_and_normalize_coords_into_slice() {
    let fvar_bytes = build_fvar(&[
        (tags::WGHT, 100, 400, 900, 0x0000),
        (tags::OPSZ, 8, 14, 72, 0x0001),
        (tags::WDTH, 75, 100, 125, 0x0002),
        (tags::SLNT, -12, 0, 0, 0x0003),
    ]);
    let fvar = Fvar::parse(&fvar_bytes).unwrap();
    assert!(!fvar.axis(0).unwrap().is_hidden() && fvar.axis(1).unwrap().is_hidden());
    assert!(!fvar.axis(2).unwrap().is_hidden() && fvar.axis(3).unwrap().is_hidden());

    let map0: &[(i16, i16)] = &[(-16384, -16384), (0, 0), (8192, 4096), (16384, 16384)];
    let avar_bytes = build_avar(&[map0, &[], &[], &[]]);
    let avar = Avar::parse(&avar_bytes).unwrap();
    let bad_avar_bytes = build_avar(&[&[(0, 0)]]);
    let bad_avar = Avar::parse(&bad_avar_bytes).unwrap();
    let settings = [
        (tags::WGHT, 900.0),
        (tags::WGHT, 650.0),
        (tags::OPSZ, f32::NAN),
        (tags::WDTH, 200.0),
        (Tag::new(*b"XXXX"), 42.0),
    ];
    let mut slice = [F2Dot14::ONE; 6];
    let n = fvar.normalize_coords_into_slice(Some(&avar), &settings, &mut slice);
    assert_eq!(n, 4);
    assert_eq!(
        slice[..3],
        [F2Dot14::from_raw(4096), F2Dot14::ZERO, F2Dot14::ONE]
    );
    assert_eq!(slice[3..], [F2Dot14::ZERO; 3]);

    let mut raw = [F2Dot14::ZERO; 4];
    fvar.normalize_coords_into_slice(Some(&bad_avar), &[(tags::WGHT, 650.0)], &mut raw);
    assert_eq!(raw[0], F2Dot14::from_raw(8192));

    let mut vec_out = Vec::new();
    normalize_coords(&fvar, Some(&avar), &settings, &mut vec_out).unwrap();
    assert_eq!(&slice[..4], vec_out.as_slice());

    let mut short = [F2Dot14::ZERO; 1];
    let s_n = fvar.normalize_coords_into_slice(Some(&avar), &[(tags::WGHT, 775.0)], &mut short);
    assert_eq!((s_n, short[0]), (1, F2Dot14::from_raw(10240)));
    assert_eq!(
        fvar.normalize_coords_into_slice(None, &settings, &mut []),
        0
    );

    let sfnt_v = build_sfnt(
        SFNT_TRUETYPE,
        vec![(tags::FVAR, fvar_bytes), (tags::AVAR, avar_bytes)],
    );
    let fv = FontRef::from_data(&sfnt_v).unwrap();
    let mut buf = [F2Dot14::ONE; 5];
    assert_eq!(
        fv.normalize_coords_into_slice(&settings, &mut buf).unwrap(),
        4
    );
    assert_eq!((buf[0], buf[4]), (F2Dot14::from_raw(4096), F2Dot14::ZERO));

    let sfnt_s = build_sfnt(
        SFNT_TRUETYPE,
        vec![(tags::HEAD, build_head(1000, [0; 4], true))],
    );
    let fs = FontRef::from_data(&sfnt_s).unwrap();
    let mut sbuf = [F2Dot14::ONE; 3];
    assert_eq!(
        fs.normalize_coords_into_slice(&settings, &mut sbuf)
            .unwrap(),
        0
    );
    assert_eq!(sbuf, [F2Dot14::ZERO; 3]);
}

#[test]
fn cmap_primary_subtable_index() {
    let f0 = sub_stub(0, 262, false);
    let f4 = sub_stub(4, 16, false);
    let f6 = sub_stub(6, 10, false);
    let f10 = sub_stub(10, 20, true);
    let f12 = sub_stub(12, 16, true);
    let f13 = sub_stub(13, 16, true);
    let cases = [
        (1, 0, &f0),
        (3, 1, &f4),
        (0, 3, &f6),
        (3, 10, &f10),
        (0, 4, &f12),
        (0, 6, &f13),
    ];
    let chk = |entries: &[(u16, u16, &[u8])], base: u32, want: Option<(u32, u8)>| {
        let buf = build_cmap(entries);
        let cmap = Cmap::parse(&buf).unwrap();
        let got = cmap.primary_subtable_index(base).map(|(off, enc)| {
            let k = match (enc.is_unicode(), enc.is_symbol(), enc.is_mac_roman()) {
                (true, false, false) => 0,
                (false, true, false) => 1,
                (false, false, true) => 2,
                _ => panic!("mutually exclusive encoding"),
            };
            (off, k)
        });
        assert_eq!(got, want);
    };
    for (plat, eid, sub) in cases {
        let k = if plat == 1 { 2 } else { 0 };
        chk(&[(plat, eid, sub.as_slice())], 200, Some((212, k)));
    }
    let sym = 100 + 28 + f12.len() as u32 + f0.len() as u32;
    let trunc = [0u8, 12, 0, 0, 0, 0];
    let mut over = sub_stub(12, 16, true);
    over[4..8].copy_from_slice(&1024u32.to_be_bytes());
    let f14 = sub_stub(14, 10, false);
    chk(
        &[(3, 10, &f12), (1, 0, &f0), (3, 0, &f4)],
        100,
        Some((sym, 1)),
    );
    chk(
        &[(0, 4, &f12), (0, 6, &f13)],
        10,
        Some((30 + f12.len() as u32, 0)),
    );
    chk(
        &[(0, 3, &f4), (3, 1, &f4)],
        0,
        Some((20 + f4.len() as u32, 0)),
    );
    // Truncated (declared_len < min_len) and overlong (offset + declared_len > len) are skipped.
    chk(
        &[(3, 10, &trunc), (1, 0, &f0)],
        50,
        Some((70 + trunc.len() as u32, 2)),
    );
    chk(
        &[(3, 10, &over), (1, 0, &f0)],
        0,
        Some((20 + over.len() as u32, 2)),
    );
    chk(&[(3, 10, &over)], 0, None);
    chk(&[(0, 5, &f14)], 0, None);
    chk(&[], 0, None);
    chk(&[(3, 1, &f4)], u32::MAX - 4, None);
}

#[test]
fn ppem_guards_and_large_scale_metrics() {
    let mut hmtx = Vec::new();
    pu16(&mut hmtx, 500);
    put_i16s(&mut hmtx, &[-50, 15]);
    let os2 = build_os2(4, 0x0080, [800, -200, 40], [900, 300], [0; 4], Some([500, 700]));
    let post = build_post(0x0003_0000, -12 << 16, -120, 60, true);
    let mvar = build_mvar(&[(tags::HASC, 0, 0)], &build_ivs(&[100], &[]));
    let sfnt = build_sfnt(
        SFNT_TRUETYPE,
        vec![
            (tags::HEAD, build_head(1000, [-50, -250, 950, 900], true)),
            (tags::MAXP, build_maxp(2)),
            (tags::POST, post),
            (tags::HHEA, build_hhea(800, -200, 40, 600, 1)),
            (tags::OS2, os2),
            (tags::HMTX, hmtx.clone()),
            (tags::MVAR, mvar),
        ],
    );
    let font = FontRef::from_data(&sfnt).unwrap();
    let g0 = GlyphId(0);
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -1.0, -f32::MIN_POSITIVE] {
        let m = font.scaled_metrics(Some(bad), &[F2Dot14::ONE]);
        assert_eq!((m.units_per_em, m.glyph_count, m.is_monospace), (1000, 2, true));
        eq_all(&[(m.italic_angle, -12.0)]);
        assert_eq!((m.ascent.to_bits(), m.descent.to_bits(), m.leading.to_bits()), (0, 0, 0));
        assert!(
            m.cap_height.is_none()
                && m.x_height.is_none()
                && m.average_width.is_none()
                && m.max_width.is_none()
                && m.underline.is_none()
                && m.strikeout.is_none()
                && m.bounds.is_none()
        );
        assert!(font.advance_width(g0, Some(bad), &[]).is_none());
        assert!(font.lsb(g0, Some(bad), &[]).is_none());
    }

    // Missing `head` (upem == 0) still rejects negative/non-finite ppem.
    let no_head = build_sfnt(
        SFNT_TRUETYPE,
        vec![
            (tags::HHEA, build_hhea(800, -200, 0, 600, 1)),
            (tags::MAXP, build_maxp(2)),
            (tags::HMTX, hmtx),
        ],
    );
    let nf = FontRef::from_data(&no_head).unwrap();
    let nm = nf.scaled_metrics(Some(-16.0), &[]);
    assert_eq!((nm.units_per_em, nm.ascent, nm.descent), (0, 0.0, 0.0));
    assert!(nm.max_width.is_none() && nf.advance_width(g0, Some(-16.0), &[]).is_none());
    for zero in [0.0f32, -0.0] {
        eq_bits(nf.advance_width(g0, Some(zero), &[]), 0.0);
        eq_bits(nf.lsb(g0, Some(zero), &[]), 0.0);
    }
    assert!(nf.advance_width(GlyphId(9), Some(0.0), &[]).is_none());

    // Zero (including -0.0) stays accepted and yields finite zeroed metrics.
    for zero in [0.0f32, -0.0] {
        eq_bits(font.advance_width(g0, Some(zero), &[]), 0.0);
        eq_bits(font.lsb(g0, Some(zero), &[]), 0.0);
    }
    let z = font.scaled_metrics(Some(0.0), &[]);
    assert_eq!((z.ascent, z.descent, z.leading, z.cap_height), (0.0, 0.0, 0.0, Some(0.0)));
    let zb = z.bounds.unwrap();
    assert!(zb.x_min <= zb.x_max && zb.y_min <= zb.y_max && zb.x_max == 0.0 && zb.y_max == 0.0);
    assert_eq!(font.scaled_metrics(Some(-0.0), &[]).ascent.to_bits(), 0);

    // Large finite ppem falls back to f64 instead of truncating or wrapping fixed-point math.
    eq_bits(font.advance_width(g0, Some(100_000.0), &[]), 50_000.0);
    eq_bits(font.advance_width(g0, Some(1_000_000.0), &[]), 500_000.0);
    eq_bits(font.advance_width(g0, Some(33_554_432.0), &[]), 16_777_216.0);
    eq_bits(
        font.lsb(g0, Some(33_554_432.0), &[]),
        (-50.0_f64 * 33_554_432.0_f64 / 1000.0_f64) as f32,
    );
    eq_bits(
        font.advance_width(g0, Some(f32::MAX), &[]),
        (500.0_f64 * f64::from(f32::MAX) / 1000.0_f64) as f32,
    );

    // Overflow past f32::MAX / f32::MIN returns None.
    let mut hmtx_ov = Vec::new();
    pu16(&mut hmtx_ov, 500);
    pi16(&mut hmtx_ov, -500);
    // In scaled_metrics, base + MVAR delta are summed in f64 before scaling and clamped to finite f32.
    let ov_mvar = build_mvar(&[(tags::HASC, 0, 0), (tags::HDSC, 0, 1)], &build_ivs(&[-500, -500], &[]));
    let ov_sfnt = build_sfnt(
        SFNT_TRUETYPE,
        vec![
            (tags::HEAD, build_head(250, [0; 4], true)),
            (tags::HHEA, build_hhea(500, -500, 0, 500, 1)),
            (tags::MAXP, build_maxp(1)),
            (tags::HMTX, hmtx_ov),
            (tags::MVAR, ov_mvar),
        ],
    );
    let ov = FontRef::from_data(&ov_sfnt).unwrap();
    assert!(ov.advance_width(g0, Some(f32::MAX), &[]).is_none());
    assert!(ov.lsb(g0, Some(f32::MAX), &[]).is_none());
    let sm = ov.scaled_metrics(Some(f32::MAX), &[F2Dot14::ONE]);
    assert_eq!(sm.max_width, Some(f32::MAX));
    assert_eq!(sm.ascent.to_bits(), 0); // 500 + (-500) = 0, not Inf - Inf = NaN
    assert_eq!(sm.descent, -f32::MAX);
}
