use std::borrow::Cow;

use super::color::{display_p3_to_srgb, rewrite_colors};
use super::imp::{
    MAX_SUB_SVG_BYTES, MAX_SUB_SVG_XML_DEPTH, MAX_SVG_BYTES, MAX_SVG_DEPTH, MAX_SVG_SIDE,
    svg_exceeds_depth, svg_options,
};
use super::{svg_rgba, svg_rgba_cover};
use crate::gzip;

const TINY_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="8" height="8" fill="#00ff00"/></svg>"##;

fn crc32(data: &[u8]) -> u32 {
    !data.iter().fold(!0u32, |c, &b| {
        (0..8).fold(c ^ u32::from(b), |c, _| (c >> 1) ^ (0xedb8_8320 & 0u32.wrapping_sub(c & 1)))
    })
}

/// Minimal LSB-first bit writer for constructing valid DEFLATE/gzip streams in unit tests.
struct BitWriter {
    out: Vec<u8>,
    buf: u64,
    len: u32,
}

impl BitWriter {
    fn new() -> Self {
        Self { out: Vec::new(), buf: 0, len: 0 }
    }
    fn write_bits(&mut self, val: u32, n: u32) {
        self.buf |= u64::from(val) << self.len;
        self.len += n;
        while self.len >= 8 {
            self.out.push((self.buf & 0xff) as u8);
            self.buf >>= 8;
            self.len -= 8;
        }
    }
    fn write_huff(&mut self, code: u32, n: u32) {
        for i in (0..n).rev() {
            self.write_bits((code >> i) & 1, 1);
        }
    }
    fn finish(mut self) -> Vec<u8> {
        if self.len > 0 {
            self.out.push((self.buf & 0xff) as u8);
        }
        self.out
    }
}

/// Builds a valid gzip stream using a fixed-Huffman DEFLATE block that inflates to `byte` repeated
/// `total` times (e.g. 65 MiB in ~40 KiB of compressed bytes).
fn gzip_bomb(byte: u8, total: usize) -> Vec<u8> {
    assert!(total >= 1);
    let mut bw = BitWriter::new();
    bw.write_bits(1, 1); // BFINAL = 1
    bw.write_bits(1, 2); // BTYPE = 1 (fixed Huffman)
    // Emit one literal byte (0..=143 use 8-bit code 0x30 + byte).
    assert!(byte <= 143);
    bw.write_huff(0x30 + u32::from(byte), 8);
    let mut rem = total - 1;
    // Repeat with symbol 285 (length 258, 8-bit code 0b1100_0101 = 0xc5), distance 1 (5-bit code 0).
    while rem >= 258 {
        bw.write_huff(0xc5, 8);
        bw.write_huff(0, 5);
        rem -= 258;
    }
    while rem > 0 {
        bw.write_huff(0x30 + u32::from(byte), 8);
        rem -= 1;
    }
    bw.write_huff(0, 7); // symbol 256 (end of block)
    let deflate = bw.finish();

    let mut gz = vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 0xff];
    gz.extend_from_slice(&deflate);
    // Trailer CRC32 and ISIZE (not even reached when capped below `total`, computed accurately anyway).
    let mut crc = !0u32;
    for _ in 0..total.min(1024) {
        crc = (0..8).fold(crc ^ u32::from(byte), |c, _| (c >> 1) ^ (0xedb8_8320 & 0u32.wrapping_sub(c & 1)));
    }
    gz.extend_from_slice(&(!crc).to_le_bytes());
    gz.extend_from_slice(&(total as u32).to_le_bytes());
    gz
}

/// Encodes `data` as a valid gzip stream using a fixed-Huffman DEFLATE block (ASCII literals).
fn gzip_fixed_ascii(data: &[u8]) -> Vec<u8> {
    let mut bw = BitWriter::new();
    bw.write_bits(1, 1);
    bw.write_bits(1, 2);
    for &b in data {
        assert!(b <= 143);
        bw.write_huff(0x30 + u32::from(b), 8);
    }
    bw.write_huff(0, 7);
    let mut gz = vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 0xff];
    gz.extend_from_slice(&bw.finish());
    gz.extend_from_slice(&crc32(data).to_le_bytes());
    gz.extend_from_slice(&(data.len() as u32).to_le_bytes());
    gz
}

/// Encodes `data` as a valid gzip stream using a dynamic-Huffman DEFLATE block.
fn gzip_dynamic_ascii(data: &[u8]) -> Vec<u8> {
    // 257 literal/end symbols: assign 8 bits to symbols 0..=127 and 256, and 1 unused 1-bit distance.
    // Even simpler: use 9-bit codes for 0..=256 (257 symbols -> 257/512 < 1? No, canonical tree is valid
    // when not oversubscribed, and 257 * 2^-9 = 257/512 < 1).
    let mut bw = BitWriter::new();
    bw.write_bits(1, 1); // BFINAL = 1
    bw.write_bits(2, 2); // BTYPE = 2 (dynamic)
    bw.write_bits(0, 5); // HLIT = 257
    bw.write_bits(0, 5); // HDIST = 1
    bw.write_bits(15, 4); // HCLEN = 19
    // Code-length alphabet: give symbols 0, 9, 17, 18 two-bit codes (2 bits each -> 4/4 = 1.0).
    // Order: [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15]
    let cl_lens = [0u32, 2, 2, 2, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    for &l in &cl_lens {
        bw.write_bits(l, 3);
    }
    // Canonical 2-bit codes sorted by symbol: 0 -> 00, 9 -> 01, 17 -> 10, 18 -> 11.
    // Emit 257 lengths of 9 (for literals 0..=255 and EOB 256), plus 1 length of 0 (dist 0).
    for _ in 0..257 {
        bw.write_huff(0b01, 2); // symbol 9
    }
    bw.write_huff(0b00, 2); // symbol 0 (distance 0 unused)
    // Canonical 9-bit codes for symbols 0..=256 are simply `sym` in 9 bits.
    for &b in data {
        bw.write_huff(u32::from(b), 9);
    }
    bw.write_huff(256, 9);
    let mut gz = vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 0xff];
    gz.extend_from_slice(&bw.finish());
    gz.extend_from_slice(&crc32(data).to_le_bytes());
    gz.extend_from_slice(&(data.len() as u32).to_le_bytes());
    gz
}

