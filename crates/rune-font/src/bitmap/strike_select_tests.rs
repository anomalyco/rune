use alloc::vec;
use alloc::vec::Vec;

use super::*;
use crate::be::{GlyphId, Tag, tags};
use crate::error::FontError;
use crate::sfnt::{FontRef, SFNT_TRUETYPE};

fn pu16(o: &mut Vec<u8>, v: u16) {
    o.extend_from_slice(&v.to_be_bytes());
}
fn pi16(o: &mut Vec<u8>, v: i16) {
    o.extend_from_slice(&v.to_be_bytes());
}
fn pu32(o: &mut Vec<u8>, v: u32) {
    o.extend_from_slice(&v.to_be_bytes());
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

fn fake_png(w: u32, h: u32) -> Vec<u8> {
    let mut p = Vec::from(&b"\x89PNG\r\n\x1a\n"[..]);
    pu32(&mut p, 13);
    p.extend_from_slice(b"IHDR");
    pu32(&mut p, w);
    pu32(&mut p, h);
    p
}

fn core_tables(
    num_glyphs: u16,
    lsbs: &[i16],
    long_loca: bool,
    glyf_headers: Option<&[Option<(i16, i16)>]>,
) -> Vec<(Tag, Vec<u8>)> {
    let mut head = vec![0u8; 54];
    head[18..20].copy_from_slice(&1000u16.to_be_bytes());
    head[50..52].copy_from_slice(&(if long_loca { 1i16 } else { 0i16 }).to_be_bytes());
    let mut hhea = vec![0u8; 36];
    hhea[34..36].copy_from_slice(&num_glyphs.to_be_bytes());
    let mut maxp = Vec::new();
    pu32(&mut maxp, 0x0000_5000);
    pu16(&mut maxp, num_glyphs);
    let mut hmtx = Vec::new();
    for i in 0..num_glyphs as usize {
        pu16(&mut hmtx, 600);
        pi16(&mut hmtx, lsbs.get(i).copied().unwrap_or(0));
    }
    let mut tables = vec![
        (tags::HEAD, head),
        (tags::HHEA, hhea),
        (tags::MAXP, maxp),
        (tags::HMTX, hmtx),
    ];
    if let Some(headers) = glyf_headers {
        let mut loca = Vec::new();
        let mut glyf = Vec::new();
        for g in 0..num_glyphs as usize {
            if long_loca {
                pu32(&mut loca, glyf.len() as u32);
            } else {
                pu16(&mut loca, (glyf.len() / 2) as u16);
            }
            if let Some(&(contours, y_min)) = headers.get(g).and_then(|o| o.as_ref()) {
                pi16(&mut glyf, contours);
                pi16(&mut glyf, 0);
                pi16(&mut glyf, y_min);
                pi16(&mut glyf, 100);
                pi16(&mut glyf, 100);
                if contours >= 0 {
                    pu16(&mut glyf, 0); // instructionLength (SimpleGlyph::MIN_SIZE = 12)
                }
            }
        }
        if long_loca {
            pu32(&mut loca, glyf.len() as u32);
        } else {
            pu16(&mut loca, (glyf.len() / 2) as u16);
        }
        tables.push((tags::LOCA, loca));
        tables.push((tags::GLYF, glyf));
    }
    tables
}

fn build_sbix(num_glyphs: u16, strikes: &[(u16, &[Option<(i16, i16, Tag, &[u8])>])]) -> Vec<u8> {
    let mut out = Vec::new();
    pu16(&mut out, 1);
    pu16(&mut out, 1);
    pu32(&mut out, strikes.len() as u32);
    let mut bodies = Vec::new();
    for &(ppem, glyphs) in strikes {
        let mut s = Vec::new();
        pu16(&mut s, ppem);
        pu16(&mut s, 72);
        let mut off = 4 + (num_glyphs as usize + 1) * 4;
        for g in 0..num_glyphs as usize {
            pu32(&mut s, off as u32);
            if let Some(&(_, _, _, data)) = glyphs.get(g).and_then(|o| o.as_ref()) {
                off += 8 + data.len();
            }
        }
        pu32(&mut s, off as u32);
        for g in 0..num_glyphs as usize {
            if let Some(&(ox, oy, tag, data)) = glyphs.get(g).and_then(|o| o.as_ref()) {
                pi16(&mut s, ox);
                pi16(&mut s, oy);
                s.extend_from_slice(&tag.to_bytes());
                s.extend_from_slice(data);
            }
        }
        bodies.push(s);
    }
    let mut off = 8 + strikes.len() * 4;
    for b in &bodies {
        pu32(&mut out, off as u32);
        off += b.len();
    }
    for b in bodies {
        out.extend_from_slice(&b);
    }
    out
}

fn push_small(o: &mut Vec<u8>, h: u8, w: u8, bx: i8, by: i8, adv: u8) {
    o.extend_from_slice(&[h, w, bx as u8, by as u8, adv]);
}

fn push_big(o: &mut Vec<u8>, h: u8, w: u8, bx: i8, by: i8, adv: u8, vbx: i8, vby: i8, vadv: u8) {
    o.extend_from_slice(&[h, w, bx as u8, by as u8, adv, vbx as u8, vby as u8, vadv]);
}

struct StrikeSpec<'a> {
    ppem_x: u8,
    ppem_y: u8,
    bit_depth: u8,
    start: u16,
    end: u16,
    subtables: &'a [(u16, u16, Vec<u8>)],
}

