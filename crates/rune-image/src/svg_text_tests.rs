//! Deterministic unit tests for opt-in `svg-text` rasterization using programmatic TrueType
//! fixtures with zero external font files or host OS font dependencies.

use std::sync::Arc;

use super::options::{MAX_SVG_FONT_BLOBS, MAX_SVG_FONT_BYTES};
use super::{SvgRasterOptions, svg_rgba_with_options};
use crate::ImageLimits;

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

/// Builds a self-contained, spec-valid TrueType outline font (`.ttf`) in memory.
///
/// - Glyph 0: empty `.notdef`
/// - Glyph 1: empty space (`U+0020`)
/// - Glyph 2: solid rectangle `(x0, y0) -> (x1, y1)` mapped to all printable ASCII `0x21..=0x7E`
///
/// Uses `unitsPerEm = 1000`, `OS/2.usWeightClass = weight`, and Windows Unicode BMP `name` +
/// `cmap` format 4 tables so `fontdb`, `harfrust`, and `skrifa` resolve family, weight, shaping,
/// and glyph outlines deterministically without touching host system fonts.
fn make_synthetic_ttf(family: &str, weight: u16, rect: (i16, i16, i16, i16)) -> Vec<u8> {
    const UPEM: u16 = 1000;
    const ASCENT: i16 = 800;
    const DESCENT: i16 = -200;
    const NUM_GLYPHS: u16 = 3;

    let (x0, y0, x1, y1) = rect;
    assert!(x1 > x0 && y1 > y0, "synthetic glyph rect must be non-empty");

    // 1. OS/2 (version 4, 96 bytes)
    let mut os2 = Vec::with_capacity(96);
    for v in [4u16, UPEM, weight, 5, 0] {
        be16(&mut os2, v);
    }
    for v in [650u16, 600, 0, 75, 650, 600, 0, 350, 50, 300] {
        be16(&mut os2, v);
    }
    be16(&mut os2, 0); // sFamilyClass
    os2.extend_from_slice(&[0u8; 10]); // panose
    be32(&mut os2, 1); // ulUnicodeRange1 (Basic Latin)
    be32(&mut os2, 0);
    be32(&mut os2, 0);
    be32(&mut os2, 0);
    os2.extend_from_slice(b"RUNE"); // achVendID
    let fs_selection: u16 = if weight >= 700 { 0x0020 } else { 0x0040 };
    for v in [
        fs_selection,
        0x0020,
        0x007E,
        ASCENT as u16,
        DESCENT as u16,
        0,
        ASCENT as u16,
        (-DESCENT) as u16,
    ] {
        be16(&mut os2, v);
    }
    be32(&mut os2, 1); // ulCodePageRange1
    be32(&mut os2, 0); // ulCodePageRange2
    for v in [500u16, 700, 0, 0x0020, 1] {
        be16(&mut os2, v);
    }
    assert_eq!(os2.len(), 96);

    // 2. cmap (format 4 BMP subtable mapping U+0020 -> gid 1 and U+0021..=U+007E -> gid 2)
    let glyph_count = (0x007Eu16 - 0x0020u16) + 1; // 95 codepoints
    let subtable_len = 14u16 + 4 + 2 + 4 + 4 + 4 + glyph_count * 2;
    let mut cmap = Vec::with_capacity(20 + usize::from(subtable_len));
    be16(&mut cmap, 0); // version
    be16(&mut cmap, 2); // numTables
    // Encoding record 0: Unicode BMP (platform 0, encoding 3)
    be16(&mut cmap, 0);
    be16(&mut cmap, 3);
    be32(&mut cmap, 20);
    // Encoding record 1: Windows Unicode BMP (platform 3, encoding 1)
    be16(&mut cmap, 3);
    be16(&mut cmap, 1);
    be32(&mut cmap, 20);
    // Format 4 subtable (2 segments: 0x0020..=0x007E and 0xFFFF..=0xFFFF)
    be16(&mut cmap, 4); // format
    be16(&mut cmap, subtable_len); // length
    be16(&mut cmap, 0); // language
    be16(&mut cmap, 4); // segCountX2 (2 * 2)
    be16(&mut cmap, 4); // searchRange
    be16(&mut cmap, 1); // entrySelector
    be16(&mut cmap, 0); // rangeShift
    be16(&mut cmap, 0x007E); // endCode[0]
    be16(&mut cmap, 0xFFFF); // endCode[1]
    be16(&mut cmap, 0); // reservedPad
    be16(&mut cmap, 0x0020); // startCode[0]
    be16(&mut cmap, 0xFFFF); // startCode[1]
    be16(&mut cmap, 0); // idDelta[0]
    be16(&mut cmap, 1); // idDelta[1]
    be16(&mut cmap, 4); // idRangeOffset[0] -> points directly to glyphIdArray[0]
    be16(&mut cmap, 0); // idRangeOffset[1]
    be16(&mut cmap, 1); // U+0020 (' ') -> glyph 1 (space)
    for _ in 0x0021u16..=0x007E {
        be16(&mut cmap, 2); // printable ASCII -> glyph 2 (solid rectangle)
    }

    // 3. glyf (glyph 0 empty, glyph 1 empty, glyph 2 simple 4-point clockwise rectangle)
    let mut glyf = Vec::with_capacity(36);
    be16(&mut glyf, 1u16); // numberOfContours = 1
    be16(&mut glyf, x0 as u16); // xMin
    be16(&mut glyf, y0 as u16); // yMin
    be16(&mut glyf, x1 as u16); // xMax
    be16(&mut glyf, y1 as u16); // yMax
    be16(&mut glyf, 3u16); // endPtsOfContours[0] = 3
    be16(&mut glyf, 0u16); // instructionLength = 0
    glyf.extend_from_slice(&[0x01, 0x01, 0x01, 0x01]); // 4 on-curve points, 16-bit signed deltas
    // x deltas: (x0, y0) -> (x0, y1) -> (x1, y1) -> (x1, y0)
    for dx in [x0, 0, x1 - x0, 0] {
        be16(&mut glyf, dx as u16);
    }
    // y deltas: (x0, y0) -> (x0, y1) -> (x1, y1) -> (x1, y0)
    for dy in [y0, y1 - y0, 0, y0 - y1] {
        be16(&mut glyf, dy as u16);
    }
    while glyf.len() % 4 != 0 {
        glyf.push(0);
    }
    assert_eq!(glyf.len(), 36);

    // 4. head (54 bytes; checksumAdjustment patched after assembly)
    let mut head = Vec::with_capacity(54);
    be32(&mut head, 0x0001_0000); // major/minor version
    be32(&mut head, 0x0001_0000); // fontRevision
    be32(&mut head, 0); // checksumAdjustment placeholder
    be32(&mut head, 0x5F0F_3CF5); // magicNumber
    be16(&mut head, 0x0003); // flags
    be16(&mut head, UPEM); // unitsPerEm
    head.extend_from_slice(&[0u8; 16]); // created & modified
    be16(&mut head, 0i16.min(x0) as u16); // xMin
    be16(&mut head, DESCENT.min(y0) as u16); // yMin
    be16(&mut head, (UPEM as i16).max(x1) as u16); // xMax
    be16(&mut head, ASCENT.max(y1) as u16); // yMax
    be16(&mut head, if weight >= 700 { 1 } else { 0 }); // macStyle
    be16(&mut head, 8); // lowestRecPPEM
    be16(&mut head, 2); // fontDirectionHint
    be16(&mut head, 1); // indexToLocFormat = 1 (32-bit long loca)
    be16(&mut head, 0); // glyphDataFormat
    assert_eq!(head.len(), 54);

    // 5. hhea (36 bytes)
    let mut hhea = Vec::with_capacity(36);
    be32(&mut hhea, 0x0001_0000); // version
    be16(&mut hhea, ASCENT as u16);
    be16(&mut hhea, DESCENT as u16);
    be16(&mut hhea, 0); // lineGap
    be16(&mut hhea, UPEM); // advanceWidthMax
    be16(&mut hhea, 0); // minLeftSideBearing
    be16(&mut hhea, 0); // minRightSideBearing
    be16(&mut hhea, x1 as u16); // xMaxExtent
    be16(&mut hhea, 1); // caretSlopeRise
    for _ in 0..6 {
        be16(&mut hhea, 0); // caretSlopeRun, caretOffset, reserved[4]
    }
    be16(&mut hhea, 0); // metricDataFormat
    be16(&mut hhea, NUM_GLYPHS); // numberOfHMetrics
    assert_eq!(hhea.len(), 36);

    // 6. hmtx (3 longHorMetric entries = 12 bytes)
    let mut hmtx = Vec::with_capacity(12);
    be16(&mut hmtx, 500);
    be16(&mut hmtx, 0); // glyph 0 (.notdef)
    be16(&mut hmtx, 500);
    be16(&mut hmtx, 0); // glyph 1 (space)
    be16(&mut hmtx, UPEM);
    be16(&mut hmtx, x0 as u16); // glyph 2 (solid rectangle)
    assert_eq!(hmtx.len(), 12);

    // 7. loca (long 32-bit offsets: numGlyphs + 1 = 4 entries)
    let mut loca = Vec::with_capacity(16);
    be32(&mut loca, 0); // glyph 0 start
    be32(&mut loca, 0); // glyph 1 start (glyph 0 empty)
    be32(&mut loca, 0); // glyph 2 start (glyph 1 empty)
    be32(&mut loca, glyf.len() as u32); // glyph 2 end
    assert_eq!(loca.len(), 16);

    // 8. maxp (version 1.0 = 32 bytes for TrueType outlines)
    let mut maxp = Vec::with_capacity(32);
    be32(&mut maxp, 0x0001_0000); // version 1.0
    be16(&mut maxp, NUM_GLYPHS); // numGlyphs
    be16(&mut maxp, 4); // maxPoints
    be16(&mut maxp, 1); // maxContours
    be16(&mut maxp, 0); // maxCompositePoints
    be16(&mut maxp, 0); // maxCompositeContours
    be16(&mut maxp, 2); // maxZones
    for _ in 0..8 {
        be16(&mut maxp, 0);
    }
    assert_eq!(maxp.len(), 32);

    // 9. name (Windows Unicode BMP: family, subfamily, full name, PostScript name)
    let subfamily = if weight >= 700 { "Bold" } else { "Regular" };
    let full_name = format!("{family} {subfamily}");
    let ps_name = format!("{}-{subfamily}", family.replace(' ', ""));
    let entries: [(u16, &str); 4] = [
        (1, family),
        (2, subfamily),
        (4, full_name.as_str()),
        (6, ps_name.as_str()),
    ];
    let mut strings = Vec::new();
    let header_len = 6u16 + 12 * entries.len() as u16;
    let mut name = Vec::new();
    be16(&mut name, 0); // format
    be16(&mut name, entries.len() as u16); // count
    be16(&mut name, header_len); // stringOffset
    for (name_id, text) in entries {
        let start = strings.len() as u16;
        for unit in text.encode_utf16() {
            be16(&mut strings, unit);
        }
        let len = strings.len() as u16 - start;
        be16(&mut name, 3); // platformID = Windows
        be16(&mut name, 1); // encodingID = Unicode BMP
        be16(&mut name, 0x0409); // languageID = en-US
        be16(&mut name, name_id);
        be16(&mut name, len);
        be16(&mut name, start);
    }
    name.extend_from_slice(&strings);

    // 10. post (version 3.0 = 32 bytes)
    let mut post = Vec::with_capacity(32);
    be32(&mut post, 0x0003_0000); // version 3.0
    be32(&mut post, 0); // italicAngle = 0.0
    be16(&mut post, (-100i16) as u16); // underlinePosition
    be16(&mut post, 50); // underlineThickness
    for _ in 0..5 {
        be32(&mut post, 0); // isFixedPitch + memory hints
    }
    assert_eq!(post.len(), 32);

    // Assemble SFNT tables in strict ASCII tag order.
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
    let entry_selector = 3u16; // floor(log2(10))
    let search_range = (1u16 << entry_selector) * 16;
    let range_shift = num_tables * 16 - search_range;

    let mut out = Vec::new();
    be32(&mut out, 0x0001_0000); // sfntVersion (TrueType)
    be16(&mut out, num_tables);
    be16(&mut out, search_range);
    be16(&mut out, entry_selector);
    be16(&mut out, range_shift);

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

    let check_adj = 0xB1B0_AFBAu32.wrapping_sub(sfnt_checksum(&out));
    out[head_offset + 8..head_offset + 12].copy_from_slice(&check_adj.to_be_bytes());
    out
}

