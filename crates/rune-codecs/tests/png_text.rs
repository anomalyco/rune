//! Tests for bounded PNG `tEXt` metadata encoding.

use rune_codecs::png::{
    EncodeOptions, FilterStrategy, MAX_TEXT_BYTES, MAX_TEXT_ENTRIES, PNG_SIGNATURE,
    PixelDimensions, SrgbIntent, Unit, decode_rgb8, decode_rgba8, encode_rgb8,
    encode_rgb8_with_options, encode_rgba8, encode_rgba8_with_options,
};
use rune_codecs::{CodecError, DecodeLimits};

/// Independent bit-by-bit IEEE 802.3 CRC-32 (polynomial `0xEDB8_8320`) so tests do not rely on
/// the encoder's own CRC implementation.
fn crc32_ieee(kind: &[u8; 4], data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in kind.iter().chain(data.iter()) {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

struct ParsedPng<'a> {
    kinds: Vec<[u8; 4]>,
    text_raw: Vec<(&'a [u8], &'a [u8])>,
}

/// Independent PNG chunk walker that validates the signature, chunk framing, 31-bit lengths,
/// IEEE 802.3 CRCs, `IHDR`/`tEXt`/`IDAT`/`IEND` ordering, and `tEXt` NUL separation.
fn parse_png_chunks(bytes: &[u8]) -> ParsedPng<'_> {
    assert!(bytes.len() >= 8, "PNG shorter than signature");
    assert_eq!(&bytes[..8], &PNG_SIGNATURE, "bad PNG signature");

    let mut pos = 8;
    let mut kinds = Vec::new();
    let mut text_raw = Vec::new();
    let mut saw_idat = false;
    let mut saw_iend = false;

    while pos < bytes.len() {
        assert!(!saw_iend, "trailing bytes after IEND");
        assert!(pos + 12 <= bytes.len(), "truncated chunk header/trailer");
        let len_u32 = u32::from_be_bytes(bytes[pos..pos + 4].try_into().unwrap());
        assert!(len_u32 <= i32::MAX as u32, "chunk length exceeds 31-bit PNG limit");
        let kind: [u8; 4] = bytes[pos + 4..pos + 8].try_into().unwrap();
        assert!(kind.iter().all(u8::is_ascii_alphabetic), "non-ASCII chunk type {kind:?}");
        let len = len_u32 as usize;
        let data_start = pos + 8;
        let data_end = data_start + len;
        assert!(data_end + 4 <= bytes.len(), "truncated chunk payload");
        let data = &bytes[data_start..data_end];
        let stored_crc = u32::from_be_bytes(bytes[data_end..data_end + 4].try_into().unwrap());
        let actual_crc = crc32_ieee(&kind, data);
        assert_eq!(stored_crc, actual_crc, "CRC mismatch on chunk {:?}", core::str::from_utf8(&kind));

        if kinds.is_empty() {
            assert_eq!(&kind, b"IHDR", "first chunk must be IHDR");
        }
        match &kind {
            b"IDAT" => saw_idat = true,
            b"IEND" => {
                assert_eq!(len, 0, "IEND must be empty");
                saw_iend = true;
            }
            b"tEXt" => {
                assert!(!saw_idat, "tEXt must be emitted before IDAT");
                let sep = data.iter().position(|&b| b == 0).expect("tEXt missing NUL separator");
                let (kw, rest) = data.split_at(sep);
                let val = &rest[1..];
                assert!(!val.contains(&0), "tEXt value contains embedded NUL");
                text_raw.push((kw, val));
            }
            _ => {}
        }
        kinds.push(kind);
        pos = data_end + 4;
    }

    assert!(saw_idat, "missing IDAT");
    assert!(saw_iend, "missing IEND");
    ParsedPng { kinds, text_raw }
}

fn decode_latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| b as char).collect()
}

fn sample_pixels(len: usize) -> Vec<u8> {
    (0..len).map(|i| ((i * 37 + 13) & 0xFF) as u8).collect()
}

#[test]
fn empty_text_preserves_exact_output() {
    let rgb = sample_pixels(5 * 3 * 3);
    let rgba = sample_pixels(5 * 3 * 4);
    let opts = EncodeOptions { text: &[], ..EncodeOptions::default() };

    assert_eq!(encode_rgb8_with_options(5, 3, &rgb, &opts).unwrap(), encode_rgb8(5, 3, &rgb).unwrap());
    assert_eq!(
        encode_rgba8_with_options(5, 3, &rgba, &opts).unwrap(),
        encode_rgba8(5, 3, &rgba).unwrap()
    );
}

