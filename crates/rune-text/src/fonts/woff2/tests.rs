use std::sync::Arc;

use parley::PositionedLayoutItem;
use rune_core::tok::{Family, TextStyle};
use skrifa::instance::{LocationRef, Size};
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::string::StringId;
use skrifa::{FontRef, GlyphId, MetadataProvider, Tag};

use super::{
    HEAD_CHECKSUM_MAGIC, MAX_WOFF2_DECOMPRESSED_BYTES, Woff2Error, decode_if_woff2, decode_woff2,
    decode_woff2_with_limit, is_woff2, sfnt::opentype_checksum,
};
use crate::{FontConfig, TextSystem};

const GEIST_WOFF2: &[u8] = include_bytes!("../../../../../site/public/fonts/geist.woff2");
const GEIST_MONO_WOFF2: &[u8] = include_bytes!("../../../../../site/public/fonts/geist-mono.woff2");
const GEIST_TTF: &[u8] = include_bytes!("../../../../../www/public/fonts/geist.ttf");

/// Real 14-byte RFC 7932 Brotli stream that decompresses to 2 MiB (2,097,152 bytes) of zeros.
const BROTLI_2MIB_BOMB: &[u8] = &[155, 255, 255, 31, 248, 39, 0, 226, 177, 64, 32, 247, 254, 3];

#[derive(Debug, Default, PartialEq)]
struct RecordPen(Vec<(u8, Vec<u32>)>);

impl OutlinePen for RecordPen {
    fn move_to(&mut self, x: f32, y: f32) {
        self.0.push((0, vec![x.to_bits(), y.to_bits()]));
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.0.push((1, vec![x.to_bits(), y.to_bits()]));
    }
    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        self.0.push((2, vec![cx0.to_bits(), cy0.to_bits(), x.to_bits(), y.to_bits()]));
    }
    fn curve_to(&mut self, c0x: f32, c0y: f32, c1x: f32, c1y: f32, x: f32, y: f32) {
        self.0.push((
            3,
            vec![c0x.to_bits(), c0y.to_bits(), c1x.to_bits(), c1y.to_bits(), x.to_bits(), y.to_bits()],
        ));
    }
    fn close(&mut self) {
        self.0.push((4, Vec::new()));
    }
}

/// Encodes `data` (`<= 65536` bytes) into a valid RFC 7932 stored (uncompressed) Brotli stream.
fn brotli_stored(data: &[u8]) -> Vec<u8> {
    assert!(data.len() <= 65_536);
    let mut out = Vec::with_capacity(data.len() + 8);
    let mut bit_buf: u64 = 0;
    let mut bit_cnt: u32 = 0;
    fn push(out: &mut Vec<u8>, bit_buf: &mut u64, bit_cnt: &mut u32, val: u64, n: u32) {
        *bit_buf |= val << *bit_cnt;
        *bit_cnt += n;
        while *bit_cnt >= 8 {
            out.push((*bit_buf & 0xFF) as u8);
            *bit_buf >>= 8;
            *bit_cnt -= 8;
        }
    }
    push(&mut out, &mut bit_buf, &mut bit_cnt, 0, 1); // WBITS = 16
    if !data.is_empty() {
        push(&mut out, &mut bit_buf, &mut bit_cnt, 0, 1); // ISLAST = 0
        push(&mut out, &mut bit_buf, &mut bit_cnt, 0, 2); // MNIBBLES = 4 (16-bit MLEN)
        push(&mut out, &mut bit_buf, &mut bit_cnt, (data.len() - 1) as u64, 16);
        push(&mut out, &mut bit_buf, &mut bit_cnt, 1, 1); // ISUNCOMPRESSED = 1
        if bit_cnt > 0 {
            out.push((bit_buf & 0xFF) as u8);
            bit_buf = 0;
            bit_cnt = 0;
        }
        out.extend_from_slice(data);
    }
    push(&mut out, &mut bit_buf, &mut bit_cnt, 1, 1); // ISLAST = 1
    push(&mut out, &mut bit_buf, &mut bit_cnt, 1, 1); // ISLASTEMPTY = 1
    if bit_cnt > 0 {
        out.push((bit_buf & 0xFF) as u8);
    }
    out
}