/// Builds a minimal SFNT blob containing ONLY a valid `name` table (enough for `fontdb`'s
/// metadata parser, but missing `head`/`maxp`/`hhea`/`hmtx`/`cmap`/`glyf`/`loca`).
fn make_name_only_sfnt(family: &str) -> Vec<u8> {
    let entries: [(u16, &str); 2] = [(1, family), (6, family)];
    let mut strings = Vec::new();
    let header_len = 6u16 + 12 * entries.len() as u16;
    let mut name = Vec::new();
    be16(&mut name, 0);
    be16(&mut name, entries.len() as u16);
    be16(&mut name, header_len);
    for (name_id, text) in entries {
        let start = strings.len() as u16;
        for unit in text.encode_utf16() {
            be16(&mut strings, unit);
        }
        let len = strings.len() as u16 - start;
        be16(&mut name, 3);
        be16(&mut name, 1);
        be16(&mut name, 0x0409);
        be16(&mut name, name_id);
        be16(&mut name, len);
        be16(&mut name, start);
    }
    name.extend_from_slice(&strings);

    let mut out = Vec::new();
    be32(&mut out, 0x0001_0000);
    be16(&mut out, 1); // numTables
    be16(&mut out, 16); // searchRange
    be16(&mut out, 0); // entrySelector
    be16(&mut out, 0); // rangeShift
    out.extend_from_slice(b"name");
    be32(&mut out, sfnt_checksum(&name));
    be32(&mut out, 28); // offset = 12 + 16
    be32(&mut out, name.len() as u32);
    out.extend_from_slice(&name);
    while out.len() % 4 != 0 {
        out.push(0);
    }
    out
}

