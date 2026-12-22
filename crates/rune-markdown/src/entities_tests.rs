use alloc::string::String;
use core::str;

use super::{
    DecodedEntity, ENTITY_COUNT, ENTITY_VALS, MAX_ENTITY_NAME_LEN, NAME_BLOCK_COUNT,
    NAME_BLOCK_OFFSETS, NAME_BLOCK_SIZE, NAME_HEADERS, NAME_SUFFIXES, VAL_LEN_SHIFT,
    VAL_OFFSET_MASK, VAL_SPANS, block_first_name, decode_entity, decode_suffix_span, entry_value,
    lookup_named,
};

/// FNV-1a 64-bit digest of all 2,125 `(name, 0x00, value, 0x00)` pairs from the WHATWG table.
const EXPECTED_TABLE_FNV1A: u64 = 0xF4C5_6F45_A8F8_3E8F;
const FNV_OFFSET_BASIS: u64 = 0xCBF2_9CE4_8422_2325;
const FNV_PRIME: u64 = 0x0100_0000_01B3;

#[test]
fn front_coded_table_invariants_and_round_trip() {
    assert_eq!(ENTITY_COUNT, 2125);
    assert_eq!(NAME_BLOCK_SIZE, 32);
    assert_eq!(NAME_BLOCK_COUNT, 67);
    assert_eq!(NAME_HEADERS.len(), ENTITY_COUNT);
    assert_eq!(NAME_BLOCK_OFFSETS.len(), NAME_BLOCK_COUNT);
    assert_eq!(NAME_BLOCK_OFFSETS[0], 0);
    assert_eq!(VAL_SPANS.len(), ENTITY_COUNT);

    let mut buf = [0u8; MAX_ENTITY_NAME_LEN];
    let mut prev_buf = [0u8; MAX_ENTITY_NAME_LEN];
    let mut prev_len = 0usize;
    let mut has_prev = false;
    let mut max_len = 0usize;
    let mut pos = 0usize;
    let mut hash = FNV_OFFSET_BASIS;
    let mut wrapped = String::with_capacity(MAX_ENTITY_NAME_LEN + 2);

    for block in 0..NAME_BLOCK_COUNT {
        assert_eq!(
            usize::from(NAME_BLOCK_OFFSETS[block]),
            pos,
            "block {block} offset drifted from decoded cursor"
        );
        let start_idx = block * NAME_BLOCK_SIZE;
        let end_idx = (start_idx + NAME_BLOCK_SIZE).min(ENTITY_COUNT);
        for idx in start_idx..end_idx {
            let (shared, suffix_len, suffix_start) = decode_suffix_span(idx, pos);
            assert!(suffix_len >= 1, "empty suffix at index {idx}");
            let len = shared + suffix_len;
            assert!(
                len <= MAX_ENTITY_NAME_LEN,
                "entity length {len} exceeds buffer at index {idx}"
            );
            let suffix_end = suffix_start + suffix_len;
            assert!(
                suffix_end <= NAME_SUFFIXES.len(),
                "suffix span out of bounds at index {idx}"
            );
            if idx == start_idx {
                assert_eq!(shared, 0, "block {block} must restart with shared == 0");
            } else {
                assert!(
                    shared <= prev_len,
                    "shared prefix {shared} exceeds previous length {prev_len} at index {idx}"
                );
            }
            buf[shared..len].copy_from_slice(&NAME_SUFFIXES[suffix_start..suffix_end]);
            pos = suffix_end;

            let name = &buf[..len];
            if idx == start_idx {
                assert_eq!(block_first_name(block), name, "block {block} first mismatch");
            }
            assert!(name.is_ascii(), "non-ASCII entity name at index {idx}");
            assert!(
                name.iter().all(u8::is_ascii_alphanumeric),
                "non-alphanumeric entity name at index {idx}"
            );
            let name_str = str::from_utf8(name).expect("ASCII name is valid UTF-8");
            if has_prev {
                assert!(
                    &prev_buf[..prev_len] < name,
                    "entity table out of order at index {idx}"
                );
            }
            if idx == 0 {
                assert_eq!(name, b"AElig");
            } else if idx == ENTITY_COUNT - 1 {
                assert_eq!(name, b"zwnj");
            }

            let span = usize::from(VAL_SPANS[idx]);
            let off = span & VAL_OFFSET_MASK;
            let val_len = (span >> VAL_LEN_SHIFT) + 1;
            assert!(
                off + val_len <= ENTITY_VALS.len(),
                "value span out of bounds at index {idx}"
            );
            let val = entry_value(idx);
            assert!(!val.is_empty(), "empty entity value at index {idx}");
            assert_eq!(
                lookup_named(name),
                Some(val),
                "lookup mismatch for {name_str}"
            );

            wrapped.clear();
            wrapped.push('&');
            wrapped.push_str(name_str);
            wrapped.push(';');
            assert_eq!(
                decode_entity(&wrapped),
                Some((DecodedEntity::Str(val), wrapped.len())),
                "decode_entity mismatch for {wrapped}"
            );

            for &b in name {
                hash = (hash ^ u64::from(b)).wrapping_mul(FNV_PRIME);
            }
            hash = hash.wrapping_mul(FNV_PRIME);
            for &b in val.as_bytes() {
                hash = (hash ^ u64::from(b)).wrapping_mul(FNV_PRIME);
            }
            hash = hash.wrapping_mul(FNV_PRIME);

            prev_buf[..len].copy_from_slice(name);
            prev_len = len;
            has_prev = true;
            max_len = max_len.max(len);
        }
    }

    assert_eq!(pos, NAME_SUFFIXES.len(), "trailing bytes in NAME_SUFFIXES");
    assert_eq!(max_len, 31, "longest HTML5 entity name is 31 bytes");
    assert_eq!(hash, EXPECTED_TABLE_FNV1A, "entity table digest changed");
}