#[test]
fn rgb8_and_rgba8_emit_thumbnail_text_chunks_before_idat() {
    let entries = [
        ("Thumb::URI", "file:///tmp/a%20b.png"),
        ("Thumb::MTime", "1700000000"),
        ("Software", "strata-rev-1"),
    ];
    let opts = EncodeOptions { text: &entries, ..EncodeOptions::default() };
    let limits = DecodeLimits::default();

    let rgb = sample_pixels(7 * 4 * 3);
    let rgb_png = encode_rgb8_with_options(7, 4, &rgb, &opts).unwrap();
    let rgb_parsed = parse_png_chunks(&rgb_png);
    let rgb_text: Vec<(String, String)> =
        rgb_parsed.text_raw.iter().map(|(k, v)| (decode_latin1(k), decode_latin1(v))).collect();
    assert_eq!(
        rgb_text,
        entries.iter().map(|(k, v)| ((*k).to_string(), (*v).to_string())).collect::<Vec<_>>()
    );
    assert_eq!(decode_rgb8(&rgb_png, limits).unwrap().pixels, rgb);

    let rgba = sample_pixels(7 * 4 * 4);
    let rgba_png = encode_rgba8_with_options(7, 4, &rgba, &opts).unwrap();
    let rgba_parsed = parse_png_chunks(&rgba_png);
    let rgba_text: Vec<(String, String)> =
        rgba_parsed.text_raw.iter().map(|(k, v)| (decode_latin1(k), decode_latin1(v))).collect();
    assert_eq!(
        rgba_text,
        entries.iter().map(|(k, v)| ((*k).to_string(), (*v).to_string())).collect::<Vec<_>>()
    );
    assert_eq!(decode_rgba8(&rgba_png, limits).unwrap().pixels, rgba);
}

#[test]
fn latin1_encoding_empty_values_duplicates_and_stored_idat_ordering() {
    let kw79_ascii = "k".repeat(79);
    let kw79_latin1 = "\u{00E9}".repeat(79);
    let entries = [
        ("Caf\u{00E9}", "na\u{00EF}ve\n\u{00A0}\u{00FF}"),
        ("Comment", ""),
        ("Comment", "second"),
        (kw79_ascii.as_str(), "ok"),
        (kw79_latin1.as_str(), "ok"),
    ];
    let opts = EncodeOptions {
        compression: 0,
        filter: FilterStrategy::None,
        srgb: Some(SrgbIntent::Perceptual),
        phys: Some(PixelDimensions { x_per_unit: 2835, y_per_unit: 2835, unit: Unit::Meter }),
        exif: Some(b"MM\x00*\x00\x00\x00\x08\x00\x00"),
        text: &entries,
        ..EncodeOptions::default()
    };
    let rgba = sample_pixels(3 * 2 * 4);
    let png = encode_rgba8_with_options(3, 2, &rgba, &opts).unwrap();
    let parsed = parse_png_chunks(&png);

    assert_eq!(
        parsed.kinds,
        vec![
            *b"IHDR", *b"sRGB", *b"pHYs", *b"eXIf", *b"tEXt", *b"tEXt", *b"tEXt", *b"tEXt",
            *b"tEXt", *b"IDAT", *b"IEND",
        ]
    );
    // Verify single-byte ISO/IEC 8859-1 encoding (not UTF-8).
    assert_eq!(parsed.text_raw[0], (&b"Caf\xE9"[..], &b"na\xEFve\n\xA0\xFF"[..]));
    assert_eq!(parsed.text_raw[1], (&b"Comment"[..], &b""[..]));
    assert_eq!(parsed.text_raw[2], (&b"Comment"[..], &b"second"[..]));
    assert_eq!(parsed.text_raw[3].0.len(), 79);
    assert_eq!(parsed.text_raw[4].0, vec![0xE9u8; 79].as_slice());
    assert_eq!(decode_rgba8(&png, DecodeLimits::default()).unwrap().pixels, rgba);
}

#[test]
fn rejects_invalid_keywords_and_values() {
    let kw80_ascii = "a".repeat(80);
    let kw80_latin1 = "\u{00E9}".repeat(80);
    let bad_keywords = [
        "",
        " ",
        " lead",
        "trail ",
        "two  spaces",
        "a\0b",
        "a\nb",
        "a\x1Fb",
        "a\x7Fb",
        "a\u{0085}b",
        "a\u{00A0}b",
        "a\u{0100}b",
        kw80_ascii.as_str(),
        kw80_latin1.as_str(),
    ];
    for kw in bad_keywords {
        let entries = [(kw, "value")];
        let opts = EncodeOptions { text: &entries, ..EncodeOptions::default() };
        assert_eq!(
            encode_rgb8_with_options(1, 1, &[1, 2, 3], &opts),
            Err(CodecError::InvalidEncodeOptions),
            "expected invalid keyword rejection for {kw:?}"
        );
        assert_eq!(
            encode_rgba8_with_options(1, 1, &[1, 2, 3, 4], &opts),
            Err(CodecError::InvalidEncodeOptions),
            "expected invalid keyword rejection for {kw:?}"
        );
    }

    let bad_values = ["\0", "a\0b", "\u{00E9}\0b", "\u{0100}", "\u{20AC}", "\u{1F600}"];
    for val in bad_values {
        let entries = [("Comment", val)];
        let opts = EncodeOptions { text: &entries, ..EncodeOptions::default() };
        assert_eq!(
            encode_rgb8_with_options(1, 1, &[1, 2, 3], &opts),
            Err(CodecError::InvalidEncodeOptions),
            "expected invalid value rejection for {val:?}"
        );
        assert_eq!(
            encode_rgba8_with_options(1, 1, &[1, 2, 3, 4], &opts),
            Err(CodecError::InvalidEncodeOptions),
            "expected invalid value rejection for {val:?}"
        );
    }
}