/// Patches the `length` field of a named table record in a single-face SFNT binary.
fn patch_sfnt_table_length(font: &[u8], target_tag: &[u8; 4], new_length: u32) -> Vec<u8> {
    let mut out = font.to_vec();
    let num_tables = u16::from_be_bytes([out[4], out[5]]) as usize;
    let mut patched = false;
    for i in 0..num_tables {
        let rec = 12 + i * 16;
        if &out[rec..rec + 4] == target_tag {
            out[rec + 12..rec + 16].copy_from_slice(&new_length.to_be_bytes());
            patched = true;
            break;
        }
    }
    assert!(patched, "table {:?} not found in synthetic SFNT", target_tag);
    out
}

/// Returns the byte offset of a named table inside a single-face SFNT binary.
fn find_sfnt_table_offset(font: &[u8], target_tag: &[u8; 4]) -> usize {
    let num_tables = u16::from_be_bytes([font[4], font[5]]) as usize;
    for i in 0..num_tables {
        let rec = 12 + i * 16;
        if &font[rec..rec + 4] == target_tag {
            return u32::from_be_bytes([font[rec + 8], font[rec + 9], font[rec + 10], font[rec + 11]])
                as usize;
        }
    }
    panic!("table {:?} not found in synthetic SFNT", target_tag);
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 { u32::from(chunk[1]) } else { 0 };
        let b2 = if chunk.len() > 2 { u32::from(chunk[2]) } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        out.push(if chunk.len() > 1 { TABLE[((n >> 6) & 0x3F) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[(n & 0x3F) as usize] as char } else { '=' });
    }
    out
}

