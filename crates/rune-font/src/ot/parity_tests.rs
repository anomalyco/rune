use alloc::vec;
use alloc::vec::Vec;
use core::str::FromStr;

use crate::be::{F2Dot14, Tag, tags};
use crate::ot::buffer::{BufferClusterLevel, GlyphBuffer, UnicodeBuffer, Variation};
use crate::ot::features::{Feature, TAG_DNOM, TAG_FRAC, TAG_NUMR, TAG_RAND, TAG_RVRN};
use crate::ot::lang::{LangTags, Language};
use crate::ot::shape::{DEFAULT_FEATURES, Direction, ShapePlan};
use crate::ot::shaper::{ShapeOptions, ShaperData, ShaperInstance};
use crate::sfnt::{FontRef, SFNT_TRUETYPE};

pub(super) fn pu16(o: &mut Vec<u8>, v: u16) {
    o.extend_from_slice(&v.to_be_bytes());
}
pub(super) fn pi16(o: &mut Vec<u8>, v: i16) {
    o.extend_from_slice(&v.to_be_bytes());
}
pub(super) fn pu32(o: &mut Vec<u8>, v: u32) {
    o.extend_from_slice(&v.to_be_bytes());
}
#[cfg(feature = "aat")]
pub(super) fn pi32(o: &mut Vec<u8>, v: i32) {
    o.extend_from_slice(&v.to_be_bytes());
}