#[test]
fn named_entity_boundaries_and_negatives() {
    assert_eq!(block_first_name(0), b"AElig");
    assert_eq!(block_first_name(1), b"COPY");
    assert_eq!(block_first_name(3), b"DoubleLongLeftRightArrow");
    assert_eq!(block_first_name(10), b"NotGreaterGreater");
    assert_eq!(block_first_name(11), b"NotSucceedsSlantEqual");
    assert_eq!(block_first_name(NAME_BLOCK_COUNT - 1), b"zacute");

    let cases = [
        ("amp", "&"),
        ("AMP", "&"),
        ("lt", "<"),
        ("LT", "<"),
        ("gt", ">"),
        ("GT", ">"),
        ("quot", "\""),
        ("QUOT", "\""),
        ("nbsp", "\u{00A0}"),
        ("copy", "\u{00A9}"),
        ("NewLine", "\n"),
        ("Tab", "\t"),
        ("bsol", "\\"),
        ("NotEqualTilde", "\u{2242}\u{0338}"),
        ("ThickSpace", "\u{205F}\u{200A}"),
        ("CounterClockwiseContourIntegral", "\u{2233}"),
        ("SquareIntersection", "\u{2293}"),
        ("SquareSubset", "\u{228F}"),
        ("SquareSubsetEqual", "\u{2291}"),
        ("NotNestedGreaterGreater", "\u{2AA2}\u{0338}"),
        ("NotRightTriangle", "\u{22EB}"),
        ("NotRightTriangleBar", "\u{29D0}\u{0338}"),
        ("NotRightTriangleEqual", "\u{22ED}"),
        ("NotSquareSuperset", "\u{2290}\u{0338}"),
        ("NotSquareSupersetEqual", "\u{22E3}"),
        ("AElig", "\u{00C6}"),
        ("aelig", "\u{00E6}"),
        ("CHcy", "\u{0427}"),
        ("COPY", "\u{00A9}"),
        ("Cup", "\u{22D3}"),
        ("DoubleLongLeftRightArrow", "\u{27FA}"),
        ("Egrave", "\u{00C8}"),
        ("NotGreaterGreater", "\u{226B}\u{0338}"),
        ("NotSucceedsEqual", "\u{2AB0}\u{0338}"),
        ("NotSucceedsSlantEqual", "\u{22E1}"),
        ("OverBar", "\u{203E}"),
        ("xdtri", "\u{25BD}"),
        ("yuml", "\u{00FF}"),
        ("zacute", "\u{017A}"),
        ("zwj", "\u{200D}"),
        ("zwnj", "\u{200C}"),
    ];
    for (name, expected) in cases {
        assert_eq!(
            lookup_named(name.as_bytes()),
            Some(expected),
            "unexpected value for {name}"
        );
    }

    let missing: &[&[u8]] = &[
        b"",
        b" ",
        b"0",
        b"a",
        b"ZZZ",
        b"~",
        b"AElif",
        b"AElig2",
        b"CHcz",
        b"COPX",
        b"DoubleLongLeftRightArro",
        b"DoubleLongLeftRightArrowX",
        b"NotRightTriangleBa",
        b"NotSquareSupersetEqua",
        b"amp;",
        b"notanentity",
        b"zacutd",
        b"zwnj2",
        b"CounterClockwiseContourIntegralX",
        b"CounterClockwiseContourIntegralXX",
        b"\x00",
        b"\xFF",
        "\u{00E9}".as_bytes(),
    ];
    for name in missing {
        assert_eq!(lookup_named(name), None, "unexpected hit for {name:?}");
    }

    assert_eq!(
        decode_entity("&amp;rest"),
        Some((DecodedEntity::Str("&"), 5))
    );
    assert_eq!(decode_entity("&amp"), None);
    assert_eq!(decode_entity("&;"), None);
    assert_eq!(decode_entity("&a;"), None);
    assert_eq!(decode_entity("&notanentity;"), None);
    assert_eq!(
        decode_entity("&CounterClockwiseContourIntegral;"),
        Some((DecodedEntity::Str("\u{2233}"), 33))
    );
    assert_eq!(decode_entity("&CounterClockwiseContourIntegralX;"), None);
    assert_eq!(decode_entity("&#38;"), Some((DecodedEntity::Char('&'), 5)));
    assert_eq!(decode_entity("&#x26;"), Some((DecodedEntity::Char('&'), 6)));
}