fn png_header(width: u32, height: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(24);
    out.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    out.extend_from_slice(&13u32.to_be_bytes());
    out.extend_from_slice(b"IHDR");
    out.extend_from_slice(&width.to_be_bytes());
    out.extend_from_slice(&height.to_be_bytes());
    out
}

fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(*chunk.get(1).unwrap_or(&0));
        let b2 = u32::from(*chunk.get(2).unwrap_or(&0));
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 { TABLE[((triple >> 6) & 0x3f) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[(triple & 0x3f) as usize] as char } else { '=' });
    }
    out
}

#[test]
fn svgz_decompresses_fixed_and_dynamic_streams_and_rejects_bombs_without_inflating_past_cap() {
    let fixed = gzip_fixed_ascii(TINY_SVG);
    assert_eq!(gzip::decompress(&fixed, MAX_SVG_BYTES).unwrap(), TINY_SVG);
    assert_eq!(svg_rgba(&fixed, 8).unwrap().0, 8);

    let dynamic = gzip_dynamic_ascii(TINY_SVG);
    assert_eq!(gzip::decompress(&dynamic, MAX_SVG_BYTES).unwrap(), TINY_SVG);
    assert_eq!(svg_rgba(&dynamic, 8).unwrap().0, 8);

    // Optional gzip header fields (FEXTRA, FNAME, FCOMMENT) and concatenated members decode cleanly.
    let mut with_hdr = vec![0x1f, 0x8b, 8, 0x04 | 0x08 | 0x10, 0, 0, 0, 0, 0, 0xff];
    with_hdr.extend_from_slice(&2u16.to_le_bytes()); // FEXTRA len
    with_hdr.extend_from_slice(b"ab");
    with_hdr.extend_from_slice(b"icon.svg\0"); // FNAME
    with_hdr.extend_from_slice(b"comment\0"); // FCOMMENT
    with_hdr.extend_from_slice(&fixed[10..]);
    assert_eq!(gzip::decompress(&with_hdr, MAX_SVG_BYTES).unwrap(), TINY_SVG);

    // 65 MiB gzip bomb compressed into ~420 KiB stops at the cap and fails immediately.
    let bomb = gzip_bomb(b' ', 65 << 20);
    assert!(bomb.len() < 1_000_000, "bomb stays compact: {} bytes", bomb.len());
    assert!(gzip::decompress(&bomb, 4096).is_err());
    let err = svg_rgba(&bomb, 16).unwrap_err();
    assert!(err.0.contains("too large"), "unexpected error: {err}");

    // Bad CRC is rejected.
    let mut bad_crc = fixed.clone();
    let last = bad_crc.len() - 5;
    bad_crc[last] ^= 0xff;
    assert!(gzip::decompress(&bad_crc, MAX_SVG_BYTES).is_err());
}

#[test]
fn svg_clamps_non_zero_raster_size_and_refuses_huge_patterns_and_embedded_rasters() {
    // Direct non-zero px past 4096 is clamped (e.g. a 20000w entry from ImageCache::url_set).
    let (w, h, rgba) = svg_rgba(TINY_SVG, 20_000).unwrap();
    assert_eq!((w, h), (MAX_SVG_SIDE, MAX_SVG_SIDE));
    assert_eq!(rgba.len(), (MAX_SVG_SIDE as usize) * (MAX_SVG_SIDE as usize) * 4);
    assert!(svg_rgba_cover(TINY_SVG, 20_000).is_err());

    // A 20,000 px pattern tile inside an 8x8 SVG is refused before resvg allocates a 1.6 GB pixmap.
    let huge_pattern = br##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8">
        <defs>
            <pattern id="p" width="20000" height="20000" patternUnits="userSpaceOnUse">
                <rect width="1" height="1" fill="#ff0000"/>
            </pattern>
        </defs>
        <rect width="8" height="8" fill="url(#p)"/>
    </svg>"##;
    assert!(svg_rgba(huge_pattern, 8).is_err(), "20,000 px pattern tile must be refused");

    // A tiny pattern scaled by patternTransform into a huge tile is also refused.
    let scaled_pattern = br##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8">
        <defs>
            <pattern id="p" width="10" height="10" patternUnits="userSpaceOnUse" patternTransform="scale(2000)">
                <rect width="1" height="1" fill="#ff0000"/>
            </pattern>
        </defs>
        <rect width="8" height="8" fill="url(#p)"/>
    </svg>"##;
    assert!(svg_rgba(scaled_pattern, 8).is_err(), "scaled huge pattern tile must be refused");

    // An ordinary small pattern still renders.
    let small_pattern = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16">
        <defs>
            <pattern id="p" width="4" height="4" patternUnits="userSpaceOnUse">
                <rect width="4" height="4" fill="#ff0000"/>
            </pattern>
        </defs>
        <rect width="16" height="16" fill="url(#p)"/>
    </svg>"##;
    assert_eq!(svg_rgba(small_pattern, 16).unwrap().0, 16);

    // Embedded data: PNG headers claiming 100,000 px or u32::MAX px are refused against MAX_SIDE/MAX_ALLOC.
    for (label, w, h) in [("100k", 100_000, 100_000), ("u32_max", u32::MAX, u32::MAX)] {
        let b64 = base64_encode(&png_header(w, h));
        let doc = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><image width="8" height="8" href="data:image/png;base64,{b64}"/></svg>"#
        );
        assert!(svg_rgba(doc.as_bytes(), 8).is_err(), "{label} embedded PNG must be refused");
    }

    // Valid small embedded PNG data: URL is accepted.
    let mut small_png = std::io::Cursor::new(Vec::new());
    image::RgbaImage::from_pixel(2, 2, image::Rgba([255, 0, 0, 255]))
        .write_to(&mut small_png, image::ImageFormat::Png)
        .unwrap();
    let b64 = base64_encode(&small_png.into_inner());
    let ok_doc = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><image width="8" height="8" href="data:image/png;base64,{b64}"/></svg>"#
    );
    assert!(svg_rgba(ok_doc.as_bytes(), 8).is_ok());
    #[cfg(feature = "svg-raster")]
    {
        let cover = svg_rgba_cover(ok_doc.as_bytes(), 8).unwrap();
        assert_eq!(pixel_at(&cover, 8, 4, 4), [255, 0, 0, 255]);
    }
}