fn count_opaque_red_pixels(rgba: &[u8]) -> usize {
    rgba.chunks_exact(4)
        .filter(|px| px[0] >= 240 && px[1] <= 15 && px[2] <= 15 && px[3] == 255)
        .count()
}

fn count_non_transparent_pixels(rgba: &[u8]) -> usize {
    rgba.chunks_exact(4).filter(|px| px[3] > 0).count()
}

#[test]
fn host_fonts_are_isolated_when_no_font_bytes_are_supplied() {
    for family in ["Arial", "Times New Roman", "sans-serif"] {
        let svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64" viewBox="0 0 64 64">
                <text x="8" y="48" font-family="{family}" font-size="40" fill="#ff0000">A</text>
            </svg>"##
        );
        let (w, h, rgba) = svg_rgba_with_options(svg.as_bytes(), &SvgRasterOptions::new(64))
            .expect("isolated SVG rasterization without font bytes must succeed");
        assert_eq!((w, h), (64, 64));
        assert_eq!(
            count_non_transparent_pixels(&rgba),
            0,
            "host font `{family}` must never leak into isolated SVG rasterization"
        );
    }
}

#[test]
fn custom_family_renders_opaque_red_glyph_ink() {
    let regular = make_synthetic_ttf("RuneSyntheticSlideFont", 400, (100, 0, 350, 700));
    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64" viewBox="0 0 64 64">
        <text x="8" y="48" font-family="RuneSyntheticSlideFont" font-size="40" fill="#ff0000">A</text>
    </svg>"##;

    let opts = SvgRasterOptions::new(64).font_bytes(regular);
    let (w, h, rgba) = svg_rgba_with_options(svg, &opts)
        .expect("custom synthetic family must rasterize");
    assert_eq!((w, h), (64, 64));
    assert!(
        count_opaque_red_pixels(&rgba) > 50,
        "expected opaque red glyph pixels from RuneSyntheticSlideFont"
    );
}

#[test]
fn repeatable_font_bytes_selects_regular_vs_bold_weight_outlines() {
    let regular = make_synthetic_ttf("RuneSyntheticSlideFont", 400, (100, 0, 260, 700));
    let bold = make_synthetic_ttf("RuneSyntheticSlideFont", 700, (50, 0, 900, 750));
    let opts = SvgRasterOptions::new(64)
        .font_bytes(regular)
        .font_bytes(bold);

    let svg_regular = br##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64" viewBox="0 0 64 64">
        <text x="8" y="48" font-family="RuneSyntheticSlideFont" font-weight="400" font-size="40" fill="#ff0000">A</text>
    </svg>"##;
    let svg_bold = br##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64" viewBox="0 0 64 64">
        <text x="8" y="48" font-family="RuneSyntheticSlideFont" font-weight="700" font-size="40" fill="#ff0000">A</text>
    </svg>"##;

    let (_, _, rgba_regular) = svg_rgba_with_options(svg_regular, &opts)
        .expect("regular weight must rasterize");
    let (_, _, rgba_bold) = svg_rgba_with_options(svg_bold, &opts)
        .expect("bold weight must rasterize");

    let regular_ink = count_opaque_red_pixels(&rgba_regular);
    let bold_ink = count_opaque_red_pixels(&rgba_bold);
    assert!(regular_ink > 20, "regular weight must render visible ink");
    assert!(
        bold_ink > regular_ink * 2,
        "bold weight outline ({bold_ink} px) must be distinctly larger than regular ({regular_ink} px)"
    );
    assert_ne!(rgba_regular, rgba_bold);
}