fn push_base128(out: &mut Vec<u8>, mut val: u32) {
    let mut tmp = [0u8; 5];
    let mut n = 0usize;
    loop {
        tmp[n] = (val & 0x7F) as u8;
        val >>= 7;
        n += 1;
        if val == 0 {
            break;
        }
    }
    for i in (0..n).rev() {
        let mut b = tmp[i];
        if i != 0 {
            b |= 0x80;
        }
        out.push(b);
    }
}

/// Builds a synthetic WOFF2 file from `(flags, optional_explicit_tag, orig_len, transform_len, payload)`
/// entries using a stored Brotli stream.
fn build_woff2(
    flavor: u32,
    total_sfnt_size: u32,
    tables: &[(u8, Option<[u8; 4]>, u32, Option<u32>, &[u8])],
    collection_dir: &[u8],
    override_compressed: Option<&[u8]>,
) -> Vec<u8> {
    let mut dir = Vec::new();
    let mut raw_stream = Vec::new();
    for &(flags, explicit_tag, orig_len, transform_len, payload) in tables {
        dir.push(flags);
        if let Some(tag) = explicit_tag {
            dir.extend_from_slice(&tag);
        }
        push_base128(&mut dir, orig_len);
        if let Some(tlen) = transform_len {
            push_base128(&mut dir, tlen);
        }
        raw_stream.extend_from_slice(payload);
    }
    dir.extend_from_slice(collection_dir);

    let compressed = match override_compressed {
        Some(custom) => custom.to_vec(),
        None => brotli_stored(&raw_stream),
    };
    let unpadded_len = 48 + dir.len() + compressed.len();
    let padded_len = (unpadded_len + 3) & !3;

    let mut out = Vec::with_capacity(padded_len);
    out.extend_from_slice(b"wOF2");
    out.extend_from_slice(&flavor.to_be_bytes());
    out.extend_from_slice(&(padded_len as u32).to_be_bytes());
    out.extend_from_slice(&(tables.len() as u16).to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes()); // reserved
    out.extend_from_slice(&total_sfnt_size.to_be_bytes());
    out.extend_from_slice(&(compressed.len() as u32).to_be_bytes());
    out.extend_from_slice(&[0u8; 24]); // version + meta + priv
    out.extend_from_slice(&dir);
    out.extend_from_slice(&compressed);
    out.resize(padded_len, 0);
    out
}