#[test]
fn svg_refuses_use_fanout_and_deep_nesting_including_comments_and_entities() {
    // Run on a 2 MiB thread so a stack-overflow regression aborts rather than silently passing.
    std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(|| {
            // 1. 1,000-deep raw nesting.
            let deep = format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8">{}{}</svg>"#,
                "<g>".repeat(1_000),
                "</g>".repeat(1_000)
            );
            assert!(svg_exceeds_depth(&deep, MAX_SVG_DEPTH, MAX_SVG_BYTES));
            assert!(svg_rgba(deep.as_bytes(), 8).is_err());

            // 2. Comment-hidden close tags cannot fool the depth scan.
            let comment_trick = format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8">{}<!-- {} -->{}</svg>"#,
                "<g>".repeat(600),
                "</g>".repeat(600),
                "</g>".repeat(600)
            );
            assert!(svg_exceeds_depth(&comment_trick, MAX_SVG_DEPTH, MAX_SVG_BYTES));
            assert!(svg_rgba(comment_trick.as_bytes(), 8).is_err());

            // 3. Deep nesting hidden inside a reachable DTD entity is caught before roxmltree.
            let entity_deep = r#"<!DOCTYPE svg [
                    <!ENTITY g10 "<g><g><g><g><g><g><g><g><g><g>">
                    <!ENTITY g100 "&g10;&g10;&g10;&g10;&g10;&g10;&g10;&g10;&g10;&g10;">
                    <!ENTITY c10 "</g></g></g></g></g></g></g></g></g></g>">
                    <!ENTITY c100 "&c10;&c10;&c10;&c10;&c10;&c10;&c10;&c10;&c10;&c10;">
                ]>
                <svg xmlns="http://www.w3.org/2000/svg" width="8" height="8">
                    &g100;&g100;&g100;&g100;&g100;&g100;
                    <rect width="8" height="8"/>
                    &c100;&c100;&c100;&c100;&c100;&c100;
                </svg>"#;
            assert!(svg_exceeds_depth(entity_deep, MAX_SVG_DEPTH, MAX_SVG_BYTES));
            assert!(svg_rgba(entity_deep.as_bytes(), 8).is_err());

            // 4. An unreachable DTD entity with deep tags does not trigger false refusal.
            let unused_entity = format!(
                r##"<!DOCTYPE svg [<!ENTITY unused "{}">]>
                <svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="8" height="8" fill="#fff"/></svg>"##,
                "<g>".repeat(600)
            );
            assert!(!svg_exceeds_depth(&unused_entity, MAX_SVG_DEPTH, MAX_SVG_BYTES));
            assert!(svg_rgba(unused_entity.as_bytes(), 8).is_ok());

            // 5. <use> fan-out expanding to 222,222+ nodes is refused.
            let fanout = r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8">
                <defs>
                    <rect id="r0" width="1" height="1"/>
                    <g id="r1"><use href="#r0"/><use href="#r0"/><use href="#r0"/><use href="#r0"/><use href="#r0"/><use href="#r0"/><use href="#r0"/><use href="#r0"/><use href="#r0"/><use href="#r0"/></g>
                    <g id="r2"><use href="#r1"/><use href="#r1"/><use href="#r1"/><use href="#r1"/><use href="#r1"/><use href="#r1"/><use href="#r1"/><use href="#r1"/><use href="#r1"/><use href="#r1"/></g>
                    <g id="r3"><use href="#r2"/><use href="#r2"/><use href="#r2"/><use href="#r2"/><use href="#r2"/><use href="#r2"/><use href="#r2"/><use href="#r2"/><use href="#r2"/><use href="#r2"/></g>
                    <g id="r4"><use href="#r3"/><use href="#r3"/><use href="#r3"/><use href="#r3"/><use href="#r3"/><use href="#r3"/><use href="#r3"/><use href="#r3"/><use href="#r3"/><use href="#r3"/></g>
                    <g id="r5"><use href="#r4"/><use href="#r4"/><use href="#r4"/><use href="#r4"/><use href="#r4"/><use href="#r4"/><use href="#r4"/><use href="#r4"/><use href="#r4"/><use href="#r4"/></g>
                </defs>
                <use href="#r5"/><use href="#r5"/>
            </svg>"##;
            assert!(svg_rgba(fanout.as_bytes(), 8).is_err(), "<use> fan-out must be refused");

            // 6. Exponential 10-level <use> bomb (10^10 expanded nodes) is rejected before usvg expands it.
            let mut exp_use = String::from(r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><defs><rect id="u0" width="1" height="1"/>"##);
            for lvl in 1..=10 {
                exp_use.push_str(&format!(r##"<g id="u{lvl}">"##));
                for _ in 0..10 {
                    exp_use.push_str(&format!(r##"<use href="#u{}"/>"##, lvl - 1));
                }
                exp_use.push_str("</g>");
            }
            exp_use.push_str(r##"</defs><use href="#u10"/></svg>"##);
            assert!(svg_rgba(exp_use.as_bytes(), 8).is_err(), "exponential <use> bomb must be refused");

            // 7. Ordinary small <use> succeeds.
            let ok_use = r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8">
                <defs><rect id="r" width="8" height="8" fill="#ff0000"/></defs>
                <use href="#r"/>
            </svg>"##;
            assert!(svg_rgba(ok_use.as_bytes(), 8).is_ok());
        })
        .unwrap()
        .join()
        .unwrap();
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn svg_refuses_local_file_references_and_file_loader_rejects_non_regular_paths() {
    let dir = std::env::temp_dir().join(format!("rune-svg-local-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let secret = dir.join("secret.png");
    image::RgbaImage::from_pixel(8, 8, image::Rgba([255, 0, 0, 255])).save(&secret).unwrap();

    // Even when a valid local PNG exists on disk, an SVG <image href> cannot read or draw it.
    let doc = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><image width="8" height="8" href="{}"/></svg>"#,
        secret.display()
    );
    let (_, _, rgba) = svg_rgba(doc.as_bytes(), 8).unwrap();
    assert!(rgba.iter().all(|&b| b == 0), "local file href must never be drawn");

    // Non-regular paths (directories, and device paths on Windows) are refused by read_regular_file
    // without blocking or reading.
    let dir_err = crate::read_regular_file(&dir).unwrap_err();
    assert!(dir_err.0.contains("not a regular file"), "unexpected error: {dir_err}");
    #[cfg(windows)]
    {
        assert!(crate::read_regular_file(std::path::Path::new(r"\\.\NUL")).is_err());
    }
    assert!(crate::read_regular_file(&secret).is_ok(), "regular files still load");

    // ImageCache::url_set with a 20000w SVG source clamps its rasterized size to MAX_SVG_SIDE.
    let svg_file = dir.join("wide.svg");
    std::fs::write(&svg_file, TINY_SVG).unwrap();
    let cache = crate::ImageCache::new(std::sync::Arc::new(|| {}));
    let wide = cache.url_set(&[(svg_file.to_str().unwrap(), 20_000)], 500.0, 2.0);
    assert_eq!(wide.wait(), Ok([MAX_SVG_SIDE, MAX_SVG_SIDE]));

    std::fs::remove_dir_all(&dir).unwrap();
}

fn pixel_at(rgba: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
    let idx = ((y * w + x) * 4) as usize;
    [rgba[idx], rgba[idx + 1], rgba[idx + 2], rgba[idx + 3]]
}

#[test]
fn color_preprocessor_fast_path_conversion_and_syntax() {
    // Fast path: zero allocation when "color(" is absent.
    let plain = r##"<svg xmlns="http://www.w3.org/2000/svg"><rect fill="#112233"/></svg>"##;
    assert!(matches!(rewrite_colors(plain), Cow::Borrowed(_)));

    // Text mentioning display-p3 without a valid color() call also borrows without allocating.
    let mention = r#"<svg xmlns="http://www.w3.org/2000/svg"><text>display-p3</text></svg>"#;
    assert!(matches!(rewrite_colors(mention), Cow::Borrowed(_)));

    // Exact CSS Color 4 matrix + transfer function checks.
    assert_eq!(display_p3_to_srgb(0.0, 0.0, 0.0), (0, 0, 0));
    assert_eq!(display_p3_to_srgb(1.0, 1.0, 1.0), (255, 255, 255));
    // Pure P3 red clamps to sRGB red; neutral mid-gray stays neutral.
    assert_eq!(display_p3_to_srgb(1.0, 0.0, 0.0), (255, 0, 0));
    assert_eq!(display_p3_to_srgb(0.5, 0.5, 0.5), (128, 128, 128));

    // Floats, percentages, optional alpha (float & %), whitespace, case-insensitivity, and `none`.
    assert_eq!(
        rewrite_colors(r#"fill="color(display-p3 0.075 0.063 0.063 / 1)""#).as_ref(),
        r#"fill="rgb(20,16,16)""#
    );
    assert_eq!(
        rewrite_colors(r#"stop-color="color(display-p3 0 0.02615 0.10459 / 1)""#).as_ref(),
        r#"stop-color="rgb(0,7,28)""#
    );
    assert_eq!(
        rewrite_colors("COLOR(  Display-P3	50%
50% 50% / 50% )").as_ref(),
        "rgba(128,128,128,0.5)"
    );
    assert_eq!(
        rewrite_colors("color(display-p3 none 100% 0%/0.25)").as_ref(),
        "rgba(0,255,0,0.25)"
    );

    assert_eq!(
        rewrite_colors("COLOR(sRGB 20% .5 1.5 / 75%) color(display-p3 none 0 0)"),
        "rgba(51,128,255,0.75) rgb(0,0,0)"
    );

    // Non-matching prefixes and malformed expressions stay untouched.
    let untouched = "my-color(display-p3 1 0 0) color(srgb-linear 1 0 0) color(srgb 1 0) color(display-p3 1 0) color(display-p3 NaN 0 0)";
    assert!(matches!(rewrite_colors(untouched), Cow::Borrowed(s) if s == untouched));

    // Semi-transparent Display-P3 on fill, stroke, and stop-color renders with alpha intact.
    let alpha_svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16">
        <defs>
            <linearGradient id="g" x1="0" y1="0" x2="1" y2="0">
                <stop offset="0%" stop-color="color(display-p3 0 0.5 1 / 0.5)"/>
                <stop offset="100%" stop-color="color(display-p3 0 0.5 1 / 50%)"/>
            </linearGradient>
        </defs>
        <rect width="16" height="16" fill="url(#g)"/>
    </svg>"#;
    let (w, h, rgba) = svg_rgba(alpha_svg, 16).unwrap();
    assert_eq!((w, h), (16, 16));
    let px = pixel_at(&rgba, w, 8, 8);
    let (er, eg, eb) = display_p3_to_srgb(0.0, 0.5, 1.0);
    assert!(px[3] >= 120 && px[3] <= 136, "expected ~50% alpha, got {px:?}");
    assert!(px[0].abs_diff(er) <= 2 && px[1].abs_diff(eg) <= 2 && px[2].abs_diff(eb) <= 2, "got {px:?}, expected ({er},{eg},{eb})");
}

#[test]
fn svg_cover_renders_srgb_stops_and_translucent_fill() {
    let doc = br##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8">
        <linearGradient id="g"><stop stop-color="color(srgb .2 .4 .6 / 1)"/></linearGradient>
        <rect width="4" height="8" fill="url(#g)"/>
        <rect x="4" width="4" height="8" fill="color(srgb 1 0 0 / 50%)"/>
    </svg>"##;
    let cover = svg_rgba_cover(doc, 8).unwrap();
    assert_eq!(pixel_at(&cover, 8, 1, 4), [51, 102, 153, 255]);
    assert_eq!(pixel_at(&cover, 8, 6, 4), [255, 0, 0, 128]);
}

#[test]
fn svg_icon_composer_gradient_p3_and_nested_svg_mark() {
    let mark_svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16">
        <rect x="4" y="4" width="8" height="8" fill="#ffffff"/>
    </svg>"##;
    let mark_b64 = base64_encode(mark_svg);

    let icon_svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32" viewBox="0 0 32 32">
            <defs>
                <linearGradient id="bg" x1="0" y1="0" x2="0" y2="1">
                    <stop offset="0%" stop-color="color(display-p3 0 0.02615 0.10459 / 1)"/>
                    <stop offset="100%" stop-color="color(display-p3 0.05 0.18 0.45 / 1)"/>
                </linearGradient>
            </defs>
            <rect width="32" height="32" fill="url(#bg)"/>
            <image x="0" y="0" width="32" height="32" href="data:image/svg+xml;base64,{mark_b64}"/>
        </svg>"#
    );

    let (w, h, rgba) = svg_rgba(icon_svg.as_bytes(), 32).unwrap();
    assert_eq!((w, h), (32, 32));

    // Top-left corner sits on the deep Display-P3 blue gradient stop (not black!).
    let top_corner = pixel_at(&rgba, w, 1, 1);
    assert_eq!(top_corner[3], 255);
    assert!(top_corner[2] >= 25, "expected non-black P3 navy blue at top corner, got {top_corner:?}");

    // Bottom-left corner sits on the brighter Display-P3 blue gradient stop.
    let bottom_corner = pixel_at(&rgba, w, 1, 30);
    assert_eq!(bottom_corner[3], 255);
    assert!(bottom_corner[2] > 100 && bottom_corner[1] > 35, "expected bright P3 blue at bottom corner, got {bottom_corner:?}");

    // Center pixel hits the nested SVG white foreground mark.
    let center = pixel_at(&rgba, w, 16, 16);
    assert_eq!(center, [255, 255, 255, 255], "nested SVG foreground mark must render crisp white in center");
}

#[test]
fn svg_icon_composer_solid_p3_and_nested_p3_xlink_mark() {
    // Nested SVG mark itself uses color(display-p3 ...) and is referenced via xlink:href.
    let mark_svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16">
        <rect x="4" y="4" width="8" height="8" fill="color(display-p3 0.9 0.85 0.2 / 1)"/>
    </svg>"#;
    let mark_b64 = base64_encode(mark_svg);

    let icon_svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="32" height="32" viewBox="0 0 32 32">
            <rect width="32" height="32" fill="color(display-p3 0.075 0.063 0.063 / 1)"/>
            <image x="0" y="0" width="32" height="32" xlink:href="data:image/svg+xml;base64,{mark_b64}"/>
        </svg>"#
    );

    let (w, h, rgba) = svg_rgba(icon_svg.as_bytes(), 32).unwrap();
    assert_eq!((w, h), (32, 32));

    let (bg_r, bg_g, bg_b) = display_p3_to_srgb(0.075, 0.063, 0.063);
    assert_eq!(pixel_at(&rgba, w, 1, 1), [bg_r, bg_g, bg_b, 255]);

    let (fg_r, fg_g, fg_b) = display_p3_to_srgb(0.9, 0.85, 0.2);
    assert_eq!(pixel_at(&rgba, w, 16, 16), [fg_r, fg_g, fg_b, 255]);
}

#[test]
fn svg_nested_recursion_cap_size_cap_and_external_href_blocking() {
    // Build a 4-level chain: root (0) -> lvl1 (1, blue) -> lvl2 (2, green) -> lvl3 (3, white).
    // MAX_SUB_SVG_DEPTH is 2, so lvl1 and lvl2 draw while lvl3 is cleanly skipped without error or stack overflow.
    let lvl3 = r##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32">
        <rect x="12" y="12" width="8" height="8" fill="#ffffff"/>
    </svg>"##;
    let lvl2 = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32">
            <rect x="8" y="8" width="16" height="16" fill="#00ff00"/>
            <image width="32" height="32" href="data:image/svg+xml;base64,{}"/>
        </svg>"##,
        base64_encode(lvl3.as_bytes())
    );
    let lvl1 = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32">
            <rect x="4" y="4" width="24" height="24" fill="#0000ff"/>
            <image width="32" height="32" href="data:image/svg+xml;base64,{}"/>
        </svg>"##,
        base64_encode(lvl2.as_bytes())
    );
    let root = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32">
            <rect width="32" height="32" fill="#ff0000"/>
            <image width="32" height="32" href="data:image/svg+xml;base64,{}"/>
        </svg>"##,
        base64_encode(lvl1.as_bytes())
    );

    let (w, h, rgba) = svg_rgba(root.as_bytes(), 32).unwrap();
    assert_eq!((w, h), (32, 32));
    assert_eq!(pixel_at(&rgba, w, 1, 1), [255, 0, 0, 255], "depth 0 (root) red");
    assert_eq!(pixel_at(&rgba, w, 6, 6), [0, 0, 255, 255], "depth 1 nested blue");
    assert_eq!(pixel_at(&rgba, w, 10, 10), [0, 255, 0, 255], "depth 2 nested green");
    assert_eq!(pixel_at(&rgba, w, 16, 16), [0, 255, 0, 255], "depth 3 must be capped (not white)");

    // External file:// and https:// hrefs remain refused at both root and nested depths.
    let nested_ext = r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16">
        <image width="16" height="16" href="file:///etc/passwd"/>
        <image width="16" height="16" href="https://example.com/evil.svg"/>
    </svg>"#;
    let ext_root = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16">
            <image width="16" height="16" href="file:///etc/hosts"/>
            <image width="16" height="16" href="https://example.com/icon.png"/>
            <image width="16" height="16" href="data:image/svg+xml;base64,{}"/>
        </svg>"#,
        base64_encode(nested_ext.as_bytes())
    );
    let (_, _, ext_rgba) = svg_rgba(ext_root.as_bytes(), 16).unwrap();
    assert!(ext_rgba.iter().all(|&b| b == 0), "external hrefs must never draw at any depth");

    // text/plain SVG fall-through remains refused.
    let plain_svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8">
            <image width="8" height="8" href="data:text/plain;base64,{}"/>
        </svg>"#,
        base64_encode(TINY_SVG)
    );
    let (_, _, plain_rgba) = svg_rgba(plain_svg.as_bytes(), 8).unwrap();
    assert!(plain_rgba.iter().all(|&b| b == 0), "text/plain SVG data URL must remain refused");

    // Oversized nested data:image/svg+xml (> MAX_SUB_SVG_BYTES) is rejected.
    let big_sub = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><!-- {} --></svg>"#,
        "a".repeat(MAX_SUB_SVG_BYTES + 64)
    );
    let big_root = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8">
            <image width="8" height="8" href="data:image/svg+xml;base64,{}"/>
        </svg>"#,
        base64_encode(big_sub.as_bytes())
    );
    assert!(svg_rgba(big_root.as_bytes(), 8).is_err(), "oversized nested SVG must be rejected");
}