#[test]
fn fallback_family_covers_unknown_generic_omitted_and_nested_sub_svg() {
    let narrow_primary = make_synthetic_ttf("RunePrimarySlideFont", 400, (100, 0, 240, 400));
    let wide_fallback = make_synthetic_ttf("RuneFallbackSlideFont", 400, (50, 0, 900, 750));

    let opts = SvgRasterOptions::new(64)
        .font_bytes(narrow_primary.clone())
        .font_bytes(wide_fallback.clone())
        .fallback_family("  RuneFallbackSlideFont  ");

    let primary_svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64" viewBox="0 0 64 64">
        <text x="8" y="48" font-family="RunePrimarySlideFont" font-size="40" fill="#ff0000">A</text>
    </svg>"##;
    let explicit_fallback_svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64" viewBox="0 0 64 64">
        <text x="8" y="48" font-family="RuneFallbackSlideFont" font-size="40" fill="#ff0000">A</text>
    </svg>"##;
    let unknown_svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64" viewBox="0 0 64 64">
        <text x="8" y="48" font-family="TotallyMissingSlideFont" font-size="40" fill="#ff0000">A</text>
    </svg>"##;
    let generic_svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64" viewBox="0 0 64 64">
        <text x="8" y="48" font-family="sans-serif" font-size="40" fill="#ff0000">A</text>
    </svg>"##;
    let omitted_svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64" viewBox="0 0 64 64">
        <text x="8" y="48" font-size="40" fill="#ff0000">A</text>
    </svg>"##;

    let (_, _, rgba_primary) = svg_rgba_with_options(primary_svg, &opts).unwrap();
    let (_, _, rgba_expected) = svg_rgba_with_options(explicit_fallback_svg, &opts).unwrap();
    let (_, _, rgba_unknown) = svg_rgba_with_options(unknown_svg, &opts).unwrap();
    let (_, _, rgba_generic) = svg_rgba_with_options(generic_svg, &opts).unwrap();
    let (_, _, rgba_omitted) = svg_rgba_with_options(omitted_svg, &opts).unwrap();

    let primary_ink = count_opaque_red_pixels(&rgba_primary);
    let fallback_ink = count_opaque_red_pixels(&rgba_expected);
    assert!(primary_ink > 10, "primary font must render ink");
    assert!(
        fallback_ink > primary_ink * 2,
        "fallback font ({fallback_ink} px) must be distinct from primary ({primary_ink} px)"
    );
    assert_eq!(rgba_unknown, rgba_expected, "unknown family must use fallback_family");
    assert_eq!(rgba_generic, rgba_expected, "generic sans-serif must use fallback_family");
    assert_eq!(rgba_omitted, rgba_expected, "omitted font-family must use fallback_family");

    // Nested `data:image/svg+xml` `<image>` sub-SVGs inherit the same isolated fontdb & fallback.
    let nested_svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64" viewBox="0 0 64 64">
            <image width="64" height="64" href="data:image/svg+xml;base64,{}"/>
        </svg>"##,
        base64_encode(unknown_svg)
    );
    let (_, _, rgba_nested) = svg_rgba_with_options(nested_svg.as_bytes(), &opts)
        .expect("nested data:image/svg+xml sub-SVG must inherit supplied fonts and fallback");
    assert_eq!(
        rgba_nested, rgba_expected,
        "nested sub-SVG text must match the fallback font rendering"
    );

    // Whitespace-only fallback_family is ignored, falling back to the first loaded face.
    let default_fallback_opts = SvgRasterOptions::new(64)
        .font_bytes(narrow_primary)
        .font_bytes(wide_fallback)
        .fallback_family("   \t ");
    let (_, _, rgba_first_face) = svg_rgba_with_options(omitted_svg, &default_fallback_opts)
        .expect("whitespace-only fallback_family should use first loaded face");
    assert_eq!(
        rgba_first_face, rgba_primary,
        "whitespace-only fallback_family must be ignored in favour of the first loaded face"
    );
}