#[test]
fn enforces_entry_count_and_aggregate_byte_bounds() {
    // Entry count limit.
    let at_count = vec![("k", "v"); MAX_TEXT_ENTRIES];
    let ok = encode_rgba8_with_options(
        1,
        1,
        &[0, 0, 0, 255],
        &EncodeOptions { text: &at_count, ..EncodeOptions::default() },
    )
    .unwrap();
    assert_eq!(parse_png_chunks(&ok).text_raw.len(), MAX_TEXT_ENTRIES);

    let over_count = vec![("k", "v"); MAX_TEXT_ENTRIES + 1];
    assert_eq!(
        encode_rgba8_with_options(
            1,
            1,
            &[0, 0, 0, 255],
            &EncodeOptions { text: &over_count, ..EncodeOptions::default() },
        ),
        Err(CodecError::InvalidEncodeOptions)
    );

    // Single-entry aggregate byte limit: "k" (1) + NUL (1) + value.
    let exact_val = "x".repeat(MAX_TEXT_BYTES - 2);
    let exact_entries = [("k", exact_val.as_str())];
    let exact_png = encode_rgb8_with_options(
        1,
        1,
        &[9, 8, 7],
        &EncodeOptions { text: &exact_entries, ..EncodeOptions::default() },
    )
    .unwrap();
    let parsed = parse_png_chunks(&exact_png);
    assert_eq!(parsed.text_raw.len(), 1);
    assert_eq!(parsed.text_raw[0].1.len(), MAX_TEXT_BYTES - 2);
    assert_eq!(decode_rgb8(&exact_png, DecodeLimits::default()).unwrap().pixels, [9, 8, 7]);

    let over_val = "x".repeat(MAX_TEXT_BYTES - 1);
    let over_entries = [("k", over_val.as_str())];
    assert_eq!(
        encode_rgb8_with_options(
            1,
            1,
            &[9, 8, 7],
            &EncodeOptions { text: &over_entries, ..EncodeOptions::default() },
        ),
        Err(CodecError::InvalidEncodeOptions)
    );

    // Multi-entry aggregate byte limit (each entry counts keyword + NUL + value).
    let half = MAX_TEXT_BYTES / 2;
    let first = "a".repeat(half - 2);
    let second_ok = "b".repeat(MAX_TEXT_BYTES - half - 2);
    let second_over = "b".repeat(MAX_TEXT_BYTES - half - 1);
    let pair_ok = [("k", first.as_str()), ("m", second_ok.as_str())];
    let pair_over = [("k", first.as_str()), ("m", second_over.as_str())];
    assert!(
        encode_rgba8_with_options(
            1,
            1,
            &[1, 2, 3, 4],
            &EncodeOptions { text: &pair_ok, ..EncodeOptions::default() },
        )
        .is_ok()
    );
    assert_eq!(
        encode_rgba8_with_options(
            1,
            1,
            &[1, 2, 3, 4],
            &EncodeOptions { text: &pair_over, ..EncodeOptions::default() },
        ),
        Err(CodecError::InvalidEncodeOptions)
    );

    // Non-ASCII Latin-1 is bounded by encoded Latin-1 byte length, not UTF-8 byte length.
    let exact_latin1 = "\u{00E9}".repeat(MAX_TEXT_BYTES - 2);
    let over_latin1 = "\u{00E9}".repeat(MAX_TEXT_BYTES - 1);
    let l1_ok = [("k", exact_latin1.as_str())];
    let l1_over = [("k", over_latin1.as_str())];
    let l1_png = encode_rgba8_with_options(
        1,
        1,
        &[1, 2, 3, 4],
        &EncodeOptions { text: &l1_ok, ..EncodeOptions::default() },
    )
    .unwrap();
    assert_eq!(parse_png_chunks(&l1_png).text_raw[0].1.len(), MAX_TEXT_BYTES - 2);
    assert_eq!(
        encode_rgba8_with_options(
            1,
            1,
            &[1, 2, 3, 4],
            &EncodeOptions { text: &l1_over, ..EncodeOptions::default() },
        ),
        Err(CodecError::InvalidEncodeOptions)
    );
}