#[test]
fn svg_refuses_entity_names_too_long_for_the_expansion_scan() {
    // The scan resolves `&name;` up to a 256-byte name; a longer name expanded inside roxmltree
    // would never be counted against MAX_SVG_BYTES, so an amplification bomb could hide behind it.
    let long = "e".repeat(300);
    let value = "x".repeat(32 * 1024);
    let refs = MAX_SVG_BYTES / value.len() + 1;
    let bomb = format!(
        r#"<!DOCTYPE svg [<!ENTITY {long} "{value}">]>
        <svg xmlns="http://www.w3.org/2000/svg" width="8" height="8">{}</svg>"#,
        format!("&{long};").repeat(refs)
    );
    assert!(svg_exceeds_depth(&bomb, MAX_SVG_DEPTH, MAX_SVG_BYTES), "a 300-byte entity name must be refused");
    assert!(svg_rgba(bomb.as_bytes(), 8).is_err(), "{refs} references would expand past MAX_SVG_BYTES");

    // Names within the bound still resolve, and an unreferenced one still costs nothing.
    let short = "e".repeat(200);
    let ok = format!(
        r##"<!DOCTYPE svg [<!ENTITY {short} "ok">]>
        <svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="8" height="8" fill="#fff"/></svg>"##
    );
    assert!(!svg_exceeds_depth(&ok, MAX_SVG_DEPTH, MAX_SVG_BYTES));
    let ok = format!(
        r##"<!DOCTYPE svg [<!ENTITY {short} "x"><!ENTITY unused "<g><g>">]>
        <svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="8" height="8" fill="#fff"/>&#160;</svg>"##
    );
    assert!(!svg_exceeds_depth(&ok, MAX_SVG_DEPTH, MAX_SVG_BYTES), "numeric character references stay valid");
    assert!(svg_rgba(ok.as_bytes(), 8).is_ok());
}