#[test]
fn rejects_empty_invalid_over_budget_fonts_and_respects_image_limits() {
    let regular: Arc<[u8]> =
        make_synthetic_ttf("RuneSyntheticSlideFont", 400, (100, 0, 350, 700)).into();
    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64" viewBox="0 0 64 64">
        <text x="8" y="48" font-family="RuneSyntheticSlideFont" font-size="40" fill="#ff0000">A</text>
    </svg>"##;

    // Empty font blob is rejected.
    let empty_err = svg_rgba_with_options(svg, &SvgRasterOptions::new(64).font_bytes(Vec::new()))
        .expect_err("empty font blob must be rejected");
    assert!(
        empty_err.0.contains("empty"),
        "expected empty-font error, got: {empty_err}"
    );

    // Invalid font bytes are rejected before `fontdb` loads them.
    let invalid_err = svg_rgba_with_options(
        svg,
        &SvgRasterOptions::new(64).font_bytes(&b"not a valid sfnt font"[..]),
    )
    .expect_err("invalid font bytes must be rejected");
    assert!(
        invalid_err.0.contains("incomplete or malformed"),
        "expected invalid-font error, got: {invalid_err}"
    );

    // Forged TTC header with huge `numFonts` (`u32::MAX`) is rejected before `fontdb` allocates.
    let mut forged_ttc = Vec::with_capacity(16);
    forged_ttc.extend_from_slice(b"ttcf");
    be32(&mut forged_ttc, 0x0001_0000);
    be32(&mut forged_ttc, u32::MAX);
    be32(&mut forged_ttc, 16);
    let ttc_err = svg_rgba_with_options(svg, &SvgRasterOptions::new(64).font_bytes(forged_ttc))
        .expect_err("forged huge-numFonts TTC header must be rejected before fontdb");
    assert!(
        ttc_err.0.contains("incomplete or malformed"),
        "expected malformed TTC error, got: {ttc_err}"
    );

    // Header + `name`-only SFNT blob (parsable by `fontdb` metadata alone, but missing glyph
    // tables like `head`/`maxp`/`cmap`/`glyf`) is rejected.
    let header_only = make_name_only_sfnt("RuneHeaderOnlyFont");
    let incomplete_err = svg_rgba_with_options(
        svg,
        &SvgRasterOptions::new(64).font_bytes(header_only),
    )
    .expect_err("header/name-only SFNT blob without glyph tables must be rejected");
    assert!(
        incomplete_err.0.contains("incomplete or malformed"),
        "expected incomplete-tables error, got: {incomplete_err}"
    );

    // Truncated internal tables (`hmtx`, `loca`, `cmap` directory, subtable offset, and subtable
    // declared length) inside an otherwise valid SFNT are rejected.
    for (tag, bad_len) in [
        (b"hmtx", 4u32),
        (b"loca", 8u32),
        (b"cmap", 8u32),
        (b"cmap", 20u32),
        (b"cmap", 100u32),
    ] {
        let truncated = patch_sfnt_table_length(&regular, tag, bad_len);
        let trunc_err = svg_rgba_with_options(svg, &SvgRasterOptions::new(64).font_bytes(truncated))
            .expect_err("truncated SFNT table must be rejected before fontdb");
        assert!(
            trunc_err.0.contains("incomplete or malformed"),
            "expected truncated {:?} (len={bad_len}) error, got: {trunc_err}",
            std::str::from_utf8(tag)
        );
    }

    // Out-of-bounds and non-monotonic `loca` offsets into `glyf` are rejected.
    let loca_off = find_sfnt_table_offset(&regular, b"loca");
    let mut oob_loca = regular.to_vec();
    oob_loca[loca_off + 12..loca_off + 16].copy_from_slice(&100u32.to_be_bytes());
    let oob_err = svg_rgba_with_options(svg, &SvgRasterOptions::new(64).font_bytes(oob_loca))
        .expect_err("out-of-bounds loca offset must be rejected");
    assert!(
        oob_err.0.contains("incomplete or malformed"),
        "expected out-of-bounds loca error, got: {oob_err}"
    );

    let mut non_mono_loca = regular.to_vec();
    non_mono_loca[loca_off + 4..loca_off + 8].copy_from_slice(&20u32.to_be_bytes());
    non_mono_loca[loca_off + 8..loca_off + 12].copy_from_slice(&0u32.to_be_bytes());
    let mono_err = svg_rgba_with_options(svg, &SvgRasterOptions::new(64).font_bytes(non_mono_loca))
        .expect_err("non-monotonic loca offsets must be rejected");
    assert!(
        mono_err.0.contains("incomplete or malformed"),
        "expected non-monotonic loca error, got: {mono_err}"
    );

    // Exceeding MAX_SVG_FONT_BLOBS is rejected.
    let mut too_many = SvgRasterOptions::new(64);
    for _ in 0..=MAX_SVG_FONT_BLOBS {
        too_many = too_many.font_bytes(Arc::clone(&regular));
    }
    let blob_err = svg_rgba_with_options(svg, &too_many)
        .expect_err("exceeding MAX_SVG_FONT_BLOBS must be rejected");
    assert!(
        blob_err.0.contains("maximum font count"),
        "expected font-count budget error, got: {blob_err}"
    );

    // Exceeding MAX_SVG_FONT_BYTES is rejected (share one 2 MiB Arc to keep test RAM tiny).
    let chunk: Arc<[u8]> = vec![0u8; 2 << 20].into();
    let chunks_needed = (MAX_SVG_FONT_BYTES / chunk.len()) + 1;
    assert!(chunks_needed <= MAX_SVG_FONT_BLOBS);
    let mut too_big = SvgRasterOptions::new(64);
    for _ in 0..chunks_needed {
        too_big = too_big.font_bytes(Arc::clone(&chunk));
    }
    let bytes_err = svg_rgba_with_options(svg, &too_big)
        .expect_err("exceeding MAX_SVG_FONT_BYTES must be rejected");
    assert!(
        bytes_err.0.contains("maximum budget"),
        "expected font-byte budget error, got: {bytes_err}"
    );

    // ImageLimits::with_max_side and with_max_alloc are enforced.
    let side_opts = SvgRasterOptions::new(64)
        .font_bytes(Arc::clone(&regular))
        .limits(ImageLimits::new().with_max_side(16));
    assert!(
        svg_rgba_with_options(svg, &side_opts).is_err(),
        "max_side limit smaller than requested raster must fail"
    );

    let alloc_opts = SvgRasterOptions::new(64)
        .font_bytes(Arc::clone(&regular))
        .limits(ImageLimits::new().with_max_alloc(64));
    assert!(
        svg_rgba_with_options(svg, &alloc_opts).is_err(),
        "max_alloc limit smaller than requested raster must fail"
    );

    let fitting_opts = SvgRasterOptions::new(64)
        .font_bytes(regular)
        .limits(ImageLimits::new().with_max_side(64));
    let (w, h, rgba) = svg_rgba_with_options(svg, &fitting_opts)
        .expect("raster within ImageLimits must succeed");
    assert_eq!((w, h), (64, 64));
    assert!(count_opaque_red_pixels(&rgba) > 50);
}