pub(super) fn build_sfnt(mut tables: Vec<(Tag, Vec<u8>)>) -> Vec<u8> {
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

pub(super) fn base_tables(
    num_glyphs: u16,
    cmap_entries: &[(char, u16)],
    advances: &[u16],
) -> Vec<(Tag, Vec<u8>)> {
    let mut head = vec![0u8; 54];
    head[18..20].copy_from_slice(&1000u16.to_be_bytes());
    let mut hhea = vec![0u8; 36];
    hhea[34..36].copy_from_slice(&num_glyphs.to_be_bytes());
    let mut maxp = Vec::new();
    pu32(&mut maxp, 0x0001_0000);
    pu16(&mut maxp, num_glyphs);
    let mut hmtx = Vec::new();
    for i in 0..num_glyphs as usize {
        pu16(&mut hmtx, advances.get(i).copied().unwrap_or(500));
        pi16(&mut hmtx, 0);
    }
    let mut sorted = cmap_entries.to_vec();
    sorted.sort_unstable_by_key(|(c, _)| *c as u32);
    let mut sub = Vec::new();
    pu16(&mut sub, 12);
    pu16(&mut sub, 0);
    pu32(&mut sub, (16 + sorted.len() * 12) as u32);
    pu32(&mut sub, 0);
    pu32(&mut sub, sorted.len() as u32);
    for (ch, gid) in sorted {
        pu32(&mut sub, ch as u32);
        pu32(&mut sub, ch as u32);
        pu32(&mut sub, gid as u32);
    }
    let mut cmap = Vec::new();
    pu16(&mut cmap, 0);
    pu16(&mut cmap, 1);
    pu16(&mut cmap, 3);
    pu16(&mut cmap, 10);
    pu32(&mut cmap, 12);
    cmap.extend_from_slice(&sub);
    vec![
        (tags::HEAD, head),
        (tags::HHEA, hhea),
        (tags::MAXP, maxp),
        (tags::HMTX, hmtx),
        (tags::CMAP, cmap),
    ]
}

pub(super) fn cov1(gids: &[u16]) -> Vec<u8> {
    let mut o = Vec::new();
    pu16(&mut o, 1);
    pu16(&mut o, gids.len() as u16);
    for &g in gids {
        pu16(&mut o, g);
    }
    o
}

pub(super) fn build_lookup(ltype: u16, subs: &[&[u8]]) -> Vec<u8> {
    let mut o = Vec::new();
    pu16(&mut o, ltype);
    pu16(&mut o, 0);
    pu16(&mut o, subs.len() as u16);
    let mut off = 6 + subs.len() * 2;
    for s in subs {
        pu16(&mut o, off as u16);
        off += s.len();
    }
    for s in subs {
        o.extend_from_slice(s);
    }
    o
}

pub(super) fn gsub_single2(from: &[u16], to: &[u16]) -> Vec<u8> {
    let c = cov1(from);
    let mut o = Vec::new();
    pu16(&mut o, 2);
    pu16(&mut o, (6 + to.len() * 2) as u16);
    pu16(&mut o, to.len() as u16);
    for &g in to {
        pu16(&mut o, g);
    }
    o.extend_from_slice(&c);
    o
}

pub(super) fn build_layout_langs(
    script: Tag,
    dflt_feats: &[u16],
    langs: &[(Tag, &[u16])],
    features: &[(Tag, &[u16])],
    lookups: &[Vec<u8>],
) -> Vec<u8> {
    let mut st = Vec::new();
    let dflt_off = 4 + langs.len() * 6;
    pu16(&mut st, dflt_off as u16);
    pu16(&mut st, langs.len() as u16);
    let mut ls_off = dflt_off + 6 + dflt_feats.len() * 2;
    for &(ltag, lfeats) in langs {
        st.extend_from_slice(&ltag.to_bytes());
        pu16(&mut st, ls_off as u16);
        ls_off += 6 + lfeats.len() * 2;
    }
    for f in [dflt_feats]
        .into_iter()
        .chain(langs.iter().map(|(_, lf)| *lf))
    {
        pu16(&mut st, 0);
        pu16(&mut st, 0xFFFF);
        pu16(&mut st, f.len() as u16);
        for &fi in f {
            pu16(&mut st, fi);
        }
    }
    let mut sl = Vec::new();
    pu16(&mut sl, 1);
    sl.extend_from_slice(&script.to_bytes());
    pu16(&mut sl, 8);
    sl.extend_from_slice(&st);

    let mut fl = Vec::new();
    pu16(&mut fl, features.len() as u16);
    let mut f_off = 2 + features.len() * 6;
    for (tag, lidxs) in features {
        fl.extend_from_slice(&tag.to_bytes());
        pu16(&mut fl, f_off as u16);
        f_off += 4 + lidxs.len() * 2;
    }
    for (_, lidxs) in features {
        pu16(&mut fl, 0);
        pu16(&mut fl, lidxs.len() as u16);
        for &li in *lidxs {
            pu16(&mut fl, li);
        }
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
    pu16(&mut out, 1);
    pu16(&mut out, 0);
    pu16(&mut out, 10);
    pu16(&mut out, (10 + sl.len()) as u16);
    pu16(&mut out, (10 + sl.len() + fl.len()) as u16);
    out.extend_from_slice(&sl);
    out.extend_from_slice(&fl);
    out.extend_from_slice(&ll);
    out
}

pub(super) fn shape_buf(
    bytes: &[u8],
    script: Tag,
    dir: Direction,
    lang: Option<&str>,
    feats: &[Feature],
    point_size: Option<f32>,
    setup: impl FnOnce(&mut UnicodeBuffer),
) -> GlyphBuffer {
    let font = FontRef::from_data(bytes).unwrap();
    let data = ShaperData::new(&font);
    let shaper = data.shaper(&font).build();
    let parsed_lang = lang.map(|l| Language::from_str(l).unwrap());
    let plan =
        ShapePlan::for_shaper(&shaper, dir, Some(script), parsed_lang.as_ref(), feats).unwrap();
    let mut buf = UnicodeBuffer::new();
    buf.set_direction(dir);
    buf.set_script(script);
    if let Some(l) = parsed_lang {
        buf.set_language(l);
    }
    setup(&mut buf);
    shaper.shape(
        buf,
        ShapeOptions::new()
            .plan(Some(&plan))
            .features(feats)
            .point_size(point_size),
    )
}

#[test]
fn bcp47_language_mapping_and_locl_resolution() {
    let tags_of = |s: &str| Language::from_str(s).unwrap().to_opentype_tags();
    assert_eq!(tags_of("ja").as_slice(), &[Tag::new(*b"JAN ")]);
    assert_eq!(tags_of("ko").as_slice(), &[Tag::new(*b"KOR ")]);
    assert_eq!(tags_of("zh-CN").as_slice(), &[Tag::new(*b"ZHS ")]);
    assert_eq!(tags_of("zh_Hans").as_slice(), &[Tag::new(*b"ZHS ")]);
    assert_eq!(tags_of("zh-TW").as_slice(), &[Tag::new(*b"ZHT ")]);
    assert_eq!(tags_of("zh-Hant").as_slice(), &[Tag::new(*b"ZHT ")]);
    assert_eq!(
        tags_of("zh-HK").as_slice(),
        &[Tag::new(*b"ZHH "), Tag::new(*b"ZHT ")]
    );
    assert_eq!(
        tags_of("zh-MO").as_slice(),
        &[Tag::new(*b"ZHH "), Tag::new(*b"ZHT ")]
    );
    assert_eq!(tags_of("zh-Hans-HK").as_slice(), &[Tag::new(*b"ZHS ")]);
    assert_eq!(tags_of("sr").as_slice(), &[Tag::new(*b"SRB ")]);
    assert_eq!(tags_of("tr").as_slice(), &[Tag::new(*b"TRK ")]);
    assert_eq!(tags_of("ro").as_slice(), &[Tag::new(*b"ROM ")]);
    assert_eq!(
        tags_of("ro-MD").as_slice(),
        &[Tag::new(*b"MOL "), Tag::new(*b"ROM ")]
    );
    assert_eq!(tags_of("bg").as_slice(), &[Tag::new(*b"BGR ")]);
    assert_eq!(
        tags_of("el-polyton").as_slice(),
        &[Tag::new(*b"PGR "), Tag::new(*b"ELL ")]
    );
    assert_eq!(
        tags_of("ar-MA").as_slice(),
        &[Tag::new(*b"MOR "), Tag::new(*b"ARA ")]
    );
    assert_eq!(
        Variation::default(),
        Variation {
            tag: Tag::new([0; 4]),
            value: 0.0
        }
    );
    assert_eq!(LangTags::default(), LangTags::EMPTY);
    assert_eq!(tags_of("x-hbotabcd").as_slice(), &[Tag::new(*b"ABCD")]);
    assert_eq!(
        tags_of("fa-x-hbotabc-zxc").as_slice(),
        &[Tag::new(*b"ABC ")]
    );
    assert_eq!(
        tags_of("my-x-hbot-4d4f4e54-zxc").as_slice(),
        &[Tag::new(*b"MONT")]
    );
    assert_eq!(tags_of("x-hbot-44464c54").as_slice(), &[Tag::new(*b"dflt")]);
    assert_eq!(tags_of("x-hbot-64666c74").as_slice(), &[Tag::new(*b"DFLT")]);
    assert!(tags_of("asdf-x-hbot-zxc").is_empty());
    assert!(Language::from_str("").is_err());
    assert!(Language::from_str("en--US").is_err());
    assert!(Language::from_str("en!").is_err());

    // `zh-HK` tries `ZHH ` then falls back to `ZHT ` when only `ZHT ` is defined in `GSUB`.
    let l_zhs = build_lookup(1, &[&gsub_single2(&[1], &[2])]);
    let l_zht = build_lookup(1, &[&gsub_single2(&[1], &[3])]);
    let gsub = build_layout_langs(
        Tag::new(*b"hani"),
        &[],
        &[(Tag::new(*b"ZHS "), &[0]), (Tag::new(*b"ZHT "), &[1])],
        &[(tags::LOCL, &[0]), (tags::LOCL, &[1])],
        &[l_zhs, l_zht],
    );
    let mut tables = base_tables(8, &[('\u{4E00}', 1)], &[1000; 8]);
    tables.push((tags::GSUB, gsub));
    let sfnt = build_sfnt(tables);

    let g_cn = shape_buf(
        &sfnt,
        Tag::new(*b"hani"),
        Direction::LeftToRight,
        Some("zh-CN"),
        &[],
        None,
        |b| b.add('\u{4E00}', 0),
    );
    let g_hk = shape_buf(
        &sfnt,
        Tag::new(*b"hani"),
        Direction::LeftToRight,
        Some("zh-HK"),
        &[],
        None,
        |b| b.add('\u{4E00}', 0),
    );
    assert_eq!(g_cn.glyph_infos()[0].glyph_id, 2);
    assert_eq!(g_hk.glyph_infos()[0].glyph_id, 3);
}

#[test]
fn pre_post_context_gsub_gpos_and_arabic_joining() {
    // GSUB: L0 single 2 -> 5; L1 ChainContext fmt 3: back=[1], in=[2], look=[3] => L0 at 0.
    let l0 = build_lookup(1, &[&gsub_single2(&[2], &[5])]);
    let c1 = cov1(&[1]);
    let c2 = cov1(&[2]);
    let c3 = cov1(&[3]);
    let mut s6 = Vec::new();
    let o1 = 20u16;
    let o2 = o1 + c1.len() as u16;
    let o3 = o2 + c2.len() as u16;
    for v in [3u16, 1, o1, 1, o2, 1, o3, 1, 0, 0] {
        pu16(&mut s6, v);
    }
    s6.extend_from_slice(&c1);
    s6.extend_from_slice(&c2);
    s6.extend_from_slice(&c3);
    let l1 = build_lookup(6, &[&s6]);

    // Arabic joining: beh (gid 10) -> isol=11, init=12, medi=13, fina=14.
    let la_isol = build_lookup(1, &[&gsub_single2(&[10], &[11])]);
    let la_init = build_lookup(1, &[&gsub_single2(&[10], &[12])]);
    let la_medi = build_lookup(1, &[&gsub_single2(&[10], &[13])]);
    let la_fina = build_lookup(1, &[&gsub_single2(&[10], &[14])]);
    let gsub = build_layout_langs(
        tags::DFLT,
        &[0, 1, 2, 3, 4],
        &[],
        &[
            (tags::CALT, &[1]),
            (tags::ISOL, &[2]),
            (tags::INIT, &[3]),
            (tags::MEDI, &[4]),
            (tags::FINA, &[5]),
        ],
        &[l0, l1, la_isol, la_init, la_medi, la_fina],
    );
    // GPOS: L0 SinglePos gid 5 xAdv +25; L1 ChainContext fmt 3: back=[1], in=[5], look=[3] => L0.
    let c5 = cov1(&[5]);
    let mut gp0 = Vec::new();
    pu16(&mut gp0, 1);
    pu16(&mut gp0, 8);
    pu16(&mut gp0, 0x0004);
    pi16(&mut gp0, 25);
    gp0.extend_from_slice(&c5);
    let mut gp8 = Vec::new();
    let po1 = 20u16;
    let po2 = po1 + c1.len() as u16;
    let po3 = po2 + c5.len() as u16;
    for v in [3u16, 1, po1, 1, po2, 1, po3, 1, 0, 0] {
        pu16(&mut gp8, v);
    }
    gp8.extend_from_slice(&c1);
    gp8.extend_from_slice(&c5);
    gp8.extend_from_slice(&c3);
    let gpos = build_layout_langs(
        tags::DFLT,
        &[0],
        &[],
        &[(tags::KERN, &[1])],
        &[build_lookup(1, &[&gp0]), build_lookup(8, &[&gp8])],
    );

    let mut t = base_tables(
        16,
        &[
            ('x', 1),
            ('y', 2),
            ('z', 3),
            ('\u{0628}', 10),
            ('\u{064E}', 15),
        ],
        &[500; 16],
    );
    t.push((tags::GSUB, gsub));
    t.push((tags::GPOS, gpos));
    let sfnt = build_sfnt(t);

    let g_ctx = shape_buf(
        &sfnt,
        tags::LATN,
        Direction::LeftToRight,
        None,
        &[],
        None,
        |b| {
            b.add('y', 0);
            b.set_pre_context("ax");
            b.set_post_context("zw");
        },
    );
    assert_eq!(g_ctx.len(), 1);
    assert_eq!(g_ctx.glyph_infos()[0].glyph_id, 5);
    assert_eq!(g_ctx.glyph_positions()[0].x_advance, 525);

    let g_cp = shape_buf(
        &sfnt,
        tags::LATN,
        Direction::LeftToRight,
        None,
        &[],
        None,
        |b| {
            b.add('y', 0);
            b.set_pre_context_codepoints(&[u32::from('x'), u32::from('a')]);
            b.set_post_context_codepoints(&[u32::from('z')]);
        },
    );
    assert_eq!(g_cp.glyph_infos()[0].glyph_id, 5);

    let g_no = shape_buf(
        &sfnt,
        tags::LATN,
        Direction::LeftToRight,
        None,
        &[],
        None,
        |b| {
            b.add('y', 0);
        },
    );
    assert_eq!(g_no.glyph_infos()[0].glyph_id, 2);

    let g_medi = shape_buf(
        &sfnt,
        tags::ARAB,
        Direction::RightToLeft,
        None,
        &[],
        None,
        |b| {
            b.add('\u{0628}', 0);
            b.set_pre_context("\u{0628}\u{064E}");
            b.set_post_context("\u{064E}\u{0628}");
        },
    );
    assert_eq!(g_medi.len(), 1);
    assert_eq!(g_medi.glyph_infos()[0].glyph_id, 13);
}

#[test]
fn ranged_features_fractions_defaults_fallback_and_zero_alloc_reuse() {
    for tag in [
        tags::ABVM,
        tags::BLWM,
        tags::CURS,
        tags::DIST,
        TAG_RAND,
        TAG_RVRN,
    ] {
        assert!(DEFAULT_FEATURES.contains(&tag), "missing default {tag}");
    }
    let l_smcp = build_lookup(1, &[&gsub_single2(&[1], &[5])]);
    let l_numr = build_lookup(1, &[&gsub_single2(&[2], &[6])]);
    let l_frac = build_lookup(1, &[&gsub_single2(&[3], &[7])]);
    let l_dnom = build_lookup(1, &[&gsub_single2(&[2], &[8])]);
    let gsub = build_layout_langs(
        tags::DFLT,
        &[0, 1, 2, 3],
        &[],
        &[
            (tags::SMCP, &[0]),
            (TAG_NUMR, &[1]),
            (TAG_FRAC, &[2]),
            (TAG_DNOM, &[3]),
        ],
        &[l_smcp, l_numr, l_frac, l_dnom],
    );
    // Include a minimal glyf/loca for base 'a' (gid 1: [0,0]..[400,500]) and mark '\u{0301}' (gid 4: [0,100]..[100,200]).
    let make_rect_glyph = |x0: i16, y0: i16, x1: i16, y1: i16| -> Vec<u8> {
        let mut g = Vec::new();
        pi16(&mut g, 1);
        pi16(&mut g, x0);
        pi16(&mut g, y0);
        pi16(&mut g, x1);
        pi16(&mut g, y1);
        pu16(&mut g, 3); // endPtsOfContours[0]
        pu16(&mut g, 0); // instructionLength
        g.extend_from_slice(&[0x01, 0x01, 0x01, 0x01]); // 4 on-curve, 16-bit deltas
        for dx in [x0, x1 - x0, 0, x0 - x1] {
            pi16(&mut g, dx);
        }
        for dy in [y0, 0, y1 - y0, 0] {
            pi16(&mut g, dy);
        }
        if g.len() % 2 != 0 {
            g.push(0);
        }
        g
    };
    let g_base = make_rect_glyph(0, 0, 400, 500);
    let g_mark = make_rect_glyph(0, 100, 100, 200);
    let mut glyf = Vec::new();
    let mut loca = Vec::new();
    pu16(&mut loca, 0); // gid 0
    pu16(&mut loca, (glyf.len() / 2) as u16); // gid 1 start
    glyf.extend_from_slice(&g_base);
    pu16(&mut loca, (glyf.len() / 2) as u16); // gid 2
    pu16(&mut loca, (glyf.len() / 2) as u16); // gid 3
    pu16(&mut loca, (glyf.len() / 2) as u16); // gid 4 start
    glyf.extend_from_slice(&g_mark);
    for _ in 5..=10 {
        pu16(&mut loca, (glyf.len() / 2) as u16);
    }

    let mut t = base_tables(
        10,
        &[('a', 1), ('1', 2), ('\u{2044}', 3), ('\u{0301}', 4)],
        &[0, 500, 500, 300, 250, 500, 500, 300, 500, 500],
    );
    t.push((tags::GSUB, gsub));
    t.push((tags::GLYF, glyf));
    t.push((tags::LOCA, loca));
    let sfnt = build_sfnt(t);

    // Ranged `smcp` applies only on clusters 1..3.
    let ranged = [Feature::with_range(tags::SMCP, 1, 1, 3)];
    let g_r = shape_buf(
        &sfnt,
        tags::LATN,
        Direction::LeftToRight,
        None,
        &ranged,
        None,
        |b| {
            b.set_cluster_level(BufferClusterLevel::MonotoneCharacters);
            for i in 0..4u32 {
                b.add('a', i);
            }
        },
    );
    let r_gids: Vec<u32> = g_r.glyph_infos().iter().map(|i| i.glyph_id).collect();
    assert_eq!(r_gids, [1, 5, 5, 1]);

    // Auto U+2044 fraction masking.
    let g_f = shape_buf(
        &sfnt,
        tags::LATN,
        Direction::LeftToRight,
        None,
        &[],
        None,
        |b| {
            b.push_str("1\u{2044}1 1");
        },
    );
    let f_gids: Vec<u32> = g_f.glyph_infos().iter().map(|i| i.glyph_id).collect();
    assert_eq!(f_gids[0..3], [6, 7, 8]);
    assert_eq!(f_gids[4], 2);

    // MonotoneCharacters keeps distinct mark cluster; fallback zeroes advance & lifts mark.
    let g_mc = shape_buf(
        &sfnt,
        tags::LATN,
        Direction::LeftToRight,
        None,
        &[],
        None,
        |b| {
            b.set_cluster_level(BufferClusterLevel::MonotoneCharacters);
            b.add('a', 0);
            b.add('\u{0301}', 1);
        },
    );
    assert_eq!(g_mc.glyph_infos()[0].cluster, 0);
    assert_eq!(g_mc.glyph_infos()[1].cluster, 1);
    assert_eq!(g_mc.glyph_positions()[1].x_advance, 0);
    assert!(g_mc.glyph_positions()[1].y_offset > 0);

    // MonotoneGraphemes merges combining mark cluster into base.
    let g_mg = shape_buf(
        &sfnt,
        tags::LATN,
        Direction::LeftToRight,
        None,
        &[],
        None,
        |b| {
            b.set_cluster_level(BufferClusterLevel::MonotoneGraphemes);
            b.add('a', 0);
            b.add('\u{0301}', 1);
        },
    );
    assert_eq!(g_mg.glyph_infos()[1].cluster, 0);

    // Warm buffer reuse preserves pointer & capacity (0 heap allocations).
    let font = FontRef::from_data(&sfnt).unwrap();
    let data = ShaperData::new(&font);
    let inst = ShaperInstance::from_coords(&font, &[F2Dot14::ZERO]);
    let shaper = data.shaper(&font).instance(Some(&inst)).build();
    let plan = ShapePlan::for_shaper(&shaper, Direction::LeftToRight, Some(tags::LATN), None, &[])
        .unwrap();
    let mut ubuf = UnicodeBuffer::new();
    ubuf.reserve(64);
    for _ in 0..32 {
        ubuf.add('a', 0);
    }
    let gb_warm = shaper.shape(ubuf, ShapeOptions::new().plan(Some(&plan)));
    let info_ptr = gb_warm.glyph_infos().as_ptr();
    let pos_ptr = gb_warm.glyph_positions().as_ptr();
    let info_cap = gb_warm.info_capacity();
    let pos_cap = gb_warm.position_capacity();
    let mut ubuf2 = gb_warm.clear();
    ubuf2.add('a', 0);
    ubuf2.add('1', 1);
    let gb_next = shaper.shape(ubuf2, ShapeOptions::new().plan(Some(&plan)));
    assert_eq!(gb_next.glyph_infos().as_ptr(), info_ptr);
    assert_eq!(gb_next.glyph_positions().as_ptr(), pos_ptr);
    assert_eq!(gb_next.info_capacity(), info_cap);
    assert_eq!(gb_next.position_capacity(), pos_cap);
}