#[test]
fn svg_extreme_layer_bbox_is_refused_instead_of_overflowing_i32() {
    // A path at f32's coordinate extremes puts its layer bounds far outside i32.
    let extreme_path = r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8">
        <g opacity="0.5"><path d="M-1e30 0 L-1e30 1e20"/></g>
        <rect width="8" height="8" fill="#0f0"/>
    </svg>"##;
    let (_, _, rgba) = svg_rgba(extreme_path.as_bytes(), 8).expect("an f32-extreme path must not overflow");
    assert_eq!(pixel_at(&rgba, 8, 4, 4), [0, 255, 0, 255], "the off-canvas path draws nothing");
    // A 4096px child keeps a non-zero width at 3e9, where f32's 256-step would collapse an
    // 8px rect to an empty layer before its position is ever rounded to i32.
    for transform in ["translate(-3000000000,0)", "translate(0,-3000000000)", "translate(3000000000,3000000000)"] {
        let svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8">
                <g opacity="0.5" transform="{transform}"><rect width="4096" height="4096" fill="#f00"/></g>
                <rect width="8" height="8" fill="#0f0"/>
            </svg>"##
        );
        assert!(svg_rgba(svg.as_bytes(), 8).is_err(), "{transform} layer bounds are out of i32 range");

        // A filter takes the `NonZeroRect::to_int_rect` path instead (no 2px pad), which only
        // overflows near `i32::MAX`; a negative extreme there is representable and simply draws
        // nothing.
        let filtered = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8">
                <filter id="f"><feGaussianBlur stdDeviation="1"/></filter>
                <g filter="url(#f)" transform="{transform}"><rect width="4096" height="4096" fill="#f00"/></g>
                <rect width="8" height="8" fill="#0f0"/>
            </svg>"##
        );
        let rendered = svg_rgba(filtered.as_bytes(), 8);
        if transform.starts_with("translate(3000000000") {
            assert!(rendered.is_err(), "{transform} filtered layer bounds overflow i32");
        } else {
            let (_, _, rgba) = rendered.unwrap_or_else(|e| panic!("{transform}: {e}"));
            assert_eq!(pixel_at(&rgba, 8, 4, 4), [0, 255, 0, 255], "{transform} filtered group draws off canvas");
        }
    }

    // Far off canvas but still representable: drawn as nothing, not refused.
    let ok = r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8">
            <g opacity="0.5" transform="translate(-2000000000,0)"><rect width="4096" height="4096" fill="#f00"/></g>
            <rect width="8" height="8" fill="#0f0"/>
        </svg>"##;
    let (_, _, rgba) = svg_rgba(ok.as_bytes(), 8).unwrap();
    assert_eq!(pixel_at(&rgba, 8, 4, 4), [0, 255, 0, 255], "an off-canvas layer draws nothing");
}