#[test]
fn default_svg_fonts_hash_is_deterministic_and_domain_separated() {
    let font_a = make_synthetic_ttf("HashFontA", 400, (100, 0, 300, 600));
    let font_b = make_synthetic_ttf("HashFontB", 400, (150, 0, 350, 600));

    assert!(
        SvgRasterOptions::new(0)
            .build_default_svg_fonts()
            .expect("empty options succeed")
            .is_none()
    );
    assert!(
        SvgRasterOptions::new(0)
            .fallback_family("HashFontA")
            .build_default_svg_fonts()
            .expect("fallback without font blobs clears to None")
            .is_none()
    );

    let a1 = SvgRasterOptions::new(0)
        .font_bytes(font_a.clone())
        .fallback_family("HashFontA")
        .build_default_svg_fonts()
        .unwrap()
        .unwrap();
    let a2 = SvgRasterOptions::new(64)
        .font_bytes(font_a.clone())
        .fallback_family("  HashFontA  ")
        .build_default_svg_fonts()
        .unwrap()
        .unwrap();
    let a_no_fb = SvgRasterOptions::new(0)
        .font_bytes(font_a.clone())
        .build_default_svg_fonts()
        .unwrap()
        .unwrap();
    let a_other_fb = SvgRasterOptions::new(0)
        .font_bytes(font_a.clone())
        .fallback_family("HashFontB")
        .build_default_svg_fonts()
        .unwrap()
        .unwrap();
    let ab = SvgRasterOptions::new(0)
        .font_bytes(font_a.clone())
        .font_bytes(font_b.clone())
        .build_default_svg_fonts()
        .unwrap()
        .unwrap();
    let ba = SvgRasterOptions::new(0)
        .font_bytes(font_b)
        .font_bytes(font_a)
        .build_default_svg_fonts()
        .unwrap()
        .unwrap();

    assert_ne!(a1.hash(), super::options::NO_SVG_FONTS_HASH);
    assert_eq!(a1.hash(), a2.hash(), "max_side and whitespace around fallback do not change hash");
    assert_ne!(a1.hash(), a_no_fb.hash());
    assert_ne!(a1.hash(), a_other_fb.hash());
    assert_ne!(ab.hash(), ba.hash(), "font blob ordering affects digest");
}

#[test]
fn build_default_from_slices_skips_invalid_and_matches_options_hash() {
    let valid: &'static [u8] =
        Box::leak(make_synthetic_ttf("SeedFont", 400, (100, 0, 350, 700)).into_boxed_slice());
    assert!(super::options::build_default_from_slices(&[], Some("SeedFont")).is_none());
    assert!(
        super::options::build_default_from_slices(&[b"", b"not-a-font"], Some("SeedFont"))
            .is_none()
    );

    let seeded = super::options::build_default_from_slices(
        &[b"", b"wOF2-unsupported", valid, b"corrupt"],
        Some("SeedFont"),
    )
    .expect("valid slice survives alongside invalid blobs");
    let expected = SvgRasterOptions::new(0)
        .font_bytes(valid)
        .fallback_family("SeedFont")
        .build_default_svg_fonts()
        .unwrap()
        .unwrap();
    assert_eq!(seeded.hash(), expected.hash());

    // Extra blobs beyond MAX_SVG_FONT_BLOBS are silently skipped rather than rejected.
    let many: Vec<&'static [u8]> = vec![valid; MAX_SVG_FONT_BLOBS + 4];
    let capped = super::options::build_default_from_slices(&many, Some("SeedFont"))
        .expect("over-cap slice list keeps first MAX_SVG_FONT_BLOBS faces");
    assert!(!capped.font_set().is_empty());
}

#[test]
fn compiled_svg_cache_separates_entries_by_fonts_hash() {
    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64">
        <text x="8" y="48" font-size="32" fill="#ff0000">A</text>
    </svg>"##;
    let limits = ImageLimits::new();
    let base_key = super::CompiledSvgKey {
        bytes_hash: *rune_core::blake3::hash(svg).as_bytes(),
        fonts_hash: super::options::NO_SVG_FONTS_HASH,
        bytes_len: svg.len(),
        max_side: limits.max_side(),
        max_pixels: limits.max_pixels(),
        max_alloc_bytes: limits.max_alloc(),
        decode_rasters: true,
    };
    let font_key = super::CompiledSvgKey {
        fonts_hash: [0x5Au8; 32],
        ..base_key
    };
    let opts = super::build_options(limits, true, None);
    let compiled = Arc::new(rune_svg::compile_svg(svg, &opts).expect("compile"));
    let mut cache = super::CompiledSvgCache::default();
    cache.insert(base_key, Arc::clone(&compiled));
    assert!(cache.get(base_key).is_some());
    assert!(cache.get(font_key).is_none());
}