fn minimal_head(index_to_loc_format: i16) -> Vec<u8> {
    let mut head = vec![0u8; 54];
    head[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    head[12..16].copy_from_slice(&0x5F0F_3CF5u32.to_be_bytes()); // magicNumber
    head[18..20].copy_from_slice(&1000u16.to_be_bytes()); // unitsPerEm
    head[50..52].copy_from_slice(&index_to_loc_format.to_be_bytes());
    head
}

fn minimal_hhea(num_h_metrics: u16) -> Vec<u8> {
    let mut hhea = vec![0u8; 36];
    hhea[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    hhea[4..6].copy_from_slice(&800i16.to_be_bytes()); // ascent
    hhea[6..8].copy_from_slice(&(-200i16).to_be_bytes()); // descent
    hhea[34..36].copy_from_slice(&num_h_metrics.to_be_bytes());
    hhea
}

fn minimal_maxp(num_glyphs: u16) -> Vec<u8> {
    let mut maxp = Vec::with_capacity(6);
    maxp.extend_from_slice(&0x0000_5000u32.to_be_bytes());
    maxp.extend_from_slice(&num_glyphs.to_be_bytes());
    maxp
}

/// Builds a minimal transformed `glyf` table with 2 glyphs:
/// - glyph 0: empty (`nContours = 0`, `xMin = 0`)
/// - glyph 1: simple triangle starting at `(100, 0) -> (300, 0) -> (200, 500)` (`xMin = 100`)
fn minimal_transformed_glyf() -> Vec<u8> {
    let mut n_contour = Vec::new();
    n_contour.extend_from_slice(&0i16.to_be_bytes()); // glyph 0 empty
    n_contour.extend_from_slice(&1i16.to_be_bytes()); // glyph 1 simple, 1 contour

    let n_points = vec![3u8]; // 3 points in contour 0

    // Triplet flags (bit 7 = 0 => on-curve):
    // p0: dx=+100, dy=0  => idx 11 (k=1: +dx, 1 byte 100)
    // p1: dx=+200, dy=0  => idx 11 (k=1: +dx, 1 byte 200)
    // p2: dx=-100, dy=+500 => idx 94? Let's use idx 122 (k=2: -dx, +dy, 12-bit coords: 100=0x064, 500=0x1F4)
    let flags = vec![11u8, 11u8, 122u8];
    let glyph_stream = vec![
        100u8, // p0 dx=+100
        200u8, // p1 dx=+200
        0x06, 0x41, 0xF4, // p2 dx=-100 (0x064), dy=+500 (0x1F4)
        0u8, // instructionLength = 0
    ];
    let bbox_stream = vec![0u8; 4]; // 4-byte bitmap, no explicit bboxes

    let mut out = Vec::new();
    out.extend_from_slice(&0u16.to_be_bytes()); // reserved
    out.extend_from_slice(&0u16.to_be_bytes()); // optionFlags
    out.extend_from_slice(&2u16.to_be_bytes()); // numGlyphs = 2
    out.extend_from_slice(&0u16.to_be_bytes()); // indexFormat = 0 (short loca)
    for len in [
        n_contour.len(),
        n_points.len(),
        flags.len(),
        glyph_stream.len(),
        0usize,
        bbox_stream.len(),
        0usize,
    ] {
        out.extend_from_slice(&(len as u32).to_be_bytes());
    }
    out.extend_from_slice(&n_contour);
    out.extend_from_slice(&n_points);
    out.extend_from_slice(&flags);
    out.extend_from_slice(&glyph_stream);
    out.extend_from_slice(&bbox_stream);
    out
}

#[test]
fn decodes_real_woff2_fonts_to_valid_sfnt_matching_ttf_outlines() {
    assert!(is_woff2(GEIST_WOFF2));
    assert!(is_woff2(GEIST_MONO_WOFF2));
    assert!(!is_woff2(GEIST_TTF));

    for (woff2, expected_family) in [
        (GEIST_WOFF2, "Geist"),
        (GEIST_MONO_WOFF2, "Geist Mono"),
    ] {
        let sfnt = decode_woff2(woff2).expect("valid WOFF2 must decode");
        assert!(sfnt.len() > woff2.len(), "decoded SFNT should expand beyond compressed WOFF2");
        assert_eq!(
            opentype_checksum(&sfnt),
            HEAD_CHECKSUM_MAGIC,
            "decoded SFNT head.checkSumAdjustment must make whole-font checksum 0xB1B0AFBA",
        );

        let face = FontRef::from_index(&sfnt, 0).expect("decoded SFNT must parse with skrifa");
        let family = face
            .localized_strings(StringId::FAMILY_NAME)
            .english_or_first()
            .map(|s| s.to_string());
        assert_eq!(family.as_deref(), Some(expected_family));

        let unscaled = Size::unscaled();
        let loc = LocationRef::default();
        let metrics = face.metrics(unscaled, loc);
        assert!(metrics.glyph_count > 500);

        let outlines = face.outline_glyphs();
        for gid in 0..metrics.glyph_count {
            if let Some(og) = outlines.get(GlyphId::new(u32::from(gid))) {
                let mut pen = RecordPen::default();
                og.draw(DrawSettings::unhinted(unscaled, loc), &mut pen)
                    .expect("every decoded glyph outline must draw");
            }
        }
    }

    // Compare printable ASCII outlines & advances of decoded `geist.woff2` against `geist.ttf`.
    let decoded_geist = decode_woff2(GEIST_WOFF2).expect("geist.woff2 decode");
    let a = FontRef::from_index(&decoded_geist, 0).unwrap();
    let b = FontRef::from_index(GEIST_TTF, 0).unwrap();
    let unscaled = Size::unscaled();
    let loc = LocationRef::default();
    let (ma, mb) = (a.glyph_metrics(unscaled, loc), b.glyph_metrics(unscaled, loc));
    let (oa, ob) = (a.outline_glyphs(), b.outline_glyphs());
    let mut compared = 0usize;
    for ch in '!'..='~' {
        let (Some(ga), Some(gb)) = (a.charmap().map(ch), b.charmap().map(ch)) else {
            continue;
        };
        assert_eq!(ma.advance_width(ga), mb.advance_width(gb), "advance mismatch for {ch:?}");
        let mut pa = RecordPen::default();
        let mut pb = RecordPen::default();
        if let Some(og) = oa.get(ga) {
            og.draw(DrawSettings::unhinted(unscaled, loc), &mut pa).unwrap();
        }
        if let Some(og) = ob.get(gb) {
            og.draw(DrawSettings::unhinted(unscaled, loc), &mut pb).unwrap();
        }
        assert_eq!(pa, pb, "outline mismatch for {ch:?}");
        compared += 1;
    }
    assert_eq!(compared, 94);
}

#[test]
fn woff2_fonts_register_and_shape_in_text_system_and_font_config() {
    let mut ts = TextSystem::with_config(
        FontConfig::new()
            .bundled_fonts(false)
            .fonts(&[GEIST_WOFF2])
            .families("Geist", "Geist Mono"),
    );
    assert_eq!(ts.resolved_family(Family::Sans).as_deref(), Some("Geist"));
    let layout = ts.layout_rich("Hello WOFF2 12345", &[], TextStyle::new(15.0, 500.0), 1.0, None);
    assert!(layout.full_width() > 50.0);
    for line in layout.lines() {
        for item in line.items() {
            if let PositionedLayoutItem::GlyphRun(run) = item {
                assert!(run.glyphs().all(|g| g.id != 0), "expected zero .notdef glyphs from Geist WOFF2");
            }
        }
    }

    // Dynamic `add_font_bytes` accepts WOFF2 and makes the new family selectable immediately.
    let added = ts.add_font_bytes(GEIST_MONO_WOFF2);
    assert_eq!(added, vec!["Geist Mono"]);
    assert_eq!(ts.resolved_family(Family::Mono).as_deref(), Some("Geist Mono"));

    // Corrupt WOFF2 bytes are cleanly rejected without panicking or registering anything.
    assert!(ts.add_font_bytes(&b"wOF2corrupt_truncated"[..]).is_empty());
}

#[test]
fn decodes_transformed_hmtx_from_glyf_xmins() {
    let head = minimal_head(0);
    let hhea = minimal_hhea(1); // glyph 0 proportional, glyph 1 monospaced
    let maxp = minimal_maxp(2);
    let glyf = minimal_transformed_glyf();
    // flags = 0x03 => both proportional and monospaced LSBs omitted and reconstructed from glyf xMin.
    let mut hmtx = vec![0x03u8];
    hmtx.extend_from_slice(&600u16.to_be_bytes()); // advanceWidth[0] = 600

    let woff2 = build_woff2(
        0x0001_0000,
        512,
        &[
            (1, None, head.len() as u32, None, &head), // head (idx 1)
            (2, None, hhea.len() as u32, None, &hhea), // hhea (idx 2)
            (3 | (1 << 6), None, 6, Some(hmtx.len() as u32), &hmtx), // hmtx transformed (ver 1)
            (4, None, maxp.len() as u32, None, &maxp), // maxp (idx 4)
            (10, None, 64, Some(glyf.len() as u32), &glyf), // glyf transformed (ver 0)
            (11, None, 6, Some(0), &[]), // loca transformed (ver 0, transformLen=0)
        ],
        &[],
        None,
    );

    let sfnt = decode_woff2(&woff2).expect("transformed hmtx WOFF2 must decode");
    let face = FontRef::from_index(&sfnt, 0).expect("decoded SFNT must parse");
    let hmtx_bytes = face.table_data(Tag::new(b"hmtx")).expect("hmtx table present");
    assert_eq!(hmtx_bytes.as_bytes().len(), 6);
    // Glyph 0: advance 600, lsb 0 (empty glyph xMin = 0).
    assert_eq!(u16::from_be_bytes([hmtx_bytes.as_bytes()[0], hmtx_bytes.as_bytes()[1]]), 600);
    assert_eq!(i16::from_be_bytes([hmtx_bytes.as_bytes()[2], hmtx_bytes.as_bytes()[3]]), 0);
    // Glyph 1: monospaced lsb = 100 (triangle xMin = 100).
    assert_eq!(i16::from_be_bytes([hmtx_bytes.as_bytes()[4], hmtx_bytes.as_bytes()[5]]), 100);
}

#[test]
fn decodes_woff2_font_collection_ttcf() {
    let head0 = minimal_head(0);
    let head1 = minimal_head(0);
    let maxp = minimal_maxp(1);

    let mut coll = Vec::new();
    coll.extend_from_slice(&0x0001_0000u32.to_be_bytes()); // TTC v1
    coll.push(2); // numFonts = 2
    // Font 0: 2 tables (head0=0, maxp=2)
    coll.push(2);
    coll.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    coll.push(0);
    coll.push(2);
    // Font 1: 2 tables (head1=1, maxp=2 shared!)
    coll.push(2);
    coll.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    coll.push(1);
    coll.push(2);

    let woff2 = build_woff2(
        0x7474_6366, // "ttcf"
        512,
        &[
            (1, None, head0.len() as u32, None, &head0),
            (1, None, head1.len() as u32, None, &head1),
            (4, None, maxp.len() as u32, None, &maxp),
        ],
        &coll,
        None,
    );

    let ttc = decode_woff2(&woff2).expect("WOFF2 collection must decode");
    assert_eq!(&ttc[0..4], b"ttcf");
    assert!(FontRef::from_index(&ttc, 0).is_ok());
    assert!(FontRef::from_index(&ttc, 1).is_ok());
}

#[test]
fn rejects_malformed_corrupt_and_oversized_woff2_inputs() {
    // Non-WOFF2 & truncated header.
    assert_eq!(decode_woff2(b""), Err(Woff2Error::InvalidSignature));
    assert_eq!(decode_woff2(b"wOFF1234"), Err(Woff2Error::InvalidSignature));
    assert_eq!(decode_woff2(b"wOF2short"), Err(Woff2Error::TruncatedInput));

    // Oversized input / declared SFNT size rejected strictly by limit.
    assert_eq!(
        decode_woff2_with_limit(GEIST_WOFF2, 1024),
        Err(Woff2Error::SizeLimitExceeded { limit: 1024 }),
    );
    assert_eq!(
        decode_woff2_with_limit(GEIST_WOFF2, GEIST_WOFF2.len() + 100),
        Err(Woff2Error::SizeLimitExceeded { limit: GEIST_WOFF2.len() + 100 }),
    );
    assert!(decode_if_woff2(Arc::from(GEIST_WOFF2), 1024).is_none());

    // Non-zero reserved field.
    let mut bad_reserved = GEIST_WOFF2.to_vec();
    bad_reserved[14] = 1;
    assert!(matches!(decode_woff2(&bad_reserved), Err(Woff2Error::InvalidHeader(_))));

    // Length field mismatch.
    let mut bad_len = GEIST_WOFF2.to_vec();
    bad_len.push(0);
    assert!(matches!(decode_woff2(&bad_len), Err(Woff2Error::InvalidHeader(_))));

    // Unsupported transform version on `head`.
    let head = minimal_head(0);
    let bad_transform = build_woff2(
        0x0001_0000,
        128,
        &[(1 | (1 << 6), None, head.len() as u32, None, &head)],
        &[],
        None,
    );
    assert!(matches!(decode_woff2(&bad_transform), Err(Woff2Error::InvalidTableDirectory(_))));

    // Duplicate table tag in single-font WOFF2.
    let dup_tag = build_woff2(
        0x0001_0000,
        256,
        &[
            (1, None, head.len() as u32, None, &head),
            (1, None, head.len() as u32, None, &head),
        ],
        &[],
        None,
    );
    assert!(matches!(decode_woff2(&dup_tag), Err(Woff2Error::InvalidTableDirectory(_))));

    // Corrupt Brotli stream.
    let bad_brotli = build_woff2(
        0x0001_0000,
        128,
        &[(1, None, head.len() as u32, None, &head)],
        &[],
        Some(&[0xFF, 0xFF, 0xFF, 0xFF]),
    );
    assert_eq!(decode_woff2(&bad_brotli), Err(Woff2Error::BrotliDecompressFailed));

    // Brotli zip-bomb (14 bytes -> 2 MiB) with forged small table size must fail immediately.
    let zip_bomb_forged = build_woff2(
        0x0001_0000,
        128,
        &[(1, None, 54, None, &head)],
        &[],
        Some(BROTLI_2MIB_BOMB),
    );
    assert!(matches!(
        decode_woff2_with_limit(&zip_bomb_forged, 64 * 1024),
        Err(Woff2Error::DecompressedSizeMismatch { .. } | Woff2Error::SizeLimitExceeded { .. }),
    ));

    // Brotli zip-bomb declaring 2 MiB against a 64 KiB cap must fail before decompression.
    let zip_bomb_declared = build_woff2(
        0x0001_0000,
        2 * 1024 * 1024 + 64,
        &[(1, None, 2 * 1024 * 1024, None, &[])],
        &[],
        Some(BROTLI_2MIB_BOMB),
    );
    assert_eq!(
        decode_woff2_with_limit(&zip_bomb_declared, 64 * 1024),
        Err(Woff2Error::SizeLimitExceeded { limit: 64 * 1024 }),
    );

    // Ensure default limit matches `MAX_FONT_BYTES` (64 MiB).
    assert_eq!(MAX_WOFF2_DECOMPRESSED_BYTES, 64 * 1024 * 1024);
}

/// Builds a transformed `glyf` table with `num_glyphs` (`>= 2`): glyph 0 empty and glyphs
/// `1..num_glyphs` simple triangles (`xMin = 100`), suitable for testing multi-font TTC sharing
/// and cumulative memory limits.
fn transformed_glyf_with_triangles(num_glyphs: u16) -> Vec<u8> {
    assert!(num_glyphs >= 2);
    let tri_count = usize::from(num_glyphs - 1);
    let mut n_contour = Vec::with_capacity(usize::from(num_glyphs) * 2);
    n_contour.extend_from_slice(&0i16.to_be_bytes());
    for _ in 0..tri_count {
        n_contour.extend_from_slice(&1i16.to_be_bytes());
    }
    let n_points = vec![3u8; tri_count];
    let mut flags = Vec::with_capacity(tri_count * 3);
    let mut glyph_stream = Vec::with_capacity(tri_count * 6);
    for _ in 0..tri_count {
        flags.extend_from_slice(&[11u8, 11u8, 122u8]);
        glyph_stream.extend_from_slice(&[100u8, 200u8, 0x06, 0x41, 0xF4, 0u8]);
    }
    let bitmap_len = usize::from(num_glyphs).div_ceil(32) * 4;
    let bbox_stream = vec![0u8; bitmap_len];

    let mut out = Vec::new();
    out.extend_from_slice(&0u16.to_be_bytes()); // reserved
    out.extend_from_slice(&0u16.to_be_bytes()); // optionFlags
    out.extend_from_slice(&num_glyphs.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes()); // indexFormat = 0 (short loca)
    for len in [
        n_contour.len(),
        n_points.len(),
        flags.len(),
        glyph_stream.len(),
        0usize,
        bbox_stream.len(),
        0usize,
    ] {
        out.extend_from_slice(&(len as u32).to_be_bytes());
    }
    out.extend_from_slice(&n_contour);
    out.extend_from_slice(&n_points);
    out.extend_from_slice(&flags);
    out.extend_from_slice(&glyph_stream);
    out.extend_from_slice(&bbox_stream);
    out
}

#[test]
fn collection_shares_transformed_tables_and_enforces_cumulative_budget() {
    let num_glyphs: u16 = 250;
    let head = minimal_head(0);
    let hhea = minimal_hhea(1);
    let maxp = minimal_maxp(num_glyphs);
    let glyf = transformed_glyf_with_triangles(num_glyphs);
    let loca_orig_len = u32::from(num_glyphs + 1) * 2;
    let hmtx_orig_len = 4 + u32::from(num_glyphs - 1) * 2;
    let mut hmtx = vec![0x03u8]; // reconstruct both proportional & monospace LSBs from glyf xMin
    hmtx.extend_from_slice(&600u16.to_be_bytes());

    // 200 fonts all sharing the exact same transformed glyf/loca/hmtx entries.
    // Rebuilding per font without sharing would exceed 1 MiB; shared output fits under 32 KiB.
    let num_fonts: u8 = 200;
    let mut coll = Vec::new();
    coll.extend_from_slice(&0x0001_0000u32.to_be_bytes()); // TTC v1
    coll.push(num_fonts);
    for _ in 0..num_fonts {
        coll.push(6); // head, hhea, hmtx, maxp, glyf, loca
        coll.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        coll.extend_from_slice(&[0, 1, 2, 3, 4, 5]);
    }

    let woff2 = build_woff2(
        0x7474_6366, // "ttcf"
        512,         // forged small totalSfntSize to verify actual output bounds
        &[
            (1, None, head.len() as u32, None, &head),
            (2, None, hhea.len() as u32, None, &hhea),
            (3 | (1 << 6), None, hmtx_orig_len, Some(hmtx.len() as u32), &hmtx),
            (4, None, maxp.len() as u32, None, &maxp),
            (10, None, 8192, Some(glyf.len() as u32), &glyf),
            (11, None, loca_orig_len, Some(0), &[]),
        ],
        &coll,
        None,
    );

    let tight_limit = 32 * 1024;
    let ttc = decode_woff2_with_limit(&woff2, tight_limit)
        .expect("200-font shared transformed TTC must decode within tight 32 KiB cap");
    assert_eq!(&ttc[0..4], b"ttcf");
    assert!(ttc.len() <= tight_limit);

    for face_idx in [0u32, u32::from(num_fonts - 1)] {
        let face = FontRef::from_index(&ttc, face_idx).expect("shared TTC face must parse");
        let hmtx_bytes = face.table_data(Tag::new(b"hmtx")).expect("hmtx present");
        assert_eq!(hmtx_bytes.as_bytes().len(), hmtx_orig_len as usize);
        assert_eq!(u16::from_be_bytes([hmtx_bytes.as_bytes()[0], hmtx_bytes.as_bytes()[1]]), 600);
        assert_eq!(i16::from_be_bytes([hmtx_bytes.as_bytes()[4], hmtx_bytes.as_bytes()[5]]), 100);
        let mut pen = RecordPen::default();
        face.outline_glyphs()
            .get(GlyphId::new(1))
            .expect("triangle glyph present")
            .draw(DrawSettings::unhinted(Size::unscaled(), LocationRef::default()), &mut pen)
            .expect("shared triangle glyph must draw");
        assert!(!pen.0.is_empty());
    }

    // Reducing max_bytes by a single byte below the deduplicated output size must fail cleanly.
    let over_by_one = ttc.len() - 1;
    assert_eq!(
        decode_woff2_with_limit(&woff2, over_by_one),
        Err(Woff2Error::SizeLimitExceeded { limit: over_by_one }),
    );

    // 4 fonts with DISTINCT transformed glyf/loca entries (each ~6.5 KiB < 16 KiB individually,
    // ~26 KiB cumulatively) must fail cleanly before exceeding max_bytes = 16 KiB.
    let mut distinct_coll = Vec::new();
    distinct_coll.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    distinct_coll.push(4);
    for i in 0u8..4 {
        distinct_coll.push(4); // head(0), maxp(1), glyf(2+2i), loca(3+2i)
        distinct_coll.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        distinct_coll.extend_from_slice(&[0, 1, 2 + 2 * i, 3 + 2 * i]);
    }
    let distinct_woff2 = build_woff2(
        0x7474_6366,
        512,
        &[
            (1, None, head.len() as u32, None, &head),
            (4, None, maxp.len() as u32, None, &maxp),
            (10, None, 8192, Some(glyf.len() as u32), &glyf),
            (11, None, loca_orig_len, Some(0), &[]),
            (10, None, 8192, Some(glyf.len() as u32), &glyf),
            (11, None, loca_orig_len, Some(0), &[]),
            (10, None, 8192, Some(glyf.len() as u32), &glyf),
            (11, None, loca_orig_len, Some(0), &[]),
            (10, None, 8192, Some(glyf.len() as u32), &glyf),
            (11, None, loca_orig_len, Some(0), &[]),
        ],
        &distinct_coll,
        None,
    );
    assert_eq!(
        decode_woff2_with_limit(&distinct_woff2, 16 * 1024),
        Err(Woff2Error::SizeLimitExceeded { limit: 16 * 1024 }),
    );
}