#[test]
fn svg_refuses_parameter_entity_and_attribute_expansion_and_sub_svg_entity_bombs() {
    // Neighbouring valid cases: unused parameter entity and small/numeric attribute refs succeed.
    let ok_attr = format!(
        r##"<!DOCTYPE svg [
            <!ENTITY % unused "{}">
            <!ENTITY label "icon">
        ]>
        <svg xmlns="http://www.w3.org/2000/svg" width="8" height="8" data-label="&label; &amp; &#160;">
            <rect width="8" height="8" fill="#00ff00"/>
        </svg>"##,
        "<g>".repeat(600)
    );
    assert!(svg_rgba(ok_attr.as_bytes(), 8).is_ok(), "unused % entity and small attr refs stay valid");

    // (a1) Parameter-entity (`<!ENTITY % deep ...>`) nested <g> depth bomb in root and sub-SVG.
    // Run 25,000-deep `<!ENTITY % deep ...>` on a 2 MiB stack thread so entering roxmltree
    // recursion would overflow the stack instead of merely failing post-parse.
    std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(|| {
            let param_root_deep = format!(
                r#"<!DOCTYPE svg [<!ENTITY % deep "{}{}">]>
                <svg xmlns="http://www.w3.org/2000/svg" width="8" height="8">&deep;</svg>"#,
                "<g>".repeat(25_000),
                "</g>".repeat(25_000)
            );
            assert!(
                svg_exceeds_depth(&param_root_deep, MAX_SVG_DEPTH, MAX_SVG_BYTES),
                "<!ENTITY % deep> depth bomb must be caught by svg_exceeds_depth before roxmltree"
            );
            assert!(svg_rgba(param_root_deep.as_bytes(), 8).is_err());
        })
        .unwrap()
        .join()
        .unwrap();
    let param_sub_deep = format!(
        r#"<!DOCTYPE svg [<!ENTITY % deep "{}{}">]>
        <svg xmlns="http://www.w3.org/2000/svg" width="8" height="8">&deep;</svg>"#,
        "<g>".repeat(200),
        "</g>".repeat(200)
    );
    let param_sub_root = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8">
            <image width="8" height="8" href="data:image/svg+xml;base64,{}"/>
        </svg>"#,
        base64_encode(param_sub_deep.as_bytes())
    );
    assert!(svg_rgba(param_sub_root.as_bytes(), 8).is_err(), "sub-SVG % entity >128 depth must be refused");

    // (a2) Parameter-entity (`<!ENTITY % ...>`) byte-expansion bomb (> MAX_SVG_BYTES).
    let chunk = "x".repeat(32 * 1024);
    let refs_1m = "&a;".repeat(32); // 1 MiB
    let refs_33m = "&b;".repeat(33); // 33 MiB > MAX_SVG_BYTES (32 MiB)
    let param_bomb = format!(
        r#"<!DOCTYPE svg [
            <!ENTITY % a "{chunk}">
            <!ENTITY % b "{refs_1m}">
        ]>
        <svg xmlns="http://www.w3.org/2000/svg" width="8" height="8">{refs_33m}</svg>"#
    );
    assert!(svg_rgba(param_bomb.as_bytes(), 8).is_err(), "parameter-entity expansion >32 MiB must be refused");

    // (b) Quoted start-tag attribute `&entity;` expansion bomb (> MAX_SVG_BYTES) and >256-byte name.
    let attr_bomb = format!(
        r#"<!DOCTYPE svg [
            <!ENTITY a "{chunk}">
            <!ENTITY b "{refs_1m}">
        ]>
        <svg xmlns="http://www.w3.org/2000/svg" width="8" height="8" data-x="{refs_33m}"/>"#
    );
    assert!(svg_rgba(attr_bomb.as_bytes(), 8).is_err(), "attribute &entity; expansion >32 MiB must be refused");

    let long = "e".repeat(300);
    let long_refs = format!("&{long};").repeat(MAX_SVG_BYTES / chunk.len() + 1);
    let long_attr_bomb = format!(
        r#"<!DOCTYPE svg [<!ENTITY {long} "{chunk}">]>
        <svg xmlns="http://www.w3.org/2000/svg" width="8" height="8" data-x="{long_refs}"/>"#
    );
    assert!(svg_rgba(long_attr_bomb.as_bytes(), 8).is_err(), ">256-byte entity name in attribute must be refused");

    // (c) Nested `data:image/svg+xml` sub-SVG entity expansion > MAX_SUB_SVG_BYTES (256 KiB).
    let sub_refs = "&a;".repeat(10); // 320 KiB > MAX_SUB_SVG_BYTES (256 KiB), < MAX_SVG_BYTES
    for sub_svg in [
        format!(
            r#"<!DOCTYPE svg [<!ENTITY a "{chunk}">]>
            <svg xmlns="http://www.w3.org/2000/svg" width="8" height="8">{sub_refs}</svg>"#
        ),
        format!(
            r#"<!DOCTYPE svg [<!ENTITY a "{chunk}">]>
            <svg xmlns="http://www.w3.org/2000/svg" width="8" height="8" data-x="{sub_refs}"/>"#
        ),
    ] {
        assert!(sub_svg.len() < MAX_SUB_SVG_BYTES, "raw sub-SVG fits under 256 KiB");
        let root = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8">
                <image width="8" height="8" href="data:image/svg+xml;base64,{}"/>
            </svg>"#,
            base64_encode(sub_svg.as_bytes())
        );
        assert!(
            svg_rgba(root.as_bytes(), 8).is_err(),
            "sub-SVG entity expansion past MAX_SUB_SVG_BYTES must be refused"
        );
    }
}