#[test]
fn svg_font_snapshot_pins_decode_and_reload_against_different_snapshots() {
    use crate::cache::SvgFontSnapshot;
    use crate::gpu_only::ReloadInput;
    use crate::image::Input;
    use crate::mips::ResizeTarget;
    use crate::place::SurfaceFit;

    let narrow = make_synthetic_ttf("SnapFontNarrow", 400, (100, 0, 220, 700));
    let wide = make_synthetic_ttf("SnapFontWide", 400, (50, 0, 850, 700));
    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64" viewBox="0 0 64 64">
        <text x="4" y="52" font-family="sans-serif" font-size="48" fill="#ff0000">A</text>
    </svg>"##;

    let snap_a = SvgFontSnapshot::from_default(
        SvgRasterOptions::new(0)
            .font_bytes(narrow)
            .fallback_family("SnapFontNarrow")
            .build_default_svg_fonts()
            .unwrap(),
    );
    let snap_b = SvgFontSnapshot::from_default(
        SvgRasterOptions::new(0)
            .font_bytes(wide)
            .fallback_family("SnapFontWide")
            .build_default_svg_fonts()
            .unwrap(),
    );
    let snap_empty = SvgFontSnapshot::empty();

    let mut hash_a = rune_core::blake3::Hasher::new();
    let mut hash_b = rune_core::blake3::Hasher::new();
    snap_a.mix_hash(&mut hash_a);
    snap_b.mix_hash(&mut hash_b);
    assert_ne!(hash_a.finalize().as_bytes(), hash_b.finalize().as_bytes());

    let limits = ImageLimits::new();
    let (_, _, _, pm_a) = super::svg_pixmap_with_fonts(svg, 64, limits, &snap_a).unwrap();
    let (_, _, _, pm_b) = super::svg_pixmap_with_fonts(svg, 64, limits, &snap_b).unwrap();
    let ink_a = count_opaque_red_pixels(&pm_a.into_straight_rgba());
    let ink_b = count_opaque_red_pixels(&pm_b.into_straight_rgba());
    assert!(ink_b > ink_a && ink_a > 0, "wide ({ink_b}) > narrow ({ink_a}) > 0");

    // Decoding under snap_a after snap_b warmed COMPILED_SVG_CACHE still renders snap_a's ink.
    let dec_a = Input::Svg(Arc::from(svg.as_slice()), 64)
        .decode(&snap_a, &|| true)
        .expect("alive")
        .ok()
        .expect("decode under snap_a");
    let (_, _, rgba_a) = crate::readback::decoded_to_rgba(&dec_a).unwrap();
    let dec_ink_a = count_opaque_red_pixels(&rgba_a);
    assert!(dec_ink_a > 0 && dec_ink_a < ink_b, "snap_a decoded ink ({dec_ink_a}) must stay distinct from snap_b ({ink_b})");

    // Decoding under snap_empty renders zero text pixels.
    let dec_empty = Input::Encoded(Arc::from(svg.as_slice()))
        .decode(&snap_empty, &|| true)
        .expect("alive")
        .ok()
        .expect("decode under snap_empty");
    let (_, _, rgba_empty) = crate::readback::decoded_to_rgba(&dec_empty).unwrap();
    assert_eq!(count_non_transparent_pixels(&rgba_empty), 0);

    // Resized SVG decode honors the captured snapshot directly.
    let dec_resized = crate::scaled::decode_svg_resized_alive(
        svg,
        ResizeTarget::exact(64, 64, SurfaceFit::Fit),
        limits,
        &snap_a,
        &|| true,
    )
    .expect("alive")
    .expect("resized decode under snap_a");
    let (_, _, rgba_resized) = crate::readback::decoded_to_rgba(&dec_resized).unwrap();
    assert_eq!(count_opaque_red_pixels(&rgba_resized), dec_ink_a);

    // GPU-only reload preserves snap_a when paired with ReloadSpec.svg_fonts.
    let gpu_limits = limits.with_gpu_only(true);
    let orig = Input::SvgLimited(Box::new((Arc::from(svg.as_slice()), 64, gpu_limits)));
    let reload = ReloadInput::from_input(&orig).expect("gpu_only SVG captures ReloadInput");
    let reloaded = reload
        .into_input()
        .decode(&snap_a, &|| true)
        .expect("alive")
        .ok()
        .expect("reloaded decode under snap_a");
    let (_, _, rgba_reloaded) = crate::readback::decoded_to_rgba(&reloaded).unwrap();
    assert_eq!(rgba_reloaded, rgba_a);
}
