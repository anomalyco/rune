#![cfg(all(
    feature = "svg-text",
    not(all(target_arch = "wasm32", target_os = "unknown"))
))]

//! Verifies `ImageCache::set_seeded_svg_font_fallback_if_unset` attaches lazily to seeded default
//! SVG font sets (both already-materialized and pending) while keeping explicit
//! `ImageCache::set_default_svg_fonts` and `svg_rgba_with_options` strictly isolated.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use rune_image::{Image, ImageCache, SvgRasterOptions, SvgSharedFontBytes, svg_rgba_with_options};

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

fn make_ttf_for_chars(family: &str, codepoints: &[char]) -> Vec<u8> {
    const UPEM: u16 = 1000;
    const ASCENT: i16 = 800;
    const DESCENT: i16 = -200;
    const NUM_GLYPHS: u16 = 3;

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
    for v in [0u16, 1, 3, 10] {
        be16(&mut cmap, v);
    }
    be32(&mut cmap, 12);
    be16(&mut cmap, 12);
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
    for v in [1u16, 50, 0, 900, 700, 3, 0] {
        be16(&mut glyf, v);
    }
    glyf.extend_from_slice(&[0x01, 0x01, 0x01, 0x01]);
    for dx in [50i16, 0, 850, 0] {
        be16(&mut glyf, dx as u16);
    }
    for dy in [0i16, 700, 0, -700] {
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
    for v in [0u16, DESCENT as u16, UPEM, ASCENT as u16, 0, 8, 2, 1, 0] {
        be16(&mut head, v);
    }

    let mut hhea = Vec::with_capacity(36);
    be32(&mut hhea, 0x0001_0000);
    for v in [ASCENT as u16, DESCENT as u16, 0, UPEM, 0, 0, 900, 1, 0, 0, 0, 0, 0, 0, 0, NUM_GLYPHS] {
        be16(&mut hhea, v);
    }

    let mut hmtx = Vec::with_capacity(12);
    for v in [500u16, 0, 500, 0, UPEM, 50] {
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
    let ps_name = format!("{family}-Regular");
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

fn wait_ink(img: &Image) -> usize {
    img.wait().expect("decode SVG");
    let (_, _, rgba) = img.pixels().to_rgba().expect("decoded RGBA");
    rgba.chunks_exact(4).filter(|px| px[3] > 0).count()
}

#[test]
fn seeded_fallback_upgrades_seeded_sets_and_keeps_explicit_sets_isolated() {
    let latin: &'static [u8] =
        Box::leak(make_ttf_for_chars("LatinOnly", &['A', 'B']).into_boxed_slice());
    let cjk: SvgSharedFontBytes = Arc::new(make_ttf_for_chars("CjkOnly", &['中', '文']));
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_cb = Arc::clone(&calls);

    let cjk_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64"><text x="4" y="48" font-size="40" fill="#f00">中</text></svg>"##.as_bytes();
    let cjk_svg_2 = r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64"><text x="4" y="48" font-size="40" fill="#f00">文</text></svg>"##.as_bytes();
    let latin_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64"><text x="4" y="48" font-size="40" fill="#f00">A</text></svg>"##.as_bytes();

    let cache = ImageCache::new(Arc::new(|| {}));
    assert!(ImageCache::seed_default_svg_fonts_if_unset(&[latin], "LatinOnly"));

    // Materialize the seeded set before the fallback resolver is installed.
    let before = cache.load(cjk_svg);
    assert_eq!(wait_ink(&before), 0);

    assert!(ImageCache::set_seeded_svg_font_fallback_if_unset(Arc::new(move |_, _| {
        calls_cb.fetch_add(1, Ordering::Relaxed);
        vec![Arc::clone(&cjk)]
    })));
    assert!(!ImageCache::set_seeded_svg_font_fallback_if_unset(Arc::new(|_, _| Vec::new())));

    // Already-materialized seeded set is upgraded with a distinct cache key.
    let after = cache.load(cjk_svg);
    assert_ne!(after.id(), before.id());
    assert!(wait_ink(&after) > 0);
    let calls_after_cjk = calls.load(Ordering::Relaxed);
    assert!(calls_after_cjk >= 1);

    // Covered ASCII text does not invoke the fallback resolver.
    let ascii = cache.load(latin_svg);
    assert!(wait_ink(&ascii) > 0);
    assert_eq!(calls.load(Ordering::Relaxed), calls_after_cjk);

    // Explicit set_default_svg_fonts and svg_rgba_with_options stay strictly isolated.
    let explicit_opts = SvgRasterOptions::new(64).font_bytes(latin).fallback_family("LatinOnly");
    ImageCache::set_default_svg_fonts(&explicit_opts).expect("set explicit");
    let explicit = cache.load(cjk_svg_2);
    assert_eq!(wait_ink(&explicit), 0);
    assert_eq!(cache.load(cjk_svg).id(), before.id());
    let (_, _, direct_rgba) = svg_rgba_with_options(cjk_svg_2, &explicit_opts).expect("direct");
    assert_eq!(direct_rgba.chunks_exact(4).filter(|px| px[3] > 0).count(), 0);
    assert_eq!(calls.load(Ordering::Relaxed), calls_after_cjk);

    // Clearing and re-seeding attaches the already-installed resolver to the pending seed.
    ImageCache::set_default_svg_fonts(&SvgRasterOptions::new(0)).expect("clear");
    assert!(ImageCache::seed_default_svg_fonts_if_unset(&[latin], "LatinOnly"));
    let reseeded = cache.load(cjk_svg_2);
    assert!(wait_ink(&reseeded) > 0);
    assert_eq!(cache.load(cjk_svg).id(), after.id());
}