fn build_loc(major: u16, specs: &[StrikeSpec<'_>]) -> Vec<u8> {
    let mut lists = Vec::new();
    for sp in specs {
        let mut list = Vec::new();
        let mut sub_off = sp.subtables.len() * 8;
        for (first, last, body) in sp.subtables {
            pu16(&mut list, *first);
            pu16(&mut list, *last);
            pu32(&mut list, sub_off as u32);
            sub_off += body.len();
        }
        for (_, _, body) in sp.subtables {
            list.extend_from_slice(body);
        }
        lists.push(list);
    }
    let mut out = Vec::new();
    pu16(&mut out, major);
    pu16(&mut out, 0);
    pu32(&mut out, specs.len() as u32);
    let mut list_off = 8 + specs.len() * 48;
    for (sp, list) in specs.iter().zip(&lists) {
        pu32(&mut out, list_off as u32);
        pu32(&mut out, list.len() as u32);
        pu32(&mut out, sp.subtables.len() as u32);
        pu32(&mut out, 0);
        out.extend_from_slice(&[0u8; 24]);
        pu16(&mut out, sp.start);
        pu16(&mut out, sp.end);
        out.push(sp.ppem_x);
        out.push(sp.ppem_y);
        out.push(sp.bit_depth);
        out.push(1);
        list_off += list.len();
    }
    for list in lists {
        out.extend_from_slice(&list);
    }
    out
}

fn fmt1_sub(image_format: u16, start: u32, end: u32) -> Vec<u8> {
    let mut s = Vec::new();
    pu16(&mut s, 1);
    pu16(&mut s, image_format);
    pu32(&mut s, start);
    pu32(&mut s, 0);
    pu32(&mut s, end - start);
    s
}

#[test]
fn sbix_strike_selection_and_outer_bearings() {
    let png16 = fake_png(16, 14);
    let png48 = fake_png(48, 42);
    let png64 = fake_png(64, 56);
    let dupe1 = 1u16.to_be_bytes();
    let sbix = build_sbix(
        6,
        &[
            (
                48,
                &[
                    None,
                    Some((3, -5, sbix_type::PNG, &png48)),
                    None,
                    Some((0, 0, Tag::new(*b"emjc"), b"raw")),
                    Some((1, 2, sbix_type::PNG, &png48)),
                    Some((0, 0, sbix_type::DUPE, &dupe1)),
                ],
            ),
            (
                16,
                &[
                    None,
                    Some((1, -2, sbix_type::PNG, &png16)),
                    Some((4, 6, sbix_type::PNG, &png16)),
                ],
            ),
            (64, &[None, Some((7, -9, sbix_type::PNG, &png64))]),
        ],
    );
    // g1: simple (contours=1, y_min=-120), g2: empty glyph (None), g4: zero contours, g5: composite (-1, y_min=-40)
    let headers = [
        None,
        Some((1, -120)),
        None,
        None,
        Some((0, -80)),
        Some((-1, -40)),
    ];
    for long_loca in [false, true] {
        let mut tables = core_tables(6, &[0, 25, 99, 0, 77, -15], long_loca, Some(&headers));
        tables.push((tags::SBIX, sbix.clone()));
        let bytes = build_sfnt(tables);
        let font = FontRef::from_data(&bytes).unwrap();

        let exact = select_bitmap_glyph(&font, BitmapFormat::Sbix, Some(48.0), GlyphId(1)).unwrap();
        assert_eq!(exact.ppem_x, 48.0);
        assert_eq!(exact.ppem_y, 48.0);
        assert_eq!((exact.width, exact.height), (48, 42));
        assert_eq!((exact.bearing_x, exact.bearing_y), (25.0, -120.0));
        assert_eq!((exact.inner_bearing_x, exact.inner_bearing_y), (3.0, -5.0));
        assert_eq!(exact.placement_origin, BitmapOrigin::BottomLeft);
        assert_eq!(exact.advance, None);
        assert_eq!(exact.data, BitmapData::Png(&png48));

        // Fractional ppem picks smallest >= target (48 > 16.5).
        let frac = select_bitmap_glyph(&font, BitmapFormat::Sbix, Some(16.5), GlyphId(1)).unwrap();
        assert_eq!(frac.ppem_y, 48.0);
        // Oversized and unscaled both pick largest (64).
        assert_eq!(
            select_bitmap_glyph(&font, BitmapFormat::Sbix, Some(100.0), GlyphId(1))
                .unwrap()
                .ppem_y,
            64.0
        );
        assert_eq!(
            select_bitmap_glyph(&font, BitmapFormat::Sbix, None, GlyphId(1))
                .unwrap()
                .ppem_y,
            64.0
        );
        assert_eq!(
            select_bitmap_glyph(&font, BitmapFormat::Sbix, Some(f32::NAN), GlyphId(1)),
            None
        );

        // Missing in larger strikes falls back to 16; empty glyf keeps hmtx lsb=99 and y_min=0.
        let g2 = select_bitmap_glyph(&font, BitmapFormat::Sbix, Some(64.0), GlyphId(2)).unwrap();
        assert_eq!(g2.ppem_y, 16.0);
        assert_eq!((g2.bearing_x, g2.bearing_y), (99.0, 0.0));

        // Non-PNG entry is skipped.
        assert_eq!(
            select_bitmap_glyph(&font, BitmapFormat::Sbix, Some(48.0), GlyphId(3)),
            None
        );
        // Zero-contour 12-byte glyf entry keeps hmtx lsb=77 and header y_min=-80 (matching skrifa).
        let g4 = select_bitmap_glyph(&font, BitmapFormat::Sbix, Some(48.0), GlyphId(4)).unwrap();
        assert_eq!((g4.bearing_x, g4.bearing_y), (77.0, -80.0));
        // Composite 10-byte glyf + 'dupe' uses target PNG and g5's outer bearings.
        let g5 = select_bitmap_glyph(&font, BitmapFormat::Sbix, Some(48.0), GlyphId(5)).unwrap();
        assert_eq!((g5.bearing_x, g5.bearing_y), (-15.0, -40.0));
        assert_eq!((g5.width, g5.height), (48, 42));
    }
    // Truncated 10-byte simple glyph (missing instructionLength) drops y_min while keeping lsb=77.
    let mut trunc = vec![0u8; 10];
    trunc[4..6].copy_from_slice(&(-80i16).to_be_bytes());
    let mut trunc_loca = Vec::new();
    pu16(&mut trunc_loca, 0);
    pu16(&mut trunc_loca, 5);
    let mut t_trunc = core_tables(1, &[77], false, None);
    t_trunc.push((tags::LOCA, trunc_loca));
    t_trunc.push((tags::GLYF, trunc));
    t_trunc.push((
        tags::SBIX,
        build_sbix(1, &[(48, &[Some((0, 0, sbix_type::PNG, &png48))])]),
    ));
    let trunc_bytes = build_sfnt(t_trunc);
    let f_trunc = FontRef::from_data(&trunc_bytes).unwrap();
    let g_trunc =
        select_bitmap_glyph(&f_trunc, BitmapFormat::Sbix, Some(48.0), GlyphId(0)).unwrap();
    assert_eq!((g_trunc.bearing_x, g_trunc.bearing_y), (77.0, 0.0));
}

#[test]
fn sbix_skips_malformed_ihdr_and_zero_dim_png_strikes() {
    let ok = fake_png(16, 16);
    let mut bad_len = fake_png(48, 48);
    bad_len[8..12].copy_from_slice(&12u32.to_be_bytes());
    let mut bad_tag = fake_png(48, 48);
    bad_tag[12..16].copy_from_slice(b"IDAT");
    let zero_w = fake_png(0, 48);
    let zero_h = fake_png(48, 0);
    let short = &ok[..23];
    let mut bad_sig = fake_png(48, 48);
    bad_sig[0] = 0;
    let sbix = build_sbix(
        8,
        &[
            (
                48,
                &[
                    None,
                    Some((0, 0, sbix_type::PNG, &bad_len)),
                    Some((0, 0, sbix_type::PNG, &bad_tag)),
                    Some((0, 0, sbix_type::PNG, &zero_w)),
                    Some((0, 0, sbix_type::PNG, &zero_h)),
                    Some((0, 0, sbix_type::PNG, short)),
                    Some((0, 0, sbix_type::PNG, &bad_sig)),
                    Some((0, 0, sbix_type::PNG, &zero_w)),
                ],
            ),
            (
                16,
                &[
                    None,
                    Some((0, 0, sbix_type::PNG, &ok)),
                    Some((0, 0, sbix_type::PNG, &ok)),
                    Some((0, 0, sbix_type::PNG, &ok)),
                    Some((0, 0, sbix_type::PNG, &ok)),
                    Some((0, 0, sbix_type::PNG, &ok)),
                    Some((0, 0, sbix_type::PNG, &ok)),
                    None,
                ],
            ),
        ],
    );
    let mut tables = core_tables(8, &[], false, None);
    tables.push((tags::SBIX, sbix));
    let bytes = build_sfnt(tables);
    let font = FontRef::from_data(&bytes).unwrap();
    for gid in 1..=6 {
        let g = select_bitmap_glyph(&font, BitmapFormat::Sbix, Some(48.0), GlyphId(gid)).unwrap();
        assert_eq!((g.ppem_y, g.width, g.height), (16.0, 16, 16));
    }
    assert_eq!(
        select_bitmap_glyph(&font, BitmapFormat::Sbix, Some(48.0), GlyphId(7)),
        None
    );
}

#[test]
fn sbix_has_non_png_glyph_follows_single_dupe_hop() {
    let emjc = Tag::new(*b"emjc");
    let to_2 = 2u16.to_be_bytes();
    let to_0 = 0u16.to_be_bytes();
    let to_4 = 4u16.to_be_bytes();
    let to_6 = 6u16.to_be_bytes();
    let to_5 = 5u16.to_be_bytes();
    let to_oob = 99u16.to_be_bytes();
    let raw = build_sbix(
        10,
        &[
            (20, &[None, Some((0, 0, sbix_type::PNG, &[1]))]),
            (
                160,
                &[
                    Some((0, 0, sbix_type::DUPE, &to_2)),   // 0 -> 2 (emjc) => true
                    Some((0, 0, sbix_type::DUPE, &to_0)),   // 1 -> 0 (dupe) => true (2-hop)
                    Some((0, 0, emjc, &[9])),               // 2: emjc => true
                    Some((0, 0, sbix_type::DUPE, &to_4)),   // 3 -> 4 (empty) => false
                    None,                                   // 4: empty => false
                    Some((0, 0, sbix_type::DUPE, &to_6)),   // 5 -> 6 (png) => false
                    Some((0, 0, sbix_type::PNG, &[7])),     // 6: png => false
                    Some((0, 0, sbix_type::DUPE, &to_5)),   // 7 -> 5 (dupe) => true (2-hop to png)
                    Some((0, 0, sbix_type::DUPE, &to_oob)), // 8 -> OOB => false
                    Some((0, 0, sbix_type::DUPE, &[0])),    // 9: truncated dupe => false
                ],
            ),
        ],
    );
    let sbix = Sbix::parse(&raw, 10).unwrap();
    assert!(sbix.has_non_png_glyph(0));
    assert!(sbix.has_non_png_glyph(1));
    assert!(sbix.has_non_png_glyph(2));
    assert!(!sbix.has_non_png_glyph(3));
    assert!(!sbix.has_non_png_glyph(4));
    assert!(!sbix.has_non_png_glyph(5));
    assert!(!sbix.has_non_png_glyph(6));
    assert!(sbix.has_non_png_glyph(7));
    assert!(!sbix.has_non_png_glyph(8));
    assert!(!sbix.has_non_png_glyph(9));
    assert!(!sbix.has_non_png_glyph(500));
}

#[test]
fn cbdt_bgra_formats_1_2_6_7_png_17_18_19_and_truncation() {
    let mut cbdt = Vec::new();
    pu16(&mut cbdt, 3);
    pu16(&mut cbdt, 0);

    let px1 = [1u8, 2, 3, 255, 4, 5, 6, 128]; // 2x1 BGRA
    let o1 = cbdt.len() as u32;
    push_small(&mut cbdt, 1, 2, -1, 3, 4);
    cbdt.extend_from_slice(&px1);
    cbdt.extend_from_slice(&[0xEE, 0xEE]); // trailing pad trimmed by cbdt.rs
    let e1 = cbdt.len() as u32;

    let o2 = cbdt.len() as u32;
    push_small(&mut cbdt, 1, 2, 2, 5, 6);
    cbdt.extend_from_slice(&px1);
    let e2 = cbdt.len() as u32;

    let o6 = cbdt.len() as u32;
    push_big(&mut cbdt, 1, 2, 3, 7, 8, -9, -10, 99);
    cbdt.extend_from_slice(&px1);
    let e6 = cbdt.len() as u32;

    let o7 = cbdt.len() as u32;
    push_big(&mut cbdt, 1, 2, 4, 9, 10, -1, -2, 88);
    cbdt.extend_from_slice(&px1);
    let e7 = cbdt.len() as u32;

    // Truncated 32-bit format 1 (2x1 needs 8 bytes, only 7 present).
    let ot = cbdt.len() as u32;
    push_small(&mut cbdt, 1, 2, 0, 1, 2);
    cbdt.extend_from_slice(&px1[..7]);
    let et = cbdt.len() as u32;

    let png = fake_png(2, 1);
    let o17 = cbdt.len() as u32;
    push_small(&mut cbdt, 1, 2, 0, 2, 3);
    pu32(&mut cbdt, png.len() as u32);
    cbdt.extend_from_slice(&png);
    let e17 = cbdt.len() as u32;

    let o18 = cbdt.len() as u32;
    push_big(&mut cbdt, 1, 2, 1, 4, 5, -5, -5, 50);
    pu32(&mut cbdt, png.len() as u32);
    cbdt.extend_from_slice(&png);
    let e18 = cbdt.len() as u32;

    let o19 = cbdt.len() as u32;
    pu32(&mut cbdt, png.len() as u32);
    cbdt.extend_from_slice(&png);
    let mut s19 = Vec::new();
    pu16(&mut s19, 2);
    pu16(&mut s19, 19);
    pu32(&mut s19, o19);
    pu32(&mut s19, (cbdt.len() as u32) - o19);
    push_big(&mut s19, 1, 2, 5, 6, 7, -3, -3, 33);

    let subs = [
        (1, 1, fmt1_sub(1, o1, e1)),
        (2, 2, fmt1_sub(2, o2, e2)),
        (3, 3, fmt1_sub(6, o6, e6)),
        (4, 4, fmt1_sub(7, o7, e7)),
        (5, 5, fmt1_sub(1, ot, et)),
        (6, 6, fmt1_sub(17, o17, e17)),
        (7, 7, fmt1_sub(18, o18, e18)),
        (8, 8, s19),
    ];
    let cblc = build_loc(
        3,
        &[StrikeSpec {
            ppem_x: 32,
            ppem_y: 32,
            bit_depth: 32,
            start: 1,
            end: 8,
            subtables: &subs,
        }],
    );

    let parsed = EmbeddedBitmaps::parse_color(&cblc, &cbdt).unwrap();
    let strike = parsed.strike(0).unwrap().unwrap();
    assert_eq!(strike.glyph(GlyphId(1)).unwrap().unwrap().data, &px1);
    assert_eq!(
        strike.glyph(GlyphId(5)),
        Err(FontError::InvalidTable(tags::CBDT))
    );

    let mut tables = core_tables(10, &[], false, None);
    tables.push((tags::CBLC, cblc));
    tables.push((tags::CBDT, cbdt));
    let bytes = build_sfnt(tables);
    let font = FontRef::from_data(&bytes).unwrap();

    for (gid, bx, by, adv) in [
        (1, -1.0, 3.0, 4.0),
        (2, 2.0, 5.0, 6.0),
        (3, 3.0, 7.0, 8.0),
        (4, 4.0, 9.0, 10.0),
    ] {
        let g = select_bitmap_glyph(&font, BitmapFormat::Cbdt, Some(32.0), GlyphId(gid)).unwrap();
        assert_eq!(g.placement_origin, BitmapOrigin::TopLeft);
        assert_eq!((g.bearing_x, g.bearing_y), (0.0, 0.0));
        assert_eq!(
            (g.inner_bearing_x, g.inner_bearing_y, g.advance),
            (bx, by, Some(adv))
        );
        assert_eq!(g.data, BitmapData::Bgra(&px1));
    }
    assert_eq!(
        select_bitmap_glyph(&font, BitmapFormat::Cbdt, Some(32.0), GlyphId(5)),
        None
    );
    for (gid, bx, by, adv) in [(6, 0.0, 2.0, 3.0), (7, 1.0, 4.0, 5.0), (8, 5.0, 6.0, 7.0)] {
        let g = select_bitmap_glyph(&font, BitmapFormat::Cbdt, Some(32.0), GlyphId(gid)).unwrap();
        assert_eq!(
            (g.inner_bearing_x, g.inner_bearing_y, g.advance),
            (bx, by, Some(adv))
        );
        assert_eq!(g.data, BitmapData::Png(&png));
    }
}

#[test]
fn ebdt_keyed_by_ppem_y_and_mask_depths() {
    let mut ebdt = Vec::new();
    pu16(&mut ebdt, 2);
    pu16(&mut ebdt, 0);
    // 2x2 1bpp byte-aligned (2 bytes), 2x2 2bpp packed (1 byte)
    let o_a = ebdt.len() as u32;
    push_small(&mut ebdt, 2, 2, 0, 2, 3);
    ebdt.extend_from_slice(&[0xC0, 0x80]);
    let e_a = ebdt.len() as u32;

    let o_b = ebdt.len() as u32;
    push_small(&mut ebdt, 2, 2, 1, 2, 4);
    ebdt.push(0xE4);
    let e_b = ebdt.len() as u32;

    let sub_a = [(1, 1, fmt1_sub(1, o_a, e_a))];
    let sub_b = [(1, 1, fmt1_sub(2, o_b, e_b))];
    // Non-square ppem: strike 0 has larger ppem_x (64) but smaller ppem_y (16); strike 1 has ppem_x=12, ppem_y=32.
    let eblc = build_loc(
        2,
        &[
            StrikeSpec {
                ppem_x: 64,
                ppem_y: 16,
                bit_depth: 1,
                start: 1,
                end: 1,
                subtables: &sub_a,
            },
            StrikeSpec {
                ppem_x: 12,
                ppem_y: 32,
                bit_depth: 2,
                start: 1,
                end: 1,
                subtables: &sub_b,
            },
        ],
    );
    let mut tables = core_tables(4, &[], false, None);
    tables.push((tags::EBLC, eblc));
    tables.push((tags::EBDT, ebdt));
    let bytes = build_sfnt(tables);
    let font = FontRef::from_data(&bytes).unwrap();

    // Target 20.0 chooses ppem_y=32 (smallest >= 20), ignoring ppem_x.
    let g = select_bitmap_glyph(&font, BitmapFormat::Ebdt, Some(20.0), GlyphId(1)).unwrap();
    assert_eq!((g.ppem_x, g.ppem_y), (12.0, 32.0));
    assert_eq!(
        g.data,
        BitmapData::Mask(MaskData {
            bpp: 2,
            is_packed: true,
            data: &[0xE4]
        })
    );

    let g_small = select_bitmap_glyph(&font, BitmapFormat::Ebdt, Some(16.0), GlyphId(1)).unwrap();
    assert_eq!((g_small.ppem_x, g_small.ppem_y), (64.0, 16.0));
    assert_eq!(
        g_small.data,
        BitmapData::Mask(MaskData {
            bpp: 1,
            is_packed: false,
            data: &[0xC0, 0x80]
        })
    );
    assert_eq!(
        select_bitmap_glyph(&font, BitmapFormat::Cbdt, Some(16.0), GlyphId(1)),
        None
    );

    // 4bpp byte-aligned, 8bpp packed, and unsupported 16bpp rejection.
    let mut eb2 = Vec::new();
    pu16(&mut eb2, 2);
    pu16(&mut eb2, 0);
    let o4 = eb2.len() as u32;
    push_small(&mut eb2, 1, 2, 0, 1, 2);
    eb2.push(0xF8);
    let e4 = eb2.len() as u32;
    let o8 = eb2.len() as u32;
    push_small(&mut eb2, 1, 2, 0, 1, 2);
    eb2.extend_from_slice(&[12, 34]);
    let e8 = eb2.len() as u32;
    let o16 = eb2.len() as u32;
    push_small(&mut eb2, 1, 2, 0, 1, 2);
    eb2.extend_from_slice(&[1, 2, 3, 4]);
    let e16 = eb2.len() as u32;
    let s4 = [(1, 1, fmt1_sub(1, o4, e4))];
    let s8 = [(1, 1, fmt1_sub(2, o8, e8))];
    let s16 = [(1, 1, fmt1_sub(1, o16, e16))];
    let loc2 = build_loc(
        2,
        &[
            StrikeSpec {
                ppem_x: 10,
                ppem_y: 10,
                bit_depth: 4,
                start: 1,
                end: 1,
                subtables: &s4,
            },
            StrikeSpec {
                ppem_x: 20,
                ppem_y: 20,
                bit_depth: 8,
                start: 1,
                end: 1,
                subtables: &s8,
            },
            StrikeSpec {
                ppem_x: 30,
                ppem_y: 30,
                bit_depth: 16,
                start: 1,
                end: 1,
                subtables: &s16,
            },
        ],
    );
    let mut t2 = core_tables(2, &[], false, None);
    t2.push((tags::EBLC, loc2));
    t2.push((tags::EBDT, eb2));
    let b2 = build_sfnt(t2);
    let f2 = FontRef::from_data(&b2).unwrap();
    assert_eq!(
        select_bitmap_glyph(&f2, BitmapFormat::Ebdt, Some(10.0), GlyphId(1))
            .unwrap()
            .data,
        BitmapData::Mask(MaskData {
            bpp: 4,
            is_packed: false,
            data: &[0xF8]
        })
    );
    assert_eq!(
        select_bitmap_glyph(&f2, BitmapFormat::Ebdt, Some(30.0), GlyphId(1))
            .unwrap()
            .data,
        BitmapData::Mask(MaskData {
            bpp: 8,
            is_packed: true,
            data: &[12, 34]
        })
    );
}
