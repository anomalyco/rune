//! Deterministic unit tests for per-character SVG `<text>` fallback and lazy fallback resolution.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::{FontSet, SharedFontBytes};
use crate::{SvgOptions, render_svg_rgba};

fn be16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn be32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn sfnt_checksum(data: &[u8]) -> u32 {
    let mut sum = 0u32;
    let mut chunks = data.chunks_exact(4);
    for chunk in &mut chunks {
        sum = sum.wrapping_add(u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
    }
    let rem = chunks.remainder();
    if !rem.is_empty() {
        let mut tail = [0u8; 4];
        tail[..rem.len()].copy_from_slice(rem);
        sum = sum.wrapping_add(u32::from_be_bytes(tail));
    }
    sum
}

/// Builds a minimal TrueType font with an empty `.notdef` (gid 0), empty space (gid 1), and a
/// solid rectangle glyph (gid 2) mapped to every character in `codepoints` via `cmap` format 12.
fn make_ttf_for_chars(family: &str, codepoints: &[char], rect: (i16, i16, i16, i16)) -> Vec<u8> {
    const UPEM: u16 = 1000;
    const ASCENT: i16 = 800;
    const DESCENT: i16 = -200;
    const NUM_GLYPHS: u16 = 3;
    let (x0, y0, x1, y1) = rect;

    let mut os2 = Vec::with_capacity(96);
    for v in [4u16, UPEM, 400, 5, 0, 650, 600, 0, 75, 650, 600, 0, 350, 50, 300, 0] {
        be16(&mut os2, v);
    }
    os2.extend_from_slice(&[0u8; 10]);
    for v in [1u32, 0, 0, 0] {
        be32(&mut os2, v);
    }
    os2.extend_from_slice(b"RUNE");
    for v in [0x0040u16, 0x0020, 0x007E, ASCENT as u16, DESCENT as u16, 0, ASCENT as u16, (-DESCENT) as u16] {
        be16(&mut os2, v);
    }
    be32(&mut os2, 1);
    be32(&mut os2, 0);
    for v in [500u16, 700, 0, 0x0020, 1] {
        be16(&mut os2, v);
    }

    let mut cps: Vec<(u32, u32)> = codepoints.iter().map(|&c| (c as u32, 2u32)).collect();
    cps.push((0x0020, 1));
    cps.sort_unstable_by_key(|&(cp, _)| cp);
    cps.dedup_by_key(|pair| pair.0);

    let sub_len = 16u32 + 12 * cps.len() as u32;
    let mut cmap = Vec::with_capacity(12 + sub_len as usize);
    be16(&mut cmap, 0);
    be16(&mut cmap, 1);
    be16(&mut cmap, 3); // Windows
    be16(&mut cmap, 10); // Unicode full repertoire
    be32(&mut cmap, 12);
    be16(&mut cmap, 12); // format 12
    be16(&mut cmap, 0);
    be32(&mut cmap, sub_len);
    be32(&mut cmap, 0);
    be32(&mut cmap, cps.len() as u32);
    for (cp, gid) in cps {
        be32(&mut cmap, cp);
        be32(&mut cmap, cp);
        be32(&mut cmap, gid);
    }

    let mut glyf = Vec::with_capacity(36);
    for v in [1u16, x0 as u16, y0 as u16, x1 as u16, y1 as u16, 3, 0] {
        be16(&mut glyf, v);
    }
    glyf.extend_from_slice(&[0x01, 0x01, 0x01, 0x01]);
    for dx in [x0, 0, x1 - x0, 0] {
        be16(&mut glyf, dx as u16);
    }
    for dy in [y0, y1 - y0, 0, y0 - y1] {
        be16(&mut glyf, dy as u16);
    }
    while glyf.len() % 4 != 0 {
        glyf.push(0);
    }

    let mut head = Vec::with_capacity(54);
    for v in [0x0001_0000u32, 0x0001_0000, 0, 0x5F0F_3CF5] {
        be32(&mut head, v);
    }
    be16(&mut head, 0x0003);
    be16(&mut head, UPEM);
    head.extend_from_slice(&[0u8; 16]);
    for v in [
        0i16.min(x0) as u16,
        DESCENT.min(y0) as u16,
        (UPEM as i16).max(x1) as u16,
        ASCENT.max(y1) as u16,
        0,
        8,
        2,
        1,
        0,
    ] {
        be16(&mut head, v);
    }

    let mut hhea = Vec::with_capacity(36);
    be32(&mut hhea, 0x0001_0000);
    for v in [ASCENT as u16, DESCENT as u16, 0, UPEM, 0, 0, x1 as u16, 1, 0, 0, 0, 0, 0, 0, 0, NUM_GLYPHS] {
        be16(&mut hhea, v);
    }

    let mut hmtx = Vec::with_capacity(12);
    for v in [500u16, 0, 500, 0, UPEM, x0 as u16] {
        be16(&mut hmtx, v);
    }

    let mut loca = Vec::with_capacity(16);
    for v in [0u32, 0, 0, glyf.len() as u32] {
        be32(&mut loca, v);
    }

    let mut maxp = Vec::with_capacity(32);
    be32(&mut maxp, 0x0001_0000);
    for v in [NUM_GLYPHS, 4, 1, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0] {
        be16(&mut maxp, v);
    }

    let full_name = format!("{family} Regular");
    let ps_name = format!("{}-Regular", family.replace(' ', ""));
    let entries: [(u16, &str); 4] = [(1, family), (2, "Regular"), (4, &full_name), (6, &ps_name)];
    let mut strings = Vec::new();
    let mut name = Vec::new();
    be16(&mut name, 0);
    be16(&mut name, entries.len() as u16);
    be16(&mut name, 6 + 12 * entries.len() as u16);
    for (nid, text) in entries {
        let start = strings.len() as u16;
        for unit in text.encode_utf16() {
            be16(&mut strings, unit);
        }
        let len = strings.len() as u16 - start;
        for v in [3u16, 1, 0x0409, nid, len, start] {
            be16(&mut name, v);
        }
    }
    name.extend_from_slice(&strings);

    let mut post = Vec::with_capacity(32);
    be32(&mut post, 0x0003_0000);
    be32(&mut post, 0);
    be16(&mut post, (-100i16) as u16);
    be16(&mut post, 50);
    for _ in 0..5 {
        be32(&mut post, 0);
    }

    let tables: [(&[u8; 4], Vec<u8>); 10] = [
        (b"OS/2", os2),
        (b"cmap", cmap),
        (b"glyf", glyf),
        (b"head", head),
        (b"hhea", hhea),
        (b"hmtx", hmtx),
        (b"loca", loca),
        (b"maxp", maxp),
        (b"name", name),
        (b"post", post),
    ];
    let num_tables = tables.len() as u16;
    let mut out = Vec::new();
    be32(&mut out, 0x0001_0000);
    be16(&mut out, num_tables);
    be16(&mut out, 128);
    be16(&mut out, 3);
    be16(&mut out, num_tables * 16 - 128);

    let mut offset = 12u32 + 16 * u32::from(num_tables);
    let mut head_offset = 0usize;
    for (tag, data) in &tables {
        if *tag == b"head" {
            head_offset = offset as usize;
        }
        out.extend_from_slice(*tag);
        be32(&mut out, sfnt_checksum(data));
        be32(&mut out, offset);
        be32(&mut out, data.len() as u32);
        offset += (data.len() as u32).div_ceil(4) * 4;
    }
    for (_, data) in &tables {
        out.extend_from_slice(data);
        while out.len() % 4 != 0 {
            out.push(0);
        }
    }
    let adj = 0xB1B0_AFBAu32.wrapping_sub(sfnt_checksum(&out));
    out[head_offset + 8..head_offset + 12].copy_from_slice(&adj.to_be_bytes());
    out
}

fn ink(rgba: &[u8]) -> usize {
    rgba.chunks_exact(4).filter(|px| px[3] > 0).count()
}

fn render_with(set: FontSet, svg: &str, px: u32) -> usize {
    let mut opts = SvgOptions::default();
    opts.fonts = Some(Arc::new(set));
    let (_, _, _, rgba) = render_svg_rgba(svg.as_bytes(), px, &opts).expect("render SVG");
    ink(&rgba)
}

#[test]
fn per_char_fallback_uses_other_faces_in_font_set_without_calling_resolver() {
    let latin = make_ttf_for_chars("LatinOnly", &['A', 'B'], (50, 0, 450, 700));
    let cjk = make_ttf_for_chars("CjkOnly", &['中', '文'], (50, 0, 900, 700));
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_cb = Arc::clone(&calls);

    let mut set = FontSet::new();
    set.add_font_bytes(latin).unwrap();
    set.add_font_bytes(cjk).unwrap();
    set.set_fallback_family("LatinOnly");
    set.set_fallback_resolver(Some(Arc::new(move |_, _| {
        calls_cb.fetch_add(1, Ordering::Relaxed);
        Vec::new()
    })));

    let cjk_only_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="120" height="48" viewBox="0 0 120 48">
        <text x="4" y="36" font-family="sans-serif" font-size="32" fill="#ff0000">中文</text>
    </svg>"##;
    let mixed_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="160" height="48" viewBox="0 0 160 48">
        <text x="4" y="36" font-family="LatinOnly, CjkOnly, sans-serif" font-size="32" fill="#ff0000">A中B</text>
    </svg>"##;
    let latin_only_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="160" height="48" viewBox="0 0 160 48">
        <text x="4" y="36" font-family="LatinOnly" font-size="32" fill="#ff0000">AB</text>
    </svg>"##;

    let cjk_ink = render_with(set.clone(), cjk_only_svg, 120);
    let latin_ink = render_with(set.clone(), latin_only_svg, 160);
    let mixed_ink = render_with(set, mixed_svg, 160);

    assert!(cjk_ink > 0, "CJK glyphs must fall back to CjkOnly face");
    assert!(
        mixed_ink > latin_ink,
        "mixed run ({mixed_ink}) must draw CJK ink in addition to Latin ({latin_ink})"
    );
    assert_eq!(calls.load(Ordering::Relaxed), 0, "resolver must not run when FontSet covers chars");
}

#[test]
fn lazy_resolver_skips_covered_text_and_caches_within_one_compile() {
    let latin = make_ttf_for_chars("LatinOnly", &['A', 'B'], (50, 0, 450, 700));
    let cjk: SharedFontBytes =
        Arc::new(make_ttf_for_chars("CjkFallback", &['中', '文'], (50, 0, 900, 700)));
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_cb = Arc::clone(&calls);
    let cjk_cb = Arc::clone(&cjk);

    let mut set = FontSet::new();
    set.add_font_bytes(latin).unwrap();
    set.set_fallback_family("LatinOnly");
    set.set_fallback_resolver(Some(Arc::new(move |_, _| {
        calls_cb.fetch_add(1, Ordering::Relaxed);
        vec![
            Arc::new(Vec::<u8>::new()),
            Arc::new(b"not-a-font".to_vec()),
            Arc::clone(&cjk_cb),
        ]
    })));

    // No text and fully covered ASCII text must never invoke the resolver.
    let rect_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64"><rect width="32" height="32" fill="#f00"/></svg>"##;
    let ascii_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64"><text x="4" y="40" font-size="32" fill="#f00">AB</text></svg>"##;
    assert!(render_with(set.clone(), rect_svg, 64) > 0);
    assert!(render_with(set.clone(), ascii_svg, 64) > 0);
    assert_eq!(calls.load(Ordering::Relaxed), 0);

    // Multiple <text> elements sharing the same missing CJK script query the resolver once.
    let multi_cjk = r##"<svg xmlns="http://www.w3.org/2000/svg" width="128" height="96" viewBox="0 0 128 96">
        <text x="4" y="36" font-size="32" fill="#f00">A中</text>
        <text x="4" y="80" font-size="32" fill="#f00">文B</text>
    </svg>"##;
    assert!(render_with(set.clone(), multi_cjk, 128) > 0);
    assert_eq!(calls.load(Ordering::Relaxed), 1);

    // <foreignObject> plain-text fallback also uses the resolver.
    let fo_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="96" height="64" viewBox="0 0 96 64">
        <foreignObject x="4" y="4" width="88" height="56" font-size="32" fill="#f00">中</foreignObject>
    </svg>"##;
    assert!(render_with(set, fo_svg, 96) > 0);
    assert_eq!(calls.load(Ordering::Relaxed), 2);
}

#[test]
fn fallback_prefers_named_css_family_and_bounds_unmapped_queries() {
    let latin = make_ttf_for_chars("LatinOnly", &['A'], (50, 0, 200, 700));
    let narrow_cjk: SharedFontBytes =
        Arc::new(make_ttf_for_chars("NarrowCjk", &['中'], (50, 0, 200, 700)));
    let wide_cjk: SharedFontBytes =
        Arc::new(make_ttf_for_chars("WideCjk", &['中'], (50, 0, 900, 700)));

    let mut set = FontSet::new();
    set.add_font_bytes(latin.clone()).unwrap();
    set.set_fallback_family("LatinOnly");
    set.set_fallback_resolver(Some(Arc::new(move |_, _| {
        vec![Arc::clone(&narrow_cjk), Arc::clone(&wide_cjk)]
    })));

    let narrow_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64"><text x="4" y="48" font-family="'NarrowCjk', sans-serif" font-size="40" fill="#f00">中</text></svg>"##;
    let wide_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64"><text x="4" y="48" font-family="'WideCjk', sans-serif" font-size="40" fill="#f00">中</text></svg>"##;
    let narrow_ink = render_with(set.clone(), narrow_svg, 64);
    let wide_ink = render_with(set, wide_svg, 64);
    assert!(wide_ink > narrow_ink * 2, "expected WideCjk ({wide_ink}) > 2 * NarrowCjk ({narrow_ink})");

    // Repeated unmapped characters are negatively cached so the resolver is called once.
    let miss_calls = Arc::new(AtomicUsize::new(0));
    let miss_cb = Arc::clone(&miss_calls);
    let mut miss_set = FontSet::new();
    miss_set.add_font_bytes(latin).unwrap();
    miss_set.set_fallback_resolver(Some(Arc::new(move |_, _| {
        miss_cb.fetch_add(1, Ordering::Relaxed);
        Vec::new()
    })));
    let miss_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64">
        <text x="4" y="20" font-size="16" fill="#f00">中中</text>
        <text x="4" y="40" font-size="16" fill="#f00">中</text>
    </svg>"##;
    assert_eq!(render_with(miss_set, miss_svg, 64), 0);
    assert_eq!(miss_calls.load(Ordering::Relaxed), 1);
}