#[test]
fn svg_handles_three_node_reference_cycles_and_looping_xlink_href_without_overflow() {
    // Run on a 2 MiB stack thread so any cycle-detection regression aborts instead of passing.
    std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(|| {
            let cases: &[(&str, &str)] = &[
                (
                    "3-node clipPath cycle",
                    r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16">
                        <defs>
                            <clipPath id="c1" clip-path="url(#c2)"><rect width="16" height="16"/></clipPath>
                            <clipPath id="c2" clip-path="url(#c3)"><rect width="16" height="16"/></clipPath>
                            <clipPath id="c3" clip-path="url(#c1)"><rect width="16" height="16"/></clipPath>
                        </defs>
                        <rect width="16" height="16" fill="#00ff00"/>
                        <rect width="16" height="16" fill="#ff0000" clip-path="url(#c1)"/>
                    </svg>"##,
                ),
                (
                    "3-node mask cycle",
                    r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16">
                        <defs>
                            <mask id="m1" mask="url(#m2)"><rect width="16" height="16" fill="#fff"/></mask>
                            <mask id="m2" mask="url(#m3)"><rect width="16" height="16" fill="#fff"/></mask>
                            <mask id="m3" mask="url(#m1)"><rect width="16" height="16" fill="#fff"/></mask>
                        </defs>
                        <rect width="16" height="16" fill="#00ff00"/>
                        <rect width="16" height="16" fill="#ff0000" mask="url(#m1)"/>
                    </svg>"##,
                ),
                (
                    "3-node pattern cycle",
                    r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16">
                        <defs>
                            <pattern id="p1" width="4" height="4" patternUnits="userSpaceOnUse"><rect width="4" height="4" fill="url(#p2)"/></pattern>
                            <pattern id="p2" width="4" height="4" patternUnits="userSpaceOnUse"><rect width="4" height="4" fill="url(#p3)"/></pattern>
                            <pattern id="p3" width="4" height="4" patternUnits="userSpaceOnUse"><rect width="4" height="4" fill="url(#p1)"/></pattern>
                        </defs>
                        <rect width="16" height="16" fill="#00ff00"/>
                        <rect width="16" height="16" fill="url(#p1)"/>
                    </svg>"##,
                ),
                (
                    "3-node marker cycle",
                    r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16">
                        <defs>
                            <marker id="mk1"><path d="M0 0 L4 4" marker-end="url(#mk2)"/></marker>
                            <marker id="mk2"><path d="M0 0 L4 4" marker-end="url(#mk3)"/></marker>
                            <marker id="mk3"><path d="M0 0 L4 4" marker-end="url(#mk1)"/></marker>
                        </defs>
                        <rect width="16" height="16" fill="#00ff00"/>
                        <path d="M2 2 L14 14" stroke="#ff0000" marker-end="url(#mk1)"/>
                    </svg>"##,
                ),
                (
                    "3-node filter feImage cycle",
                    r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="16" height="16">
                        <defs>
                            <filter id="f1"><feImage xlink:href="#g2"/></filter>
                            <filter id="f2"><feImage xlink:href="#g3"/></filter>
                            <filter id="f3"><feImage xlink:href="#g1"/></filter>
                            <g id="g1" filter="url(#f1)"><rect width="8" height="8" fill="#ff0000"/></g>
                            <g id="g2" filter="url(#f2)"><rect width="8" height="8" fill="#ff0000"/></g>
                            <g id="g3" filter="url(#f3)"><rect width="8" height="8" fill="#ff0000"/></g>
                        </defs>
                        <rect width="16" height="16" fill="#00ff00"/>
                        <rect width="16" height="16" fill="#ff0000" filter="url(#f1)"/>
                    </svg>"##,
                ),
                (
                    "looping linearGradient xlink:href chain",
                    r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="16" height="16">
                        <defs>
                            <linearGradient id="lg1" xlink:href="#lg2"/>
                            <linearGradient id="lg2" xlink:href="#lg3"/>
                            <linearGradient id="lg3" xlink:href="#lg1"/>
                        </defs>
                        <rect width="16" height="16" fill="#00ff00"/>
                        <rect width="16" height="16" fill="url(#lg1)"/>
                    </svg>"##,
                ),
                (
                    "looping pattern xlink:href chain",
                    r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="16" height="16">
                        <defs>
                            <pattern id="px1" xlink:href="#px2"/>
                            <pattern id="px2" xlink:href="#px3"/>
                            <pattern id="px3" xlink:href="#px1"/>
                        </defs>
                        <rect width="16" height="16" fill="#00ff00"/>
                        <rect width="16" height="16" fill="url(#px1)"/>
                    </svg>"##,
                ),
                (
                    "looping use xlink:href chain",
                    r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="16" height="16">
                        <defs>
                            <g id="u1"><use xlink:href="#u2"/></g>
                            <g id="u2"><use xlink:href="#u3"/></g>
                            <g id="u3"><use xlink:href="#u1"/></g>
                        </defs>
                        <rect width="16" height="16" fill="#00ff00"/>
                        <use xlink:href="#u1"/>
                    </svg>"##,
                ),
            ];

            for &(name, svg) in cases {
                let res = svg_rgba(svg.as_bytes(), 16);
                match res {
                    Ok((w, h, rgba)) => {
                        assert_eq!((w, h), (16, 16), "{name}: unexpected raster size");
                        assert_eq!(rgba.len(), 16 * 16 * 4, "{name}: unexpected buffer len");
                    }
                    Err(err) => {
                        assert!(!err.0.is_empty(), "{name}: error should explain failure");
                    }
                }
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn svg_wires_max_xml_depth_to_usvg_options_and_sub_svg_use_budget() {
    use std::sync::atomic::AtomicUsize;
    use std::sync::{Arc, OnceLock};

    let root_opts = svg_options(Arc::new(OnceLock::new()), 0, Arc::new(AtomicUsize::new(0)), MAX_SVG_DEPTH);
    let sub_opts = svg_options(Arc::new(OnceLock::new()), 1, Arc::new(AtomicUsize::new(0)), MAX_SUB_SVG_XML_DEPTH);
    assert_eq!(root_opts.max_depth, MAX_SVG_DEPTH as u32);
    assert_eq!(sub_opts.max_depth, MAX_SUB_SVG_XML_DEPTH as u32);

    let make_use_chain = |len: usize| -> String {
        let mut s = String::from(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><defs><rect id="c0" width="8" height="8" fill="#00ff00"/>"##,
        );
        for i in 1..=len {
            s.push_str(&format!(r##"<g id="c{i}"><use href="#c{}"/></g>"##, i - 1));
        }
        s.push_str(&format!(r##"</defs><use href="#c{len}"/></svg>"##));
        s
    };

    // Depth 140 fits within root MAX_SVG_DEPTH (512) but exceeds MAX_SUB_SVG_XML_DEPTH (128).
    let chain_140 = make_use_chain(70); // each step adds <g> + <use> = 2 elements -> depth ~142
    assert!(!svg_exceeds_depth(&chain_140, MAX_SUB_SVG_XML_DEPTH, MAX_SUB_SVG_BYTES));
    assert!(svg_rgba(chain_140.as_bytes(), 8).is_ok(), "depth ~142 <use> chain stays valid at root");

    let sub_too_deep = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8">
            <image width="8" height="8" href="data:image/svg+xml;base64,{}"/>
        </svg>"#,
        base64_encode(chain_140.as_bytes())
    );
    let err = svg_rgba(sub_too_deep.as_bytes(), 8).expect_err("sub-SVG <use> chain >128 must be refused");
    assert!(err.0.contains("128"), "expected sub-SVG depth cap error (128), got: {err}");

    // Bypassing check_xml_use_budget, usvg::Options::max_depth enforces the same 128 cap directly.
    let doc = resvg::usvg::roxmltree::Document::parse(&chain_140).unwrap();
    assert!(
        resvg::usvg::Tree::from_xmltree(&doc, &sub_opts).is_err(),
        "usvg::Options::max_depth must reject depth ~142 when set to 128"
    );

    // Shallow <use> chain inside a sub-SVG succeeds and renders green.
    let chain_ok = make_use_chain(10);
    let sub_ok = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8">
            <image width="8" height="8" href="data:image/svg+xml;base64,{}"/>
        </svg>"#,
        base64_encode(chain_ok.as_bytes())
    );
    let (_, _, rgba) = svg_rgba(sub_ok.as_bytes(), 8).expect("shallow sub-SVG <use> chain must succeed");
    assert_eq!(pixel_at(&rgba, 8, 4, 4), [0, 255, 0, 255]);
}
